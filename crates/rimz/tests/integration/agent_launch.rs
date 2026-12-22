//! Integration coverage for interactive peer launches and the supervised agent launch shell
//! wrapper.

#[cfg(unix)]
#[path = "opencode_session_step.rs"]
mod session_step;

#[cfg(unix)]
mod swap_pane;

#[cfg(unix)]
mod live_focus;

#[cfg(unix)]
use assert_cmd::assert::OutputAssertExt;
#[cfg(unix)]
use predicates::prelude::PredicateBooleanExt;
#[cfg(unix)]
use predicates::str::contains;
#[cfg(unix)]
use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
#[cfg(unix)]
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
#[cfg(unix)]
use rimz::ids::{AgentKind, AgentSessionId};
#[cfg(unix)]
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope, EventKind};

#[cfg(unix)]
use crate::common::{
    CommandTimeoutExt, Env, ScrubSessionEnvExt, canonical, exec_args, path_with_front,
    write_env_dump_shim, write_fake_bash_shell, write_fake_login_shell,
};

#[cfg(unix)]
#[test]
fn agents_list_reports_denied_socket_instead_of_missing_room() {
    let env = Env::new();
    env.record(&env.project_root);
    let bin = env.home_root.join("denied-mux");
    let socket = "/test/socket with spaces";
    crate::common::write_path_shim(
        &bin,
        "tmux",
        &format!(
            r#"
if [ "$1" = -S ]; then shift 3; fi
if [ "$1" = -V ]; then printf 'tmux 3.5\n'; exit 0; fi
if [ "$1" = list-sessions ]; then
    printf '%s\n' 'error connecting to {socket} (Operation not permitted)' >&2
    exit 1
fi
exit 1"#
        ),
    );
    let output = env
        .rimz()
        .args(["--mux", "tmux", "agents", "list"])
        .env("PATH", path_with_front(&bin))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(!stderr.contains("no live RimZ room"), "{stderr}");
    for part in [
        "denied",
        socket,
        "Operation not permitted",
        "outside the sandbox",
        "ask to escalate",
    ] {
        assert!(stderr.contains(part), "missing {part:?}: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn reset_reports_a_denied_session_delete_instead_of_an_absent_session() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.state_path_for(&env.project_root).dir_name.to_string();
    let bin = env.home_root.join("denied-kill-mux");
    crate::common::write_path_shim(
        &bin,
        "tmux",
        &format!(
            r#"
if [ "$1" = -S ]; then shift 3; fi
if [ "$1" = -V ]; then printf 'tmux 3.5\n'; exit 0; fi
if [ "$1" = list-sessions ]; then printf '%s\n' '{session}'; exit 0; fi
if [ "$1" = kill-session ]; then
    printf '%s\n' 'error connecting to /test/socket (Operation not permitted)' >&2
    exit 1
fi
exit 1"#
        ),
    );
    let output = env
        .rimz()
        .args(["--mux", "tmux", "reset", "--yes", "--no-start"])
        .env("PATH", path_with_front(&bin))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Reset: session not deleted"), "{output:?}");
    assert!(!stderr.contains("session absent"), "{stderr}");
    for part in [
        "could not delete the session",
        "/test/socket",
        "Operation not permitted",
        "ask to escalate",
    ] {
        assert!(stderr.contains(part), "missing {part:?}: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn agents_list_keeps_missing_room_guidance_for_absent_sessions() {
    for response in [
        "printf 'no server running on /test/socket\\n' >&2; exit 1",
        "printf 'other-room\\n'; exit 0",
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let bin = env.home_root.join("absent-mux");
        crate::common::write_path_shim(
            &bin,
            "tmux",
            &format!(
                r#"
if [ "$1" = -S ]; then shift 3; fi
if [ "$1" = -V ]; then printf 'tmux 3.5\n'; exit 0; fi
if [ "$1" = list-sessions ]; then {response}; fi
exit 1"#
            ),
        );
        let output = env
            .rimz()
            .args(["--mux", "tmux", "agents", "list"])
            .env("PATH", path_with_front(&bin))
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no live RimZ room"),
            "{output:?}"
        );
    }
}

#[cfg(unix)]
fn init_launch_repo(path: &std::path::Path) -> bool {
    std::fs::create_dir_all(path).expect("mkdir repo");
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
    };
    match run(&["init", "-q", "-b", "main"]) {
        Ok(status) if status.success() => {}
        _ => return false,
    }
    assert!(
        run(&["config", "user.email", "rimz@example.test"])
            .expect("git config email")
            .success()
    );
    assert!(
        run(&["config", "user.name", "RimZ Test"])
            .expect("git config name")
            .success()
    );
    std::fs::write(path.join("README.md"), "base\n").expect("base file");
    assert!(run(&["add", "README.md"]).expect("git add").success());
    assert!(
        run(&["commit", "-q", "-m", "base"])
            .expect("git commit")
            .success()
    );
    true
}

#[cfg(unix)]
fn fresh_exec(kind: &str, prompt: Option<&str>) -> ExecRequest {
    ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        action: ExecAction::Launch {
            prompt: prompt.map(ToOwned::to_owned),
            extra_args: Vec::new(),
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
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
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    }
}

#[cfg(unix)]
#[test]
fn empty_dir_solo_keeps_root_lane_and_batch_ignores_with_notice() {
    assert_empty_dir_launch("codex", false, false, false);
}

#[cfg(unix)]
#[test]
fn empty_dir_interactive_claude_grants_undecided_account() {
    assert_empty_dir_launch("claude", false, false, false);
}

#[cfg(unix)]
#[test]
fn a_refused_name_leaves_no_empty_dir_and_no_folder_grant() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "researcher",
        "description: Research\nharness: claude\ntools: [Read]\nisolation: host\nempty-dir: true",
        "",
    );
    let shim = crate::common::write_failing_agent_shim(&env, "claude", 1);
    let workspace = env.resolve_workspace(&env.project_root);
    let output = env
        .rimz()
        .args(["--mux", "zellij", "agents", "researcher", "--name=-foo"])
        .args(["--bg", "--new-tab"])
        .env("PATH", path_with_front(&shim))
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.home_root.join("empty-launch.log"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("start it with a letter or a number"),
        "{stderr}"
    );
    assert!(!stderr.contains("trusted the empty folder"), "{stderr}");
    assert!(!env.store().paths().empty_agent_dir("-foo").exists());
}

#[cfg(unix)]
#[test]
fn empty_dir_batch_ignores_with_notice() {
    assert_empty_dir_launch("codex", true, false, false);
}

#[cfg(unix)]
#[test]
fn empty_dir_explicit_cwd_overrides_solo_and_batch_silently() {
    for multi in [false, true] {
        assert_empty_dir_launch("codex", multi, true, false);
    }
}

#[cfg(unix)]
#[test]
fn solo_launch_from_empty_dir_caller_uses_callers_checkout() {
    assert_empty_dir_launch("codex", false, false, true);
}

#[cfg(unix)]
#[test]
fn empty_dir_exec_moves_only_cwd_not_parent_temp_unit() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    let store = env.store();
    let cwd = store.paths().empty_agent_dir("researcher");
    let mut request = fresh_exec("codex", None);
    request.identity.name = Some("researcher".into());
    request.identity.params.checkout = Some(env.project_root.display().to_string());
    request.identity.params.parent_agent_id = Some("launch-session".into());
    request.identity.params.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    request.identity.params.isolation = Some(rimz::config::Isolation::Host);
    request.worktree_path = Some(cwd.clone());
    let shim = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("empty-exec.env");
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("empty-dir exec");
    let dumped = std::fs::read_to_string(&dump).unwrap();
    for (key, value) in [
        ("PWD", cwd),
        ("TMPDIR", store.paths().temp_unit_dir(Some("planner"))),
        ("RIMZ_SHARED", store.paths().room_shared_dir.clone()),
        ("RIMZ_WORKTREE_PATH", env.project_root.clone()),
    ] {
        let expected = format!("{key}={}", value.display());
        assert!(
            dumped.lines().any(|line| line == expected),
            "missing {expected}: {dumped}"
        );
    }
}

#[cfg(unix)]
#[test]
fn child_resolves_parent_temp_unit_when_runtime_projection_drops_parent() {
    #[derive(Clone, Copy)]
    enum ParentCase {
        DeadOwner,
        Ended,
        Missing,
    }

    let mut actual = Vec::new();
    for (label, case) in [
        ("dead_owner_parent", ParentCase::DeadOwner),
        ("ended_parent", ParentCase::Ended),
        ("missing_parent", ParentCase::Missing),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let workspace = env.resolve_workspace(&env.project_root);
        let parent_kind = AgentKind::new_unchecked("claude");
        let child_kind = AgentKind::new_unchecked("codex");
        let parent_launch = AgentSessionId::from("launch_parent");

        if !matches!(case, ParentCase::Missing) {
            store
                .append_event(&EventEnvelope::agent_launched(
                    env.workspace_id.clone(),
                    &workspace.session_name,
                    &parent_kind,
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: "parent-session".into(),
                        launch_id: Some(parent_launch.clone()),
                        agent_name: "otter".to_owned(),
                        agent_name_explicit: true,
                        launch: LaunchParams::default(),
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: None,
                        runtime_owner: matches!(case, ParentCase::DeadOwner).then(|| {
                            rimz::pane::RuntimeOwner::new(
                                rimz::pane::RuntimeOwnerKind::Agent,
                                "parent-session",
                                u32::MAX,
                                None,
                            )
                        }),
                        worktree_path: Some(env.project_root.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
            if matches!(case, ParentCase::Ended) {
                store
                    .append_event(&EventEnvelope::agent_lifecycle(
                        env.workspace_id.clone(),
                        &workspace.session_name,
                        parent_kind.as_str(),
                        "SessionEnd",
                        &AgentLifecycleObservation::new(
                            Some("parent-session".into()),
                            LifecycleSignal::Ended,
                        ),
                    ))
                    .unwrap();
            }
        }

        let snapshot = store.snapshot_cached().unwrap();
        assert!(
            !snapshot
                .agents
                .iter()
                .any(|agent| agent.agent_id == "parent-session"),
            "{label}: runtime snapshot must drop the parent row"
        );

        let parent_dir = store.paths().temp_unit_dir(Some("otter"));
        let child_dir = store.paths().temp_unit_dir(Some("fox"));
        let classify = |dir: Option<&str>| match dir {
            Some(path) if std::path::Path::new(path) == parent_dir => Some("otter"),
            Some(path) if std::path::Path::new(path) == child_dir => Some("fox"),
            Some(_) => Some("other"),
            None => None,
        };

        // 1. Launch (`rimz agents exec`): resolves the parent's temp unit without
        //    ParentUnitMissing.
        let mut request = fresh_exec("codex", None);
        request.subagent = true;
        request.identity.name = Some("fox".into());
        request.identity.params.parent_agent_id = Some(parent_launch.clone());
        request.identity.params.parent_agent_kind = Some(parent_kind.clone());
        request.identity.params.launch_depth = Some(1);
        request.identity.params.isolation = Some(rimz::config::Isolation::Host);
        let shim = write_env_dump_shim(&env, "codex");
        let dump = env.home_root.join("child-exec.env");
        let exec_out = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
            .bounded_output()
            .unwrap();
        assert!(
            exec_out.status.success(),
            "{label}: exec failed: {}",
            String::from_utf8_lossy(&exec_out.stderr)
        );
        let dumped = std::fs::read_to_string(&dump).unwrap();
        let exec_tmpdir = dumped.lines().find_map(|line| line.strip_prefix("TMPDIR="));
        let exec_warned =
            String::from_utf8_lossy(&exec_out.stderr).contains("has no row in the room");

        // Record the child row and create both unit dirs for explain and show.
        store
            .append_event(&EventEnvelope::agent_launched(
                env.workspace_id.clone(),
                &workspace.session_name,
                &child_kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "child-session".into(),
                    launch_id: Some("launch_child".into()),
                    agent_name: "fox".to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        parent_agent_id: Some(parent_launch.clone()),
                        parent_agent_kind: Some(parent_kind.clone()),
                        launch_depth: Some(1),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::create_dir_all(&child_dir).unwrap();

        // 2. `rimz agents explain @fox --json`
        let explain_out = env
            .rimz()
            .args(["agents", "explain", "@fox", "--json"])
            .bounded_output()
            .unwrap();
        assert!(
            explain_out.status.success(),
            "{label}: explain failed: {}",
            String::from_utf8_lossy(&explain_out.stderr)
        );
        let explain: serde_json::Value = serde_json::from_slice(&explain_out.stdout).unwrap();
        let explain_tmpdir = explain["env"]["TMPDIR"].as_str();
        let explain_warned = explain["warnings"].as_array().is_some_and(|warnings| {
            warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|text| text.contains("has no row in the room"))
            })
        });

        // 3. `rimz agents show @fox --json`
        let show_out = env
            .rimz()
            .args(["agents", "show", "@fox", "--json"])
            .bounded_output()
            .unwrap();
        assert!(
            show_out.status.success(),
            "{label}: show failed: {}",
            String::from_utf8_lossy(&show_out.stderr)
        );
        let show: serde_json::Value = serde_json::from_slice(&show_out.stdout).unwrap();
        let show_tmp = show["tmp_dir"].as_str();

        actual.push((
            label,
            classify(exec_tmpdir),
            exec_warned,
            classify(explain_tmpdir),
            explain_warned,
            classify(show_tmp),
        ));
    }

    assert_eq!(
        actual,
        vec![
            (
                "dead_owner_parent",
                Some("otter"),
                false,
                Some("otter"),
                false,
                Some("otter"),
            ),
            (
                "ended_parent",
                Some("otter"),
                false,
                Some("otter"),
                false,
                Some("otter"),
            ),
            (
                "missing_parent",
                Some("fox"),
                true,
                Some("fox"),
                true,
                Some("fox"),
            ),
        ]
    );
}

#[cfg(unix)]
fn assert_empty_dir_launch(kind: &str, multi: bool, explicit_cwd: bool, empty_caller: bool) {
    let env = Env::new();
    env.install_agent_hooks(kind);
    if kind == "codex" {
        crate::common::trust_codex_preflight_hooks(&env);
    }
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "researcher",
        &format!("description: Research\nharness: {kind}\ntools: [Read]\nempty-dir: true"),
        "",
    );
    let shim = crate::common::write_failing_agent_shim(&env, kind, 1);
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    let caller_cwd = env.store().paths().empty_agent_dir("caller");
    if empty_caller {
        std::fs::create_dir_all(&caller_cwd).unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some("caller".into()), LifecycleSignal::Registered);
        observation.worktree_path = Some(caller_cwd.display().to_string());
        observation.launch.checkout = Some(env.project_root.display().to_string());
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    }
    let trace = env.home_root.join("empty-launch.log");
    let mut command = env.rimz();
    if empty_caller {
        command
            .current_dir(&caller_cwd)
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &env.project_root,
            ))
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "caller");
    }
    let output = command
        .args([
            "--mux",
            "zellij",
            "agents",
            if multi {
                "researcher,researcher"
            } else {
                "researcher"
            },
            "--bg",
            "--new-tab",
        ])
        .args(explicit_cwd.then_some("--cwd"))
        .args(explicit_cwd.then_some(&env.project_root))
        .env("PATH", path_with_front(&shim))
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    if kind == "claude" {
        assert!(
            stderr.contains("trusted the empty folder") && stderr.contains("claude (default)"),
            "{stderr}"
        );
        let config = env.home_root.join(".claude.json");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            value["projects"][env.rimz_home().join("empty").to_str().unwrap()]["hasTrustDialogAccepted"],
            true
        );
        assert!(stderr.contains(config.to_str().unwrap()), "{stderr}");
        let grants = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
            .into_iter()
            .map(|record| serde_json::to_value(record).unwrap())
            .filter(|record| record["assist"] == "empty_dir_grant")
            .collect::<Vec<_>>();
        assert_eq!(grants.len(), 1, "{grants:?}");
        assert_eq!(grants[0]["login"], "claude@default");
        assert_eq!(grants[0]["profile"], "researcher");
        assert_eq!(
            grants[0]["key"],
            env.rimz_home().join("empty").to_str().unwrap()
        );
        assert_eq!(grants[0]["path"], config.to_str().unwrap());
    }
    let store = env.store();
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .filter(|agent| agent.agent_id != "caller")
        .collect::<Vec<_>>();
    assert_eq!(agents.len(), if multi { 2 } else { 1 });
    assert_eq!(
        stderr.contains("empty-dir ignored"),
        multi && !explicit_cwd,
        "{stderr}"
    );
    for agent in agents {
        assert!(agent.root_lane, "{agent:?}");
        assert_eq!(
            agent.checkout.as_deref(),
            (!multi && !explicit_cwd).then(|| env.project_root.to_str().unwrap())
        );
        if multi || explicit_cwd {
            assert_eq!(agent.worktree_path.as_deref(), env.project_root.to_str());
        } else {
            let cwd = std::path::Path::new(agent.worktree_path.as_deref().unwrap());
            assert_eq!(cwd.parent(), Some(store.paths().empty_room_dir().as_path()));
            assert!(cwd.is_dir());
        }
    }
    if multi && !explicit_cwd {
        assert!(stderr.contains("single-agent"), "{stderr}");
    }
}

#[test]
fn saved_untrusted_warns_for_agents_and_refuses_teams() {
    for (team, agent) in [(false, false), (true, false), (false, true)] {
        let env = Env::new();
        env.install_agent_hooks("codex");
        crate::common::trust_codex_preflight_hooks(&env);
        crate::common::trust_codex_project(&env, &env.project_root);
        let config = env.agent_config_path("codex");
        let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
        table["projects"][env.project_root.to_str().unwrap()]["trust_level"] = "untrusted".into();
        let original = toml::to_string(&table).unwrap();
        std::fs::write(&config, &original).unwrap();
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: codex\ntools: []",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "solo",
            "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
        let shim = crate::common::write_failing_agent_shim(&env, "codex", 1);
        let workspace = env.resolve_workspace(&env.project_root);
        env.store().record_workspace(&workspace).unwrap();
        if agent {
            crate::common::wait::register_calling_agent(&env);
        }
        let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
        let trace = env.home_root.join("mux.log");
        let mut command = env.rimz();
        if agent {
            command
                .env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "launch-session");
        }
        command.args(["--mux", "zellij"]);
        if team {
            command.args(["teams", "solo", "--bg"]);
        } else {
            command.args(["agents", "codex", "--bg", "--new-pane"]);
        }
        let output = command
            .env("PATH", path_with_front(&shim))
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("saved untrusted"), "{stderr}");
        if agent {
            assert!(
                stderr.contains("ask the user to trust the folder in Codex"),
                "{stderr}"
            );
            assert!(!stderr.contains("in the pane"), "{stderr}");
        } else {
            assert!(stderr.contains("Open restricted"), "{stderr}");
        }
        assert!(!stderr.contains("rimz trust grant"), "{stderr}");
        assert_eq!(output.status.success(), !team && !agent, "{stderr}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        if team || agent {
            assert_eq!(
                serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
                before
            );
            assert!(!trace.exists(), "preflight must not invoke the mux");
        }
    }
}

#[cfg(unix)]
#[test]
fn agent_cwd_in_trusted_room_refuses_an_undecided_non_git_directory() {
    assert_agent_folder_launch("non-git");
}

#[cfg(unix)]
#[test]
fn agent_cwd_repo_does_not_inherit_a_trusted_non_git_ancestor() {
    assert_agent_folder_launch("repo");
}

#[cfg(unix)]
#[test]
fn agent_started_team_refuses_undecided_folder_trust() {
    assert_agent_folder_launch("team");
}

#[cfg(unix)]
#[test]
fn agent_launch_without_cwd_uses_the_callers_linked_worktree() {
    assert_agent_folder_launch("linked");
}

#[cfg(unix)]
fn assert_agent_folder_launch(shape: &str) {
    let env = Env::new();
    env.install_agent_hooks("claude");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let parent = env.home_root.join("trusted-parent");
    let target = parent.join("target");
    std::fs::create_dir_all(&target).unwrap();
    if shape == "linked" {
        assert!(init_launch_repo(&env.project_root));
        assert!(
            std::process::Command::new("git")
                .current_dir(&env.project_root)
                .args(["worktree", "add", "-b", "linked"])
                .arg(&target)
                .status()
                .unwrap()
                .success()
        );
    } else if shape == "repo" {
        assert!(init_launch_repo(&target));
        crate::common::trust_claude_project(&env, &parent);
    }
    if shape != "team" {
        crate::common::trust_claude_project(&env, &env.project_root);
    }
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    // The caller was launched in the checkout it registers in below.
    crate::common::wait::register_calling_agent_with_launch(
        &env,
        LaunchParams {
            lane: (shape == "linked").then(|| rimz::worktree::own_lane(&env.project_root, &target)),
            ..LaunchParams::default()
        },
    );
    if shape == "linked" {
        let mut observation = AgentLifecycleObservation::new(
            Some("provider-session".into()),
            LifecycleSignal::Registered,
        );
        observation.worktree_path = Some(target.display().to_string());
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "test",
                &observation,
            ))
            .unwrap();
    }
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "duo",
        "layout: lead,worker\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}\n  - {role: worker, profile: worker}",
        "Work together.",
    );
    let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let trace = env.home_root.join("mux.log");
    let mut command = env.rimz();
    command.args(["--mux", "zellij"]);
    if shape == "team" {
        command.args(["teams", "duo", "--bg"]);
    } else {
        command.args(["agents", "claude", "--bg", "--new-tab"]);
        if shape != "linked" {
            command.arg("--cwd").arg(&target);
        }
    }
    let output = command
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if shape == "linked" {
        assert!(output.status.success(), "{stderr}");
        let agents = env.store().snapshot_cached().unwrap().agents;
        let launched = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() != "provider-session")
            .expect("launched agent");
        assert_eq!(launched.worktree_path.as_deref(), target.to_str());
        return;
    }
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let key = if shape == "team" {
        &env.project_root
    } else {
        &target
    };
    for expected in [
        key.to_str().unwrap(),
        "rimz trust grant --harness claude",
        "--cwd",
        "nobody watching",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert_eq!(
        serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
        before
    );
    assert!(!trace.exists(), "preflight must not invoke the mux");
}

#[test]
fn agent_launch_tab_keeps_focus() {
    assert_launch_focus(&["agents", "claude", "--new-tab"], true, "new-tab");
}

#[test]
fn agent_launch_pane_keeps_focus() {
    assert_launch_focus(&["agents", "claude", "--new-pane"], true, "new-pane");
}

#[test]
fn agent_launch_pane_restores_client_on_zellij_044() {
    assert_launch_focus_version(
        &["agents", "claude", "--new-pane"],
        true,
        "new-pane",
        "0.44.3",
    );
}

#[test]
fn agent_launch_auto_splits_without_focus() {
    assert_launch_focus(&["agents", "claude"], true, "new-pane");
}

#[test]
fn agent_team_launch_keeps_focus() {
    assert_launch_focus(&["teams", "duo"], true, "new-tab");
}

#[test]
fn user_launch_tab_takes_focus() {
    assert_launch_focus(&["agents", "claude", "--new-tab"], false, "new-tab");
}

#[test]
fn user_background_launch_warns_once_for_undecided_folder_trust() {
    assert_launch_focus(&["agents", "claude", "--new-tab", "--bg"], false, "new-tab");
}

#[test]
fn agent_restart_keeps_focus_on_another_pane() {
    assert_launch_focus(&["agents", "restart", "@planner"], true, "new-pane");
}

#[cfg(unix)]
#[test]
fn agent_restart_warns_for_its_own_untrusted_repo() {
    assert_restart_folder_trust(false, false);
}

#[cfg(unix)]
#[test]
fn agent_restart_accepts_its_own_trusted_repo() {
    assert_restart_folder_trust(true, false);
}

/// After the replacement has bound, the swap has succeeded: a pane that will not close is a
/// warning naming it, and the restart still reports success.
#[cfg(unix)]
#[test]
fn agent_restart_that_cannot_close_the_old_pane_warns_and_succeeds() {
    assert_restart_folder_trust(true, true);
}

#[cfg(unix)]
fn assert_restart_folder_trust(agent_trusted: bool, close_fails: bool) {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    let cwd = env.home_root.join("agent-repo");
    std::fs::create_dir_all(&cwd).unwrap();
    crate::common::git::init_repo(&cwd);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(
        &env,
        if agent_trusted {
            &cwd
        } else {
            &env.project_root
        },
    );
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "restart-shell", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "saved-session".into(),
                launch_id: Some("saved-launch".into()),
                agent_name: "planner".into(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_3",
                )),
                runtime_owner: Some(rimz::store::runtime::current_process_owner(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "saved-session",
                )),
                worktree_path: Some(cwd.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let panes = serde_json::json!([
        {"id": 3, "is_plugin": false, "tab_id": 1, "title": "claude", "pane_command": "claude"}
    ]);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(panes.clone()).unwrap(),
    );
    let mut command = env.rimz();
    if close_fails {
        command.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1");
    }
    let output = command
        .args(["--mux", "zellij", "agents", "restart", "@planner"])
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes.to_string())
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        stderr.contains(
            "warning: the replaced session's pane zellij:terminal_3 is still open: closing the \
             replaced agent pane"
        ),
        close_fails,
        "{stderr}"
    );
    if agent_trusted {
        assert!(!stderr.contains("no trust decision"), "{stderr}");
    } else {
        assert!(
            stderr.contains(&format!(
                "claude has no trust decision for `{}`",
                cwd.display()
            )),
            "{stderr}"
        );
    }
}

#[test]
fn agent_launch_refuses_a_login_without_hooks() {
    assert_launch_focus(&["agents", "claude", "--new-pane"], true, "unhooked");
}

#[cfg(unix)]
#[test]
fn interactive_launch_account_pins_the_named_login_without_changing_the_room() {
    let env = Env::new();
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "account-shell", &[]);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let second = env.home_root.join("claude-second");
    env.rimz()
        .args(["accounts", "add", "claude", "second", "--home"])
        .arg(&second)
        .env("PATH", path_with_front(&shim))
        .assert_success_within_timeout("add the hooked second account");
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let default = rimz::ids::LoginName::default();
    store
        .switch_room_login(&workspace, &kind, &default)
        .unwrap();
    let before = rimz::workspace::record::read(&store.paths().workspace_record).unwrap();
    assert_eq!(before.pins.get(&kind), Some(&default));
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let trace_path = env.home_root.join("account-launch.log");
    let dump = env.home_root.join("account-launch.env");
    let mut command = env.rimz();
    let output = command
        .args([
            "--mux",
            "zellij",
            "agents",
            "claude",
            "--account",
            "second",
            "--new-pane",
        ])
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_PANE_ID", "2")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env(
            "RIMZ_TEST_IDLE_SHELL_MARKER",
            env.home_root.join("account-idle-shell"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let launches = store
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLaunch(launch) => Some(launch),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [launch] = launches.as_slice() else {
        panic!("expected one durable launch: {launches:?}");
    };
    assert_eq!(
        launch.launch.login.as_ref().map(|login| login.as_str()),
        Some("second")
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.lines().any(|line| {
            line.contains(&launch.agent_name)
                && line
                    .split_whitespace()
                    .any(|column| column == "claude@second")
        }),
        "{receipt}"
    );

    // The trace shim records the pane command without starting it.
    let trace = std::fs::read_to_string(&trace_path).unwrap();
    let argv = trace
        .lines()
        .find(|line| line.contains("\taction\tnew-pane\t"))
        .and_then(|line| line.split_once("\t--\t"))
        .unwrap_or_else(|| panic!("missing launched pane command: {trace}"))
        .1
        .split('\t')
        .collect::<Vec<_>>();
    let (program, args) = argv.split_first().unwrap();
    let mut pane = std::process::Command::new(program);
    pane.scrub_session_env()
        .args(args)
        .stdin(std::process::Stdio::null())
        .current_dir(&env.project_root);
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            pane.env(key, value);
        } else {
            pane.env_remove(key);
        }
    }
    pane.env("ZELLIJ_PANE_ID", "3")
        .assert_success_within_timeout("run the launched pane command");
    let dumped = std::fs::read_to_string(&dump).unwrap();
    assert!(
        !dumped.lines().any(|line| line == "ARGV=--version"),
        "expected the provider run, not a version probe: {dumped}"
    );
    let config_dir = dumped
        .lines()
        .find_map(|line| line.strip_prefix("CLAUDE_CONFIG_DIR="));
    assert_eq!(config_dir, second.to_str(), "{dumped}");
    assert_ne!(config_dir, env.home_root.join(".claude").to_str());
    let after = rimz::workspace::record::read(&store.paths().workspace_record).unwrap();
    assert_eq!(after.pins, before.pins);
}

#[test]
fn explicit_channel_launch_refuses_an_invalid_name() {
    assert_launch_focus(
        &["agents", "claude", "--channel", "bad/name"],
        true,
        "channel-name",
    );
}

#[test]
fn explicit_channel_launch_refuses_a_managed_worktree_name() {
    assert_launch_focus(
        &["agents", "claude", "--channel", "demo"],
        true,
        "channel-worktree",
    );
}

#[test]
fn in_place_team_launch_refuses_a_managed_worktree_name_and_writes_nothing() {
    assert_launch_focus(&["teams", "duo"], true, "team-worktree");
}

#[test]
fn agent_restart_refuses_a_login_without_hooks() {
    assert_launch_focus(&["agents", "restart", "@planner"], true, "unhooked");
}

#[test]
fn agent_resume_live_lane_keeps_focus() {
    assert_launch_focus(&["agents", "resume", "#review"], true, "live");
}

#[test]
fn agent_reconcile_live_cohort_keeps_focus() {
    assert_launch_focus(&["teams", "duo", "-w", "review"], true, "cohort");
}

#[test]
fn different_team_live_hold_refuses_launch() {
    assert_launch_focus(&["teams", "solo", "-w", "review"], true, "hold-live");
}

#[test]
fn different_team_live_hold_refuses_in_place_launch() {
    assert_launch_focus(&["teams", "solo"], true, "hold-root");
}

#[test]
fn different_team_board_hold_refuses_launch() {
    assert_launch_focus(&["teams", "solo", "-w", "review"], true, "hold-board");
}

#[test]
fn different_team_done_board_allows_launch() {
    assert_launch_focus(
        &["teams", "solo", "-w", "review", "--existing"],
        true,
        "hold-done",
    );
}

#[test]
fn held_team_can_resume_before_done() {
    assert_launch_focus(
        &["teams", "resume", "duo", "-w", "review"],
        true,
        "hold-resume",
    );
}

#[test]
fn unregistered_team_board_hold_refuses_launch() {
    assert_launch_focus(
        &["teams", "solo", "-w", "review"],
        true,
        "hold-board-unregistered",
    );
}

#[test]
fn unregistered_team_board_hold_refuses_channel_launch() {
    assert_launch_focus(
        &["teams", "solo", "--channel", "review"],
        true,
        "hold-channel-board-unregistered",
    );
}

#[test]
fn unregistered_board_held_team_resumes_every_member_fresh() {
    assert_launch_focus(
        &["teams", "resume", "duo", "-w", "review"],
        true,
        "hold-resume-unregistered",
    );
}

#[test]
fn channel_hold_refuses_live_launch() {
    assert_launch_focus(
        &["teams", "solo", "--channel", "review"],
        true,
        "hold-channel-live",
    );
}

#[test]
fn channel_hold_refuses_pending_launch() {
    assert_launch_focus(
        &["teams", "solo", "--channel", "review"],
        true,
        "hold-channel-board",
    );
}

#[test]
fn channel_hold_refuses_same_team_elsewhere() {
    assert_launch_focus(
        &["teams", "duo", "--channel", "review"],
        true,
        "hold-channel-live",
    );
}

#[test]
fn channel_hold_refuses_derived_channel() {
    assert_launch_focus(
        &["teams", "solo", "-w", "review"],
        true,
        "hold-channel-derived",
    );
}

#[test]
fn channel_hold_allows_done_and_same_checkout() {
    assert_launch_focus(
        &["teams", "solo", "--channel", "review"],
        true,
        "hold-channel-done",
    );
    assert_launch_focus(
        &["teams", "duo", "--channel", "review"],
        true,
        "hold-channel-same",
    );
}

#[test]
fn channel_hold_refuses_inferred_role_channel() {
    assert_launch_focus(
        &["agents", "lead", "--new-tab"],
        true,
        "hold-channel-inferred",
    );
}

#[cfg(unix)]
#[test]
fn channel_hold_allows_symlinked_checkout() {
    assert_launch_focus(
        &["agents", "duo", "--channel", "review"],
        true,
        "hold-channel-symlink",
    );
}

fn assert_launch_focus(args: &[&str], agent: bool, action: &str) {
    assert_launch_focus_version(args, agent, action, "0.45.1");
}

fn assert_launch_focus_version(args: &[&str], agent: bool, action: &str, version: &str) {
    let unregistered = action.ends_with("-unregistered");
    let action = action.strip_suffix("-unregistered").unwrap_or(action);
    let env = Env::new();
    if agent {
        crate::common::trust_claude_project(&env, &env.project_root);
    }
    if action != "unhooked" {
        env.install_agent_hooks("claude");
    }
    let automation = serde_json::json!({"by": "workflow", "workflow": "land", "step": "triage"});
    let inherited = serde_json::json!({
        "by": "workflow", "workflow": "land", "step": "triage", "tier": "doorway"
    });
    let mut launch: LaunchParams =
        serde_json::from_value(serde_json::json!({"automation": automation})).unwrap();
    // A relaunched caller is the session registered below, so its launch decided
    // that registration's lane: a row's lane never changes.
    if matches!(args[1], "restart" | "resume")
        && action != "cohort"
        && !action.starts_with("hold-")
        && !unregistered
    {
        launch.lane = Some(crate::common::wait::stamped_lane(
            &env,
            &env.project_root,
            "review",
        ));
    }
    crate::common::wait::register_calling_agent_with_launch(&env, launch);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "duo",
        "layout: lead,worker\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}\n  - {role: worker, profile: worker}",
        "Complete the work.",
    );
    let hold = action.starts_with("hold-");
    let channel_hold = action.starts_with("hold-channel-");
    let root_hold = matches!(
        action,
        "hold-root" | "hold-channel-derived" | "hold-channel-same" | "hold-channel-symlink"
    );
    let live_hold = matches!(
        action,
        "hold-live"
            | "hold-root"
            | "hold-channel-live"
            | "hold-channel-inferred"
            | "hold-channel-derived"
            | "hold-channel-same"
            | "hold-channel-symlink"
    );
    if hold {
        crate::common::write_definition(
            &env,
            "teams",
            "solo",
            "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
    }
    let shim = write_env_dump_shim(&env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    if let "channel-worktree" | "team-worktree" = action {
        assert!(init_launch_repo(&env.project_root));
        env.rimz()
            .args([
                "worktree",
                "new",
                if action == "team-worktree" {
                    "duo"
                } else {
                    "demo"
                },
            ])
            .assert()
            .success();
    }
    if matches!(args[1], "restart" | "resume") || action == "cohort" || hold {
        let worktree = if root_hold {
            if channel_hold {
                assert!(init_launch_repo(&env.project_root));
            }
            if action == "hold-channel-derived" {
                env.rimz()
                    .args(["worktree", "new", "review"])
                    .assert()
                    .success();
            }
            if action == "hold-channel-symlink" {
                let alias = env.home_root.join("checkout-alias");
                #[cfg(unix)]
                std::os::unix::fs::symlink(&env.project_root, &alias).unwrap();
                alias
            } else {
                env.project_root.clone()
            }
        } else if action == "cohort" || hold {
            assert!(init_launch_repo(&env.project_root));
            let path =
                rimz::worktree::worktree_path(&env.project_root, &Default::default(), "review")
                    .unwrap();
            if matches!(
                action,
                "hold-done"
                    | "hold-resume"
                    | "hold-channel-live"
                    | "hold-channel-board"
                    | "hold-channel-inferred"
            ) {
                env.rimz()
                    .args(["worktree", "new", "review"])
                    .assert()
                    .success();
            } else if !hold {
                std::fs::create_dir_all(&path).unwrap();
            }
            if matches!(
                action,
                "hold-board"
                    | "hold-done"
                    | "hold-resume"
                    | "hold-channel-board"
                    | "hold-channel-done"
            ) {
                std::fs::create_dir_all(&path).unwrap();
                rimz::harness::team_notes::register(
                    &env.store(),
                    &path,
                    "duo",
                    &toml::from_str("stages = ['Build']").unwrap(),
                    rimz::harness::team_notes::Launch::Resume,
                )
                .unwrap();
                std::fs::write(
                    path.join(".rimz/team/blackboard.md"),
                    if matches!(action, "hold-done" | "hold-channel-done") {
                        "Stage: Done\n"
                    } else {
                        "Stage: Build (@lead)\n"
                    },
                )
                .unwrap();
            }
            path
        } else {
            env.project_root.clone()
        };
        let session_id = if unregistered {
            "launch_unregistered"
        } else if hold || action == "cohort" {
            "held-session"
        } else {
            "provider-session"
        };
        let mut observation = AgentLifecycleObservation {
            agent_id: Some(session_id.into()),
            pane_id: Some(rimz::ids::PaneId::from_parts(
                rimz::ids::MuxName::Zellij,
                "terminal_3",
            )),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                session_id,
                std::process::id(),
                None,
            )),
            worktree_path: Some(worktree.display().to_string()),
            launch: LaunchParams {
                lane: Some(crate::common::wait::stamped_lane(&env, &worktree, "review")),
                team: (action == "cohort" || hold).then(|| "duo".to_owned()),
                role: hold.then(|| "lead".to_owned()),
                ..Default::default()
            },
            ..AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Registered)
        };
        if hold && !live_hold {
            observation.runtime_owner = None;
        }
        let event = if unregistered {
            EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: session_id.into(),
                    launch_id: Some(session_id.into()),
                    agent_name: "held".into(),
                    agent_name_explicit: true,
                    launch: observation.launch.clone(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: observation.worktree_path.clone(),
                    worktree_branch: Some("review".into()),
                    prompt: None,
                    description: None,
                },
            )
        } else {
            EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "test",
                &observation,
            )
        };
        env.store().append_event(&event).unwrap();
        if hold && !live_hold {
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    "test",
                    &AgentLifecycleObservation::new(
                        Some(session_id.into()),
                        LifecycleSignal::Ended,
                    ),
                ))
                .unwrap();
        }
    }
    let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
    let events_before = std::fs::read(env.state_path_for(&env.project_root).events_log).unwrap();
    let log = env.home_root.join("mux.log");
    let mut command = env.rimz();
    command.args(["--mux", "zellij"]).args(args)
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("agent-env"))
        .env("RIMZ_TEST_ZELLIJ_TRACE_CONTEXT", "1")
        .env("RIMZ_ZELLIJ_BIN", crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")))
        .env("RIMZ_TEST_ZELLIJ_VERSION", version)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
        )
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#)
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", format!("{} [Created 1s ago]\n", workspace.session_name));
    if action == "hold-channel-symlink" {
        command
            .arg("--cwd")
            .arg(env.home_root.join("checkout-alias"));
    }
    if agent {
        command
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "launch-session");
    }
    if action == "hold-channel-inferred" {
        command.env(rimz::workspace::ENV_CHANNEL, "review");
    }
    let output = command.bounded_output().unwrap();
    if action == "unhooked" {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("is not a directory; run `rimz hooks install claude`"),
            "{stderr}"
        );
        assert_eq!(
            serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(env.state_path_for(&env.project_root).events_log).unwrap(),
            events_before
        );
        assert!(!log.exists(), "a refused launch must not reach the mux");
        return;
    }
    if let "channel-name" | "channel-worktree" | "team-worktree" = action {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains(match action {
                "channel-name" => "invalid channel name `bad/name`",
                "channel-worktree" => {
                    "channel `demo` is backed by a worktree; use `--worktree demo`"
                }
                _ => "channel `duo` is backed by a worktree; use `--worktree duo`",
            }),
            "{stderr}"
        );
        let notes = env.state_path_for(&env.project_root).team_notes_dir;
        assert!(
            std::fs::read_dir(&notes).map_or(true, |mut entries| entries.next().is_none()),
            "a refused team writes no notes under {}",
            notes.display()
        );
        assert_eq!(
            serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(env.state_path_for(&env.project_root).events_log).unwrap(),
            events_before
        );
        assert!(!std::fs::read_to_string(&log).unwrap().contains("new-tab"));
        return;
    }
    if matches!(
        action,
        "hold-live"
            | "hold-board"
            | "hold-root"
            | "hold-channel-live"
            | "hold-channel-board"
            | "hold-channel-derived"
            | "hold-channel-inferred"
    ) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains(if channel_hold {
                "already carries team `duo`"
            } else {
                "already holds team `duo`"
            }),
            "{stderr}"
        );
        if channel_hold {
            assert!(stderr.contains("channel `#review`"), "{stderr}");
            assert!(stderr.contains("one team per channel"), "{stderr}");
            let holder = if root_hold {
                env.project_root.clone()
            } else {
                rimz::utils::path::normalize_path_lexical(
                    &rimz::worktree::worktree_path(
                        &env.project_root,
                        &Default::default(),
                        "review",
                    )
                    .unwrap(),
                )
            };
            assert!(
                stderr.contains(&format!("at checkout `{}`", holder.display())),
                "{stderr}"
            );
        }
        if root_hold {
            assert!(stderr.contains("checkout `"), "{stderr}");
        }
        assert!(
            stderr.contains("rimz teams resume 'duo#review'"),
            "{stderr}"
        );
        if matches!(action, "hold-board" | "hold-channel-board") {
            assert!(
                stderr.contains("rimz teams flip 'duo#review' Done '<note>'"),
                "{stderr}"
            );
        }
        assert!(
            stderr.contains(if live_hold {
                "a member is live"
            } else {
                "its board is at `Build`"
            }),
            "{stderr}"
        );
        assert_eq!(
            serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(env.state_path_for(&env.project_root).events_log).unwrap(),
            events_before
        );
        assert!(!std::fs::read_to_string(&log).unwrap().contains("new-tab"));
        if action == "hold-live" {
            assert!(
                !rimz::worktree::worktree_path(&env.project_root, &Default::default(), "review")
                    .unwrap()
                    .exists()
            );
        }
        return;
    }
    if unregistered && action == "hold-resume" {
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(receipt.matches("started fresh").count(), 2, "{receipt}");
        assert!(!receipt.contains("nothing to resume"), "{receipt}");
        let checkout =
            rimz::worktree::worktree_path(&env.project_root, &Default::default(), "review")
                .unwrap();
        assert!(
            std::fs::read_to_string(checkout.join(".rimz/team/blackboard.md"))
                .unwrap()
                .contains("Stage: Build")
        );
    }
    let action = if hold { "new-tab" } else { action };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace = std::fs::read_to_string(log).unwrap();
    if matches!(args[1], "claude" | "duo") && !hold && action != "cohort" {
        let snapshot = env.store().snapshot().unwrap();
        let launched: Vec<_> = snapshot
            .agents
            .iter()
            .filter(|row| row.name.as_deref() != Some("planner"))
            .map(|row| serde_json::to_value(row).unwrap()["automation"].clone())
            .collect();
        assert!(!launched.is_empty(), "{snapshot:?}");
        assert_eq!(
            launched,
            vec![
                if agent {
                    inherited
                } else {
                    serde_json::Value::Null
                };
                launched.len()
            ]
        );
    }
    if !agent && matches!(args[1], "claude" | "duo") && action != "cohort" {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("claude has no trust decision").count(),
            1,
            "{stderr}"
        );
    }
    if matches!(action, "live" | "cohort") {
        let receipt = if action == "live" {
            String::from_utf8_lossy(&output.stdout)
        } else {
            String::from_utf8_lossy(&output.stderr)
        };
        assert!(
            receipt.contains(if action == "live" {
                "is already live"
            } else {
                "is already running"
            }),
            "{receipt}"
        );
        assert!(!receipt.contains("focused"), "{receipt}");
        assert!(
            !trace
                .split_whitespace()
                .any(|arg| matches!(arg, "go-to-tab" | "focus-pane-id")),
            "{trace}"
        );
        return;
    }
    let spawn = trace
        .lines()
        .find(|line| line.split('\t').any(|arg| arg == action));
    assert!(spawn.is_some(), "missing {action}: {trace}");
    if version == "0.44.3" {
        assert!(trace.contains("focus-pane-id\tterminal_3"), "{trace}");
        assert!(!trace.contains("focus-pane-id\tterminal_1"), "{trace}");
        assert!(!trace.contains("--session\t\t"), "{trace}");
        return;
    }
    assert_eq!(
        spawn.unwrap().split('\t').any(|arg| arg == "--no-focus"),
        agent || args.contains(&"--bg"),
        "{trace}"
    );
    if args[1] == "restart" {
        assert!(spawn.unwrap().starts_with("pane=3\t"), "{trace}");
    }
    if agent {
        assert!(
            !trace
                .split_whitespace()
                .any(|arg| matches!(arg, "go-to-tab" | "focus-pane-id" | "move-focus")),
            "{trace}"
        );
    }
}

#[test]
fn unsupported_plugin_peer_launch_explains_that_no_report_will_come() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::wait::register_calling_agent(&env);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    env.rimz()
        .args(["agents", "register", "testbot"])
        .assert()
        .success();
    let shim = write_env_dump_shim(&env, "testbot");
    let session_name = env.resolve_workspace(&env.project_root).session_name;
    let launch_testbot = |extra: &[&str]| {
        env.rimz()
            .args(["--mux", "zellij", "agents", "testbot", "--bg", "--new-pane"])
            .args(extra)
            .arg("task")
            .env("ZELLIJ_PANE_ID", "1")
            .env(
                "ZELLIJ_SESSION_NAME",
                env.resolve_workspace(&env.project_root).session_name,
            )
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "launch-session")
            .env("PATH", path_with_front(&shim))
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session_name} [Created 1s ago]\n"),
            )
            .bounded_output()
            .unwrap()
    };
    let default_out = launch_testbot(&[]);
    assert!(
        default_out.status.success(),
        "{}",
        String::from_utf8_lossy(&default_out.stderr)
    );
    let default_receipt = String::from_utf8_lossy(&default_out.stdout);
    assert!(
        !default_receipt.contains("will not report back"),
        "without --report, an unreportable provider should not warn: {default_receipt}"
    );
    let opted_in = launch_testbot(&["--report"]);
    assert!(
        opted_in.status.success(),
        "{}",
        String::from_utf8_lossy(&opted_in.stderr)
    );
    let receipt = String::from_utf8_lossy(&opted_in.stdout);
    assert!(receipt.contains("will not report back"), "{receipt}");
    assert!(
        rimz::harness::run::list(env.store().paths())
            .unwrap()
            .is_empty()
    );
}

/// Launch `claude --name peer "first task"` as the calling agent, through the Zellij trace shim.
#[cfg(unix)]
fn launch_prompted_peer(env: &Env, extra: &[&str]) -> std::process::Output {
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(env, &env.project_root);
    crate::common::wait::register_calling_agent(env);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(env, "claude");
    let session_name = env.resolve_workspace(&env.project_root).session_name;
    let out = env
        .rimz()
        .args(["--mux", "zellij", "agents", "claude", "--bg", "--new-pane"])
        .args(extra)
        .args(["--name", "peer", "first task"])
        .env("ZELLIJ_PANE_ID", "1")
        .env(
            "ZELLIJ_SESSION_NAME",
            env.resolve_workspace(&env.project_root).session_name,
        )
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .env("PATH", path_with_front(&shim))
        .env(
            "RIMZ_ZELLIJ_BIN",
            crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
        )
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session_name} [Created 1s ago]\n"),
        )
        .bounded_output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// The wait target a prompted peer's stdout receipt names, after it proves a
/// `rimz agents wait` on it finds the run still pending before registration.
#[cfg(unix)]
fn receipt_wait_target_finds_the_pending_run(env: &Env, out: &std::process::Output) -> String {
    let receipt = String::from_utf8_lossy(&out.stdout);
    assert!(receipt.contains("AGENT_REPORT"), "{receipt}");
    assert!(!receipt.contains("Reach:"), "{receipt}");
    let target = receipt
        .lines()
        .find_map(|line| line.split_once("To check on it: rimz agents wait "))
        .map(|(_, target)| target.to_owned())
        .unwrap_or_else(|| panic!("receipt names no wait target: {receipt}"));
    let pending_wait = env
        .rimz()
        .args(["agents", "wait", &target, "--timeout", "1s"])
        .bounded_output()
        .unwrap();
    assert_eq!(
        pending_wait.status.code(),
        Some(rimz::store::run::RunStatus::TimedOut.exit_code()),
        "wait on {target} must find the pending run before registration: {}",
        String::from_utf8_lossy(&pending_wait.stderr)
    );
    target
}

#[test]
fn peer_launch_receipt_waits_on_the_laned_handle_before_registration() {
    let env = Env::new();
    env.record(&env.project_root);
    let out = launch_prompted_peer(&env, &["--channel", "lane", "--report"]);
    assert_eq!(
        receipt_wait_target_finds_the_pending_run(&env, &out),
        "@peer#lane"
    );
}

#[test]
fn peer_launch_reports_only_launcher_opened_turns() {
    use rimz::harness::run;
    use rimz::store::run::RunStatus;
    use serde_json::json;
    use std::time::{Duration, Instant};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let session_name = env.resolve_workspace(&env.project_root).session_name;
    let out = launch_prompted_peer(&env, &["--report"]);
    let runs = run::list(store.paths()).unwrap();
    assert_eq!(
        runs.len(),
        1,
        "prompted peer launch must create its run before a provider hook"
    );
    let first = &runs[0];
    assert_eq!(first.status, RunStatus::Pending);
    assert_eq!(
        receipt_wait_target_finds_the_pending_run(&env, &out),
        "@peer"
    );
    let launch_id = &first.peer.as_ref().unwrap().launch_id;
    // The mux shim does not execute its pane command. Bind the pane as the exec wrapper does.
    store
        .bind_agent_launch(
            &rimz::store::writer::AgentLaunchIdentity {
                launch_id: None,
                kind: first.kind.clone(),
                agent_id: launch_id.clone(),
                name: "peer".into(),
                name_explicit: true,
                launch: LaunchParams {
                    launched_by: Some(Box::new(rimz::agents::LaunchedBy {
                        kind: AgentKind::new_unchecked("claude"),
                        agent_id: "launch-session".into(),
                    })),
                    ..Default::default()
                },
                run_id: None,
                prompt: Some("first task".into()),
            },
            &session_name,
            &env.project_root,
            &rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_2"),
            None,
        )
        .unwrap();
    let hook =
        |event: &str, prompt: &str, answer: &str| {
            let mut command = env.hook_command("claude");
            command
                .env("RIMZ_BIN", env.rimz_bin())
                .env("RIMZ_AGENT_KIND", "claude")
                .env("ZELLIJ_PANE_ID", "2")
                .env("RIMZ_AGENT_ID", launch_id.as_str());
            let out = env.spawn_payload(command, &json!({
            "hook_event_name": event, "session_id": "peer-session", "cwd": env.project_root,
            "prompt": prompt, "last_assistant_message": answer,
        }).to_string()).wait_with_output().unwrap();
            env.drain_hooks();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.stdout.is_empty(), "hook stdout stays neutral");
        };
    // The launcher's join returns at once, the report carrying the answer.
    let launcher_wait = || {
        env.rimz()
            .args(["agents", "wait", first.run_id.as_str(), "--timeout", "10s"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "launch-session")
            .bounded_output()
            .unwrap()
    };
    hook("SessionStart", "", "");
    hook("UserPromptSubmit", "first task", "");
    let running = run::load(store.paths(), &first.run_id).unwrap();
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(
        running.agent_id.as_ref().map(AgentSessionId::as_str),
        Some("peer-session")
    );
    let early = launcher_wait();
    assert_eq!(early.status.code(), Some(75), "{early:?}");
    assert!(
        String::from_utf8_lossy(&early.stdout).starts_with("- @peer: still running ("),
        "{early:?}"
    );
    hook("Stop", "", "first answer");
    let wait_output = launcher_wait();
    assert!(
        wait_output.status.success(),
        "{}",
        String::from_utf8_lossy(&wait_output.stderr)
    );
    let waited = String::from_utf8_lossy(&wait_output.stdout);
    assert!(
        waited.starts_with("- @peer: completed in ") && !waited.contains("first answer"),
        "{waited}"
    );
    assert!(
        run::load(store.paths(), &first.run_id)
            .unwrap()
            .joined_at
            .is_none(),
        "a wait outside the launcher's turn leaves its report owed"
    );
    let wait_reports = |count| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let reports = store
                .list_messages()
                .unwrap()
                .into_iter()
                .filter(|message| {
                    matches!(
                        message.sender,
                        rimz::store::message::MessageSender::Harness {
                            notice: rimz::store::message::HarnessNotice::AgentReport
                        }
                    )
                })
                .collect::<Vec<_>>();
            if reports.len() == count {
                return reports;
            }
            assert!(
                Instant::now() < until,
                "expected {count} reports, got {}",
                reports.len()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let reports = wait_reports(1);
    let first_path = run::response_path(store.paths(), first).unwrap();
    let first_bytes = std::fs::read(&first_path).unwrap();
    assert!(reports[0].text.contains("first task"));
    assert!(reports[0].text.contains(&first_path.display().to_string()));
    assert!(reports[0].text.contains(" in "));
    assert!(reports[0].text.contains("tokens"), "{}", reports[0].text);
    hook("UserPromptSubmit", "human task", "");
    hook("Stop", "", "human answer");
    assert_eq!(run::list(store.paths()).unwrap().len(), 1);
    assert_eq!(std::fs::read(&first_path).unwrap(), first_bytes);
    assert_eq!(wait_reports(1).len(), 1);

    let peer = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.agent_id.as_str() == "peer-session")
        .unwrap();
    let mut message = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &peer,
        "second task".into(),
        rimz::store::message::DeliveryGate::Any,
    );
    message.sender = rimz::store::message::MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("launch-session".into()),
        name: Some("planner".into()),
        profile: None,
        role: None,
        channel: None,
    };
    store
        .queue_message(&message, "test fake provider delivery")
        .unwrap();
    store
        .record_sent_batch(&[message], "test fake provider delivery")
        .unwrap();
    hook(
        "UserPromptSubmit",
        "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nsecond task",
        "",
    );
    hook("Stop", "", "second answer");
    let reports = wait_reports(2);
    assert_eq!(
        reports
            .iter()
            .filter(|report| report.text.contains("second task"))
            .count(),
        1
    );
    let second = run::list(store.paths())
        .unwrap()
        .into_iter()
        .find(|run| run.run_id != first.run_id)
        .unwrap();
    let second_path = run::response_path(store.paths(), &second).unwrap();
    assert_ne!(first_path, second_path);
    assert_eq!(std::fs::read(&first_path).unwrap(), first_bytes);
    assert_eq!(
        std::fs::read_to_string(second_path).unwrap().trim(),
        "second answer"
    );
    assert!(
        store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == "peer-session" && agent.ended_at.is_none()),
        "peer remains open after reporting"
    );
}

/// An unflagged persistent peer launch defaults to `ReportTo::Nobody`: no `AGENT_REPORT` comes
/// for the launch turn or for a launcher's follow-up message even after the launch's run record
/// has been garbage-collected, while the follow-up still opens a `Nobody` run readable with
/// `wait`. A peer row without `report_to` (older build) still opens a reporting follow-up turn.
#[cfg(unix)]
#[test]
fn default_persistent_peer_launch_sends_no_report_on_launch_or_follow_up_after_gc() {
    use rimz::harness::run;
    use rimz::store::run::{ReportTo, RunStatus};
    use serde_json::json;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let session_name = env.resolve_workspace(&env.project_root).session_name;
    let out = launch_prompted_peer(&env, &[]);
    let receipt = String::from_utf8_lossy(&out.stdout);
    assert!(
        receipt.contains("no AGENT_REPORT will reach you (launch with --report to receive one)"),
        "{receipt}"
    );
    assert!(
        !receipt.contains("detached") && !receipt.contains("reports as usual"),
        "{receipt}"
    );
    let runs = run::list(store.paths()).unwrap();
    assert_eq!(runs.len(), 1);
    let first = &runs[0];
    assert_eq!(first.status, RunStatus::Pending);
    assert_eq!(first.report_to, ReportTo::Nobody);
    let launch_id = &first.peer.as_ref().unwrap().launch_id;

    // Bind the pane as `exec` does (with no explicit report_to override on the bind, relying on
    // the provisional launch row's durable `report_to`).
    let provisional = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.launch_id.as_ref() == Some(launch_id))
        .expect("provisional peer row");
    assert_eq!(provisional.report_to, ReportTo::Nobody);
    store
        .bind_agent_launch(
            &rimz::store::writer::AgentLaunchIdentity {
                launch_id: None,
                kind: first.kind.clone(),
                agent_id: launch_id.clone(),
                name: "peer".into(),
                name_explicit: true,
                launch: LaunchParams {
                    launched_by: Some(Box::new(rimz::agents::LaunchedBy {
                        kind: AgentKind::new_unchecked("claude"),
                        agent_id: "launch-session".into(),
                    })),
                    ..Default::default()
                },
                run_id: None,
                prompt: Some("first task".into()),
            },
            &session_name,
            &env.project_root,
            &rimz::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_2"),
            None,
        )
        .unwrap();
    let hook = |event: &str, prompt: &str, answer: &str| {
        let mut command = env.hook_command("claude");
        command
            .env("RIMZ_BIN", env.rimz_bin())
            .env("RIMZ_AGENT_KIND", "claude")
            .env("ZELLIJ_PANE_ID", "2")
            .env("RIMZ_AGENT_ID", launch_id.as_str());
        let out = env
            .spawn_payload(
                command,
                &json!({
                    "hook_event_name": event,
                    "session_id": "peer-session",
                    "cwd": env.project_root,
                    "prompt": prompt,
                    "last_assistant_message": answer,
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        env.drain_hooks();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    hook("SessionStart", "", "");
    hook("UserPromptSubmit", "first task", "");
    hook("Stop", "", "first answer");

    let agent_reports = || {
        // A peer's turn end spawns a detached digest helper, which would queue a report late.
        #[cfg(target_os = "linux")]
        crate::common::wait::wait_for_digest_helpers_to_exit(&env);
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                matches!(
                    message.sender,
                    rimz::store::message::MessageSender::Harness {
                        notice: rimz::store::message::HarnessNotice::AgentReport
                    }
                )
            })
            .collect::<Vec<_>>()
    };
    assert!(agent_reports().is_empty(), "no report for default launch");
    let first_wait = env
        .rimz()
        .args(["agents", "wait", "@peer", "--timeout", "5s"])
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .bounded_output()
        .unwrap();
    assert!(first_wait.status.success(), "{first_wait:?}");
    assert!(
        String::from_utf8_lossy(&first_wait.stdout).contains("first answer"),
        "wait reads the no-report peer's answer: {}",
        String::from_utf8_lossy(&first_wait.stdout)
    );

    // Simulate run-record GC removing the launch's run before a follow-up message lands.
    std::fs::remove_file(
        store
            .paths()
            .runs_dir
            .join(format!("{}.json", first.run_id)),
    )
    .unwrap();
    assert!(run::list(store.paths()).unwrap().is_empty());

    let peer = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.agent_id.as_str() == "peer-session")
        .unwrap();
    assert_eq!(peer.report_to, ReportTo::Nobody);

    let mut message = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &peer,
        "second task".into(),
        rimz::store::message::DeliveryGate::Any,
    );
    message.sender = rimz::store::message::MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("launch-session".into()),
        name: Some("planner".into()),
        profile: None,
        role: None,
        channel: None,
    };
    store
        .queue_message(&message, "test fake provider delivery")
        .unwrap();
    store
        .record_sent_batch(&[message], "test fake provider delivery")
        .unwrap();
    hook(
        "UserPromptSubmit",
        "Type: AGENT_MESSAGE\nFrom: @planner\nContent:\nsecond task",
        "",
    );
    hook("Stop", "", "second answer");

    let after = run::list(store.paths()).unwrap();
    assert_eq!(
        after.len(),
        1,
        "follow-up opens a run even after GC: {after:?}"
    );
    assert_eq!(after[0].report_to, ReportTo::Nobody, "{:?}", after[0]);
    let second_path = run::response_path(store.paths(), &after[0]).unwrap();
    assert_eq!(
        std::fs::read_to_string(second_path).unwrap().trim(),
        "second answer"
    );
    assert!(
        agent_reports().is_empty(),
        "no AGENT_REPORT on follow-up to no-report peer"
    );

    // An older-build peer row (carrying no `report_to`, decoded as `Launcher`) keeps reporting
    // follow-up turns.
    let mut legacy_peer = peer;
    legacy_peer.agent_id = AgentSessionId::from("legacy-session");
    legacy_peer.launch_id = Some(AgentSessionId::from("legacy-launch"));
    legacy_peer.name = Some("legacy".into());
    legacy_peer.report_to = ReportTo::Launcher;
    let adapter = rimz::agents::registry::definition_by_kind("claude").unwrap();
    let mut legacy_msg = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &legacy_peer,
        "legacy follow-up".into(),
        rimz::store::message::DeliveryGate::Any,
    );
    legacy_msg.sender = rimz::store::message::MessageSender::Agent {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("launch-session".into()),
        name: Some("planner".into()),
        profile: None,
        role: None,
        channel: None,
    };
    let opened = rimz::harness::run::record_run_delivery(
        store.paths(),
        &legacy_peer,
        adapter,
        &[legacy_msg],
        rimz::store::writer::DeliveryAckMatch::PromptCorrelated,
        &env.project_root,
        None,
    )
    .unwrap()
    .expect("legacy peer opens a run");
    assert_eq!(opened.report_to, ReportTo::Launcher);
}

/// `rimz message --create` from an agent launches a persistent peer with `ReportTo::Nobody`.
#[cfg(unix)]
#[test]
fn message_create_from_an_agent_opens_a_no_report_launch_run() {
    use rimz::harness::run;
    use rimz::store::run::ReportTo;

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::wait::register_calling_agent(&env);
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Test worker\nharness: claude\ncapabilities: [read]",
        "Work the task.",
    );
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    let session_name = workspace.session_name;
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let out = env
        .rimz()
        .args([
            "--mux",
            "zellij",
            "message",
            "--create",
            "@worker",
            "first task",
        ])
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &session_name)
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session_name} [Created 1s ago]\n"),
        )
        .bounded_output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let runs = run::list(env.store().paths()).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].report_to, ReportTo::Nobody, "{:?}", runs[0]);
}

/// An agent's `--continue` that refills a missing cell leaves the fresh row `ReportTo::Nobody`
/// when no seed resumes, when resumed seeds disagree, or when the resumed seed was launched by a
/// human or another agent; it keeps `ReportTo::Launcher` only when its own resumed seeds agree.
#[cfg(unix)]
#[test]
fn agent_continue_refilled_cell_defaults_to_nobody_unless_own_seeds_agree_on_launcher() {
    use rimz::agents::{LaunchedBy, ReportTo};

    let caller = LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "launch-session".into(),
    };
    let other = LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "other-launcher".into(),
    };
    let seed_closed = |env: &Env,
                       kind: &str,
                       session_id: &str,
                       name: &str,
                       launched_by: Option<LaunchedBy>,
                       report_to: ReportTo,
                       team: Option<(&str, &str)>,
                       group_ordinal: Option<u32>| {
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        let kind = AgentKind::new_unchecked(kind);
        let mut launch = LaunchParams {
            launched_by: launched_by.map(Box::new),
            report_to,
            ..LaunchParams::default()
        };
        if let Some((team_name, role_name)) = team {
            launch.team = Some(team_name.to_owned());
            launch.role = Some(role_name.to_owned());
        }
        if let Some(ordinal) = group_ordinal {
            launch.launch_group = Some("cohort-1".to_owned());
            launch.launch_ordinal = Some(ordinal);
        }
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: session_id.into(),
                    launch_id: Some(session_id.into()),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch,
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        session_id,
                        u32::MAX,
                        None,
                    )),
                    worktree_path: Some(workspace.worktree_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed closed session");
        let transcript = env.home_root.join(format!("{session_id}.jsonl"));
        std::fs::write(&transcript, "{}\n").expect("write conversation");
        let mut observation =
            AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Ended);
        observation.transcript_path = Some(transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                kind.as_str(),
                "SessionEnd",
                &observation,
            ))
            .expect("close session");
    };

    let run_case = |label: &str,
                    spec: &str,
                    fresh_kind: &str,
                    setup: &dyn Fn(&Env)|
     -> (&'static str, ReportTo) {
        let _ = label;
        let env = Env::new();
        env.record(&env.project_root);
        for kind in ["claude", "codex"] {
            env.install_agent_hooks(kind);
        }
        crate::common::trust_claude_project(&env, &env.project_root);
        crate::common::trust_codex_preflight_hooks(&env);
        crate::common::trust_codex_project(&env, &env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        crate::common::wait::register_calling_agent(&env);
        let claude_shim = write_env_dump_shim(&env, "claude");
        let codex_shim = write_env_dump_shim(&env, "codex");
        let _ = std::fs::copy(codex_shim.join("codex"), claude_shim.join("codex"));
        setup(&env);

        let workspace = env.resolve_workspace(&env.project_root);
        let session_name = workspace.session_name;
        let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &session_name,
            serde_json::from_str(panes).unwrap(),
        );
        let out = env
            .rimz()
            .args(["--mux", "zellij", "agents", spec, "--continue"])
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &session_name)
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "launch-session")
            .env("PATH", path_with_front(&claude_shim))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session_name} [Created 1s ago]\n"),
            )
            .bounded_output()
            .unwrap();
        assert!(
            out.status.success(),
            "continue failed ({label}): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let agents = env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let fresh = agents
            .iter()
            .find(|agent| {
                agent.kind.as_str() == fresh_kind
                    && agent.launched_by.as_ref() == Some(&caller)
                    && agent.ended_at.is_none()
            })
            .unwrap_or_else(|| panic!("{label}: fresh refilled row missing: {agents:?}"));
        ("", fresh.report_to)
    };

    let cases: Vec<(&str, ReportTo, ReportTo)> = vec![
        (
            "no resumed seed (team held by pending board)",
            run_case("no-seed", "solo", "codex", &|env| {
                crate::common::write_definition(
                    env,
                    "agents",
                    "worker",
                    "description: Worker\nharness: codex\ncapabilities: [read]",
                    "Work.",
                );
                crate::common::write_definition(
                    env,
                    "teams",
                    "solo",
                    "description: Solo\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
                    "Work.",
                );
                // Seed a closed team member whose conversation file is absent while the board
                // stays open, so `plan_cohort_resume` opens the seat fresh with zero resumed seeds.
                seed_closed(
                    env,
                    "codex",
                    "gone-lead",
                    "lead",
                    Some(caller.clone()),
                    ReportTo::Launcher,
                    Some(("solo", "lead")),
                    None,
                );
                std::fs::remove_file(env.home_root.join("gone-lead.jsonl")).unwrap();
                let solo: rimz::config::Team = toml::from_str(concat!(
                    "stages = ['Build']\nleader = 'lead'\n",
                    "[[roles]]\nrole = 'lead'\nprofile = 'worker'\nowns = ['Build']",
                ))
                .unwrap();
                rimz::harness::team_notes::register(
                    &env.store(),
                    &env.project_root,
                    "solo",
                    &solo,
                    rimz::harness::team_notes::Launch::Fresh,
                )
                .unwrap();
                let board_path = rimz::harness::scratch::durable_board_path(&env.project_root);
                std::fs::write(
                    &board_path,
                    "---\nteam: solo\nstage: Build\n---\n\n## Goal\nShip it.\n",
                )
                .unwrap();
            })
            .1,
            ReportTo::Nobody,
        ),
        (
            "resumed seeds disagree",
            run_case("disagree", "claude,claude,codex", "codex", &|env| {
                seed_closed(
                    env,
                    "claude",
                    "seed-a",
                    "peer-a",
                    Some(caller.clone()),
                    ReportTo::Launcher,
                    None,
                    Some(0),
                );
                seed_closed(
                    env,
                    "claude",
                    "seed-b",
                    "peer-b",
                    Some(caller.clone()),
                    ReportTo::Nobody,
                    None,
                    Some(1),
                );
            })
            .1,
            ReportTo::Nobody,
        ),
        (
            "resumed seed launched by human",
            run_case("human-seed", "claude,codex", "codex", &|env| {
                seed_closed(
                    env,
                    "claude",
                    "human-seed",
                    "human-peer",
                    None,
                    ReportTo::Launcher,
                    None,
                    Some(0),
                );
            })
            .1,
            ReportTo::Nobody,
        ),
        (
            "resumed seed launched by other agent",
            run_case("other-seed", "claude,codex", "codex", &|env| {
                seed_closed(
                    env,
                    "claude",
                    "other-seed",
                    "other-peer",
                    Some(other.clone()),
                    ReportTo::Launcher,
                    None,
                    Some(0),
                );
            })
            .1,
            ReportTo::Nobody,
        ),
        (
            "same launcher resumed seeds all carry Launcher",
            run_case("same-launcher", "claude,codex", "codex", &|env| {
                seed_closed(
                    env,
                    "claude",
                    "own-seed",
                    "own-peer",
                    Some(caller.clone()),
                    ReportTo::Launcher,
                    None,
                    Some(0),
                );
            })
            .1,
            ReportTo::Launcher,
        ),
    ];
    let observed: Vec<(&str, ReportTo)> = cases.iter().map(|(l, got, _)| (*l, *got)).collect();
    let expected: Vec<(&str, ReportTo)> = cases.iter().map(|(l, _, want)| (*l, *want)).collect();
    assert_eq!(observed, expected);
}

/// Passing `--report` from a plain shell (no agent launcher, no loop fire) launches and prints a
/// stderr note saying no report is sent, for an agent, a one-task run, and a team (with the team's
/// `rimz teams wait` command). `--report=false` and agent-made launches print no note.
#[cfg(unix)]
#[test]
fn shell_launch_with_report_notes_no_recipient_for_agent_and_team_only() {
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::trust_claude_project(&env, &env.home_root.join("project-worktrees/team-note"));
    crate::common::wait::register_calling_agent(&env);
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Test worker\nharness: claude\ncapabilities: [read]",
        "Work the task.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "solo",
        "description: Solo team\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    let session_name = workspace.session_name;
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &session_name,
        serde_json::from_str(panes).unwrap(),
    );

    let run = |args: &[&str], as_agent: bool| {
        let mut cmd = env.rimz();
        cmd.args(["--mux", "zellij"])
            .args(args)
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &session_name)
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session_name} [Created 1s ago]\n"),
            );
        if as_agent {
            cmd.env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "launch-session");
        }
        let out = cmd.bounded_output().unwrap();
        assert!(
            out.status.success(),
            "args={args:?} as_agent={as_agent}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    let shell_agent = run(
        &["agents", "worker", "--bg", "--new-tab", "--report", "do x"],
        false,
    );
    let shell_agent_false = run(
        &[
            "agents",
            "worker",
            "--bg",
            "--new-tab",
            "--report=false",
            "do y",
        ],
        false,
    );
    let shell_one_task = run(
        &["agents", "worker", "--stay", "false", "--report", "do one"],
        false,
    );
    let shell_team = run(
        &["teams", "solo", "-w", "team-note", "--report", "ship"],
        false,
    );
    let agent_launch = run(
        &["agents", "worker", "--bg", "--new-tab", "--report", "do z"],
        true,
    );

    assert!(
        shell_agent.contains("no agent launched this, so `--report` sends no report")
            && !shell_agent.contains("To block until Done:"),
        "shell agent --report stderr: {shell_agent}"
    );
    assert!(
        !shell_agent_false.contains("no agent launched this"),
        "shell agent --report=false must print no note: {shell_agent_false}"
    );
    assert!(
        shell_one_task.contains("no agent launched this, so `--report` sends no report")
            && !shell_one_task.contains("To block until Done:"),
        "shell --stay false --report stderr: {shell_one_task}"
    );
    assert!(
        shell_team.contains(
            "note: no agent launched this, so `--report` sends no report\nTo block until Done: rimz teams wait solo#team-note\n"
        ),
        "shell team --report stderr: {shell_team}"
    );
    assert!(
        !agent_launch.contains("no agent launched this"),
        "agent-launched --report must print no note: {agent_launch}"
    );
}

#[cfg(unix)]
#[test]
fn over_limit_agent_launch_refuses_before_creating_runtime_state() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let launch_id = AgentSessionId::from("launch_caller");
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("provider-caller"),
                launch_id: Some(launch_id.clone()),
                agent_name: "caller".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    launch_depth: Some(3),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("main".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed launched caller");

    let output = env
        .rimz()
        .args(["agents", "claude", "--worktree=depth-refused"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "codex")
        .env(rimz::harness::launch::ENV_AGENT_ID, launch_id.as_str())
        .output()
        .expect("run nested launch");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "nested launch unexpectedly succeeded"
    );
    assert!(stderr.contains("launch refused"), "{stderr}");
    assert!(stderr.contains("maximum chain length of 3"), "{stderr}");
    assert!(stderr.contains("do not retry"), "{stderr}");
    assert!(!stderr.contains("--top-level"), "{stderr}");
    assert_eq!(
        env.store().read_events().expect("read events").len(),
        1,
        "refusal must not append a provisional launch"
    );
    assert!(
        !env.home_root
            .join("project-worktrees")
            .join("depth-refused")
            .exists(),
        "refusal must precede worktree creation"
    );
}

#[cfg(unix)]
#[test]
fn molt_from_user_shell_refuses_before_creating_runtime_state() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["agents", "molt", "note"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("/rimz-molt"), "{stderr}");
    assert!(stderr.contains("only inside an agent"), "{stderr}");
    let paths = env.state_path_for(&env.project_root);
    assert!(!paths.workspace_record.exists());
    assert!(!paths.events_log.exists());
}

#[test]
fn molt_refuses_children_unresolved_callers_and_empty_notes_without_appending() {
    for (scenario, code, expected) in [
        (
            "child",
            1,
            "subagents cannot molt; finish and report to your caller; do not retry this command",
        ),
        ("unresolved", 1, "do not retry this command"),
        ("empty", 2, "NOTE or --stdin"),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        if scenario != "unresolved" {
            crate::common::wait::register_calling_agent_with_launch(
                &env,
                LaunchParams {
                    parent_agent_id: (scenario == "child").then(|| "parent".into()),
                    parent_agent_kind: (scenario == "child")
                        .then(|| AgentKind::new_unchecked("claude")),
                    launch_depth: (scenario == "child").then_some(0),
                    ..Default::default()
                },
            );
        }
        let before = env.store().read_events().unwrap().len();
        let mut command = crate::common::wait::agent_wait(&env);
        command.args(["agents", "molt"]);
        if scenario != "empty" {
            command.arg("note");
        }
        let output = command.bounded_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{scenario}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{scenario}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(env.store().read_events().unwrap().len(), before);
    }
}

#[cfg(unix)]
#[test]
fn molt_at_chain_cap_keeps_handle_generation_note_and_launcher_beside_the_caller() {
    // `receipt_fails`: a failed receipt write still books the replaced session's close.
    for (placement_fails, fresh, receipt_fails) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let env = Env::new();
        env.install_agent_hooks("claude");
        env.install_agent_hooks("codex");
        env.record(&env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\nmax-chain-length = 3\n",
        )
        .unwrap();
        for kind in ["claude", "codex"] {
            crate::common::write_definition(&env, "agents", kind, "description: Base", "Base.");
        }
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\ntier: senior\ntools: [Bash]",
            "Work.",
        );
        crate::common::trust_codex_preflight_hooks(&env);
        crate::common::trust_codex_project(&env, &env.project_root);
        crate::common::trust_claude_project(&env, &env.project_root);
        env.runtime_paths().ensure_dirs().unwrap();
        env.publish_rate_limits(&rimz::agents::account::RateLimitsCache {
            entries: [(
                rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                rimz::agents::account::RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(
                                jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1),
                            ),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        });
        let launcher = rimz::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "launch_root".into(),
        };
        let launch = LaunchParams {
            profile: Some("worker".into()),
            tier: Some(Box::new(rimz::agents::TierStamp {
                tier: rimz::config::tiers::ModelTier::Senior,
                model: "opus[1m]".into(),
                used_tier: None,
                unbuildable: Vec::new(),
                skipped: vec![rimz::agents::TierSkip {
                    model: "astra".into(),
                    reason: rimz::agents::TierSkipReason::LoggedOut,
                }],
            })),
            launch_depth: Some(3),
            launched_by: Some(Box::new(launcher.clone())),
            record: Some(Box::new(rimz::agents::LaunchRecord {
                model: Some("opus[1m]".into()),
                ..Default::default()
            })),
            ..Default::default()
        };
        register_paned_planner(&env, launch, None);
        arm_owed_to_planner(&env);
        let workspace = env.resolve_workspace(&env.project_root);
        let shim = write_env_dump_shim(&env, "claude");
        write_env_dump_shim(&env, "codex");
        let shell = write_fake_login_shell(&env, "molt-shell", &[]);
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &workspace.session_name,
            Vec::new(),
        );
        let log = env.home_root.join("molt-mux.log");
        let zellij = |command: &mut std::process::Command| {
            command
                .env("ZELLIJ_PANE_ID", "1")
                .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
                .env(
                    "RIMZ_ZELLIJ_BIN",
                    crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
                )
                .env("RIMZ_TEST_ZELLIJ_LOG", &log)
                .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_PANES",
                    r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#,
                )
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{} [Created 1s ago]\n", workspace.session_name),
                );
        };
        let run = || {
            let mut command = crate::common::wait::agent_wait(&env);
            command
                .args(["--mux", "zellij", "agents", "molt", "continue the work"])
                .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
                .env("PATH", path_with_front(&shim))
                .env("SHELL", &shell);
            zellij(&mut command);
            if fresh {
                // `--effort` triggers a fresh molt without pinning Claude, so the tier walk
                // still moves past rate-limited `opus` onto `astra` and exercises molt `--effort`.
                command.args(["--effort", "high"]);
            }
            if placement_fails {
                command.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_PANE", "1");
            }
            if receipt_fails {
                return command
                    .stdout(std::fs::File::create("/dev/full").unwrap())
                    .output()
                    .unwrap();
            }
            command.bounded_output().unwrap()
        };
        let output = run();
        assert_eq!(
            output.status.success(),
            !placement_fails && !receipt_fails,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let agents = env
            .store()
            .runtime_projection(rimz::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let successor = agents
            .iter()
            .find(|agent| agent.launch_id.as_deref() == Some("launch-session") && agent.epoch == 1)
            .expect("the fresh session is recorded under the same launch even on failed placement");
        assert_eq!(successor.name.as_deref(), Some("planner"));
        assert_eq!(successor.launch_depth, Some(3));
        assert_eq!(successor.launched_by.as_ref(), Some(&launcher));
        // The note, then the briefing on the wait and the child it is owed.
        assert!(
            successor
                .first_prompt
                .as_deref()
                .is_some_and(|prompt| prompt
                    .starts_with("continue the work Type: SWAP_BRIEFING From: @rimz")),
            "{:?}",
            successor.first_prompt
        );
        assert_eq!(
            successor.record.as_ref().unwrap().model.as_deref(),
            Some(if fresh { "astra" } else { "opus[1m]" })
        );
        if fresh {
            assert_eq!(
                successor.record.as_ref().unwrap().effort.as_deref(),
                Some("high")
            );
        }
        let stamp = successor.tier.as_ref().unwrap();
        assert_eq!(stamp.model, if fresh { "astra" } else { "opus[1m]" });
        assert_eq!(stamp.skipped[0].model, if fresh { "opus" } else { "astra" });
        let stops = rimz::store::idle_stop::read(env.store().paths());
        let assists = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        assert_eq!(
            assists
                .iter()
                .filter(|record| serde_json::to_value(record).unwrap()["assist"] == "tier_fallback")
                .count(),
            usize::from(fresh && !placement_fails),
            "a replayed stamp is not a fresh tier move"
        );
        assert_eq!(
            assists
                .iter()
                .filter(|record| serde_json::to_value(record).unwrap()["assist"] == "molt")
                .count(),
            usize::from(!placement_fails)
        );
        // The replaced session stays open, booked to close when its turn ends.
        let booked: Vec<_> = stops
            .iter()
            .map(|stop| (stop.agent_id.as_str(), stop.stop.after_secs))
            .collect();
        assert_eq!(
            booked,
            if placement_fails {
                Vec::new()
            } else {
                vec![("provider-session", 0)]
            },
            "{stops:?}"
        );
        let trace = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(!trace.contains("close-pane"), "{trace}");
        assert!(
            trace.contains("new-pane") && !trace.contains("new-tab"),
            "{trace}"
        );
        if placement_fails {
            assert_eq!(successor.status, rimz::agents::AgentStatus::Failed);
            assert!(successor.agent_id.is_provisional());
            assert_eq!(crate::common::wait::wait_instances(&env).0.len(), 1);
        } else if !receipt_fails {
            assert_planner_kept_what_it_was_owed(&env);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "molted @planner#root into a fresh session beside this one; this session \
                 closes when this turn ends\nnext: rimz agents show @planner#root\n"
            );
            // The replaced session's turn end hands its close to the helper, which closes
            // its pane and withdraws the booking.
            let mut feed = env.hook_command("claude");
            zellij(&mut feed);
            let payload =
                serde_json::json!({"hook_event_name": "Stop", "session_id": "provider-session"});
            let fed = env
                .spawn_payload(feed, &payload.to_string())
                .wait_with_output()
                .unwrap();
            assert!(fed.status.success(), "{fed:?}");
            let mut drain = env.rimz();
            drain
                .args(["hooks", "drain", "--once", "--project-root"])
                .arg(&env.project_root);
            zellij(&mut drain);
            assert!(drain.output().unwrap().status.success());
            // The helper closes the pane before it withdraws the booking, so wait for both.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !(std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("close-pane")
                && rimz::store::idle_stop::read(env.store().paths()).is_empty())
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let trace = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(trace.contains("close-pane"), "{trace}");
            assert!(
                rimz::store::idle_stop::read(env.store().paths()).is_empty(),
                "the close withdraws its booking"
            );
        }
    }
}

/// Registers the calling agent `@planner` (session `provider-session`,
/// launch `launch-session`) in pane `zellij:terminal_1`, beside which a swap
/// opens its fresh session; `transcript` makes the session resumable.
fn register_paned_planner(env: &Env, launch: LaunchParams, transcript: Option<&std::path::Path>) {
    crate::common::wait::register_calling_agent_with_launch(env, launch.clone());
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation = AgentLifecycleObservation::new(
        Some("provider-session".into()),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some("planner".to_owned());
    observation.launch = launch;
    observation.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_1").unwrap());
    observation.transcript_path = transcript.map(|path| path.display().to_string());
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
}

/// Arms a self wait for `@planner` and seeds its running child `@kit`.
fn arm_owed_to_planner(env: &Env) {
    let parked = rimz::store::message::MessageRecord::new_for_card(
        env.resolve_workspace(&env.project_root).workspace_id,
        AgentKind::new_unchecked("claude"),
        "provider-session".into(),
        Some("planner".into()),
        "rebase first".into(),
        rimz::store::message::DeliveryGate::Done,
    )
    .with_launch_id(Some("launch-session".into()));
    env.store()
        .queue_message(
            &parked,
            &env.resolve_workspace(&env.project_root).session_name,
        )
        .unwrap();
    let output = crate::common::wait::agent_wait(env)
        .args(["watch", "pr=merged"])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    crate::common::wait::register_agent(
        env,
        "kit-session",
        "launch_kit",
        "kit",
        LaunchParams {
            parent_agent_id: Some("launch-session".into()),
            parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
            launch_depth: Some(1),
            ..Default::default()
        },
    );
}

/// What a swap of `@planner` must leave standing: one holder at epoch 1
/// under the same handle and launch, its self wait, and its running child.
fn assert_planner_kept_what_it_was_owed(env: &Env) {
    let rows = env.store().audit_rows().unwrap();
    let holders = rimz::agents::state::LaunchHolders::new(rows.iter());
    let planner = rows
        .iter()
        .filter(|row| row.launch_id.as_deref() == Some("launch-session") && !holders.replaced(row))
        .collect::<Vec<_>>();
    assert_eq!(planner.len(), 1, "{planner:#?}");
    assert_eq!(
        (
            planner[0].name.as_deref(),
            planner[0].epoch,
            planner[0].ended_at
        ),
        (Some("planner"), 1, None)
    );
    let waits = crate::common::wait::wait_instances(env);
    assert_eq!(waits.0.len(), 1, "the self wait is still armed: {waits:?}");
    let kit = rows
        .iter()
        .find(|row| row.agent_id == "kit-session")
        .unwrap();
    assert_eq!(kit.ended_at, None, "the child keeps running");
}

/// Restarts `@planner` with a self wait and a running child, `resumed` from
/// a recorded conversation or fresh. `bound` stands in for the replacement's
/// wrapper; without it nothing binds and the swap's bind wait runs out.
#[cfg(unix)]
fn restart_owed_planner(resumed: bool, bound: bool) -> (Env, std::process::Output) {
    let panes =
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#;
    let (env, mut command) = owed_planner_restart(resumed, panes);
    if bound {
        command.env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1");
    } else {
        command.env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "300");
    }
    let output = command.bounded_output().unwrap();
    (env, output)
}

/// The room of [`restart_owed_planner`], `@planner` in `zellij:terminal_1`, and the restart
/// command, whose room lists the zellij `panes` (JSON) and whose mux calls go to `mux.log`
/// under the fixture home.
#[cfg(unix)]
fn owed_planner_restart(resumed: bool, panes: &str) -> (Env, std::process::Command) {
    owed_planner_restart_of("@planner", resumed, panes)
}

/// [`owed_planner_restart`], restarting the agent `target` names.
#[cfg(unix)]
fn owed_planner_restart_of(
    target: &str,
    resumed: bool,
    panes: &str,
) -> (Env, std::process::Command) {
    let env = Env::new();
    env.install_agent_hooks("claude");
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::trust_claude_project(&env, &env.project_root);
    let transcript = env.home_root.join("planner.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    register_paned_planner(
        &env,
        LaunchParams::default(),
        resumed.then_some(&*transcript),
    );
    arm_owed_to_planner(&env);
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "swap-shell", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let mut command = env.rimz();
    command
        .args([
            "--mux",
            "zellij",
            "agents",
            "restart",
            target,
            "--no-continue",
        ])
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        );
    (env, command)
}

#[cfg(unix)]
#[test]
fn restart_keeps_the_agent_its_wait_and_its_child_fresh_or_resumed() {
    for resumed in [false, true] {
        let (env, output) = restart_owed_planner(resumed, true);
        let workspace = env.resolve_workspace(&env.project_root);
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            receipt.starts_with("restarted @planner")
                && receipt.contains(if resumed {
                    " (resumed session provider-session)"
                } else {
                    " fresh — "
                })
                && !receipt.contains("dropped"),
            "{receipt}"
        );
        let rows = env.store().audit_rows().unwrap();
        let prompt = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
            .and_then(|row| row.first_prompt.clone());
        assert_eq!(
            prompt
                .as_deref()
                .map(|prompt| prompt.starts_with("Type: SWAP_BRIEFING From: @rimz")),
            (!resumed).then_some(true),
            "a fresh session opens on the briefing, a resumed one on none: {prompt:?}"
        );
        if resumed {
            // The new process registers under the same session; the old
            // process's end, stamped with the epoch it ran under, comes late.
            for (signal, epoch) in [
                (LifecycleSignal::Registered, Some(1)),
                (LifecycleSignal::Ended, None),
            ] {
                let mut observation =
                    AgentLifecycleObservation::new(Some("provider-session".into()), signal);
                observation.launch_id = Some("launch-session".into());
                observation.launch.epoch = epoch;
                observation.pane_id =
                    Some(rimz::ids::PaneId::parse("zellij:terminal_9999").unwrap());
                env.store()
                    .append_event(&EventEnvelope::agent_lifecycle(
                        workspace.workspace_id.clone(),
                        &workspace.session_name,
                        "claude",
                        "seed",
                        &observation,
                    ))
                    .unwrap();
            }
        }
        assert_planner_kept_what_it_was_owed(&env);
        assert_the_wait_follows_the_planner(&env, resumed);
        if !resumed {
            assert_the_parked_message_follows_the_planner(&env);
        }
    }
}

/// Guards a spawned `sleep` owner so a panic never leaves a live child holding test pipes.
#[cfg(unix)]
struct OwnerProcessGuard(Option<std::process::Child>);

#[cfg(unix)]
impl OwnerProcessGuard {
    fn spawn() -> Self {
        use crate::common::ScrubSessionEnvExt as _;
        let mut command = std::process::Command::new("sleep");
        command.arg("30").scrub_session_env();
        Self(Some(command.spawn().expect("spawn dummy agent process")))
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().expect("owner still held").id()
    }

    fn wait_reaped(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
impl Drop for OwnerProcessGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
#[test]
fn fresh_restart_stop_receipt_resumes_the_holder_session() {
    let cases = [
        (
            "real_without_conversation",
            false,
            "old-session",
            "no recorded conversation",
        ),
        (
            "provisional",
            true,
            "launch_scout",
            "no session recorded yet",
        ),
    ];
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (label, provisional, old_id, fresh_reason) in cases {
        let env = Env::new();
        env.install_agent_hooks("claude");
        env.record(&env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        crate::common::trust_claude_project(&env, &env.project_root);
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();

        let launch_scope = rimz::store::writer::AgentLaunchScope {
            session_name: workspace.session_name.clone(),
            cwd: env.project_root.clone(),
            branch: None,
            description: None,
        };
        let initial = store
            .begin_agent_launch_batch(
                &[rimz::store::writer::AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "launch_scout".into(),
                    name: rimz::store::writer::AgentLaunchName::Explicit("scout".into()),
                    login: rimz::store::writer::LaunchLogin::RoomDefault,
                    launch: LaunchParams::default(),
                    run_id: None,
                    prompt: None,
                }],
                launch_scope,
            )
            .unwrap()
            .single_identity()
            .unwrap()
            .clone();
        store
            .bind_agent_launch(
                &initial,
                &workspace.session_name,
                &env.project_root,
                &rimz::ids::PaneId::parse("zellij:terminal_1").unwrap(),
                None,
            )
            .unwrap();
        if !provisional {
            let mut observation =
                AgentLifecycleObservation::new(Some(old_id.into()), LifecycleSignal::Registered);
            observation.agent_name = Some("scout".to_owned());
            observation.launch_id = Some("launch_scout".into());
            observation.launch.epoch = Some(0);
            observation.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_1").unwrap());
            observation.transcript_path = Some(
                env.home_root
                    .join("missing-old-transcript.jsonl")
                    .display()
                    .to_string(),
            );
            observation.runtime_owner = Some(rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                old_id,
            ));
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    "SessionStart",
                    &observation,
                ))
                .unwrap();
        }

        let shim = write_env_dump_shim(&env, "claude");
        let shell = write_fake_login_shell(&env, "swap-shell", &[]);
        let restart_panes =
            r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#;
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &workspace.session_name,
            serde_json::from_str(restart_panes).unwrap(),
        );
        let restart = env
            .rimz()
            .args([
                "--mux",
                "zellij",
                "agents",
                "restart",
                "@scout",
                "--no-continue",
            ])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim))
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env(
                "RIMZ_TEST_ZELLIJ_LOG",
                env.home_root.join("restart-mux.log"),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", restart_panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
            .bounded_output()
            .unwrap();
        let restart_stdout = String::from_utf8_lossy(&restart.stdout);
        let restart_stderr = String::from_utf8_lossy(&restart.stderr);
        assert!(
            restart.status.success(),
            "{label}: restart failed: stdout={restart_stdout} stderr={restart_stderr}"
        );
        assert!(
            restart_stdout.contains(&format!("fresh — {fresh_reason}")),
            "{label}: expected fresh restart ({fresh_reason}), got: {restart_stdout}"
        );

        let holder_transcript = env.home_root.join("holder-transcript.jsonl");
        std::fs::write(&holder_transcript, "{}\n").unwrap();
        let mut holder_owner = OwnerProcessGuard::spawn();
        let mut reg = AgentLifecycleObservation::new(
            Some("holder-session".into()),
            LifecycleSignal::Registered,
        );
        reg.agent_name = Some("scout".to_owned());
        reg.launch_id = Some("launch_scout".into());
        reg.launch.epoch = Some(1);
        reg.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_2").unwrap());
        reg.transcript_path = Some(holder_transcript.display().to_string());
        reg.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "holder-session",
            holder_owner.pid(),
        ));
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &reg,
            ))
            .unwrap();

        let stop_panes_path = env.home_root.join("stop-panes.json");
        let stop_panes =
            r#"[{"id":2,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"}]"#;
        std::fs::write(&stop_panes_path, stop_panes).unwrap();
        let stop = env
            .rimz()
            .args(["--mux", "zellij", "agents", "stop", "@scout"])
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("stop-mux.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &stop_panes_path)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "3000")
            .bounded_output()
            .unwrap();
        holder_owner.wait_reaped();
        let stop_stdout = String::from_utf8_lossy(&stop.stdout);
        let stop_stderr = String::from_utf8_lossy(&stop.stderr);
        assert!(
            stop.status.success(),
            "{label}: stop failed: stdout={stop_stdout} stderr={stop_stderr}"
        );
        let printed_command = stop_stdout
            .lines()
            .find_map(|line| line.split_once("; resume: ").map(|(_, cmd)| cmd.trim()))
            .unwrap_or_else(|| panic!("{label}: stop receipt lacked resume hint: {stop_stdout}"));
        assert_eq!(printed_command, "rimz agents resume @scout", "{label}");

        // Prove the Audit projection holds both rows under the shared name before running the hint.
        let audit = store.runtime_projection(rimz::RuntimeScope::Audit).unwrap();
        let mut scout_rows = audit
            .agents
            .iter()
            .filter(|row| row.name.as_deref() == Some("scout"))
            .map(|row| (row.agent_id.to_string(), row.epoch, row.replaced))
            .collect::<Vec<_>>();
        scout_rows.sort_by_key(|(_, epoch, _)| *epoch);
        assert_eq!(
            scout_rows,
            vec![
                (old_id.to_owned(), 0, true),
                ("holder-session".to_owned(), 1, false),
            ],
            "{label}: Audit must hold both the replaced row and the holder under @scout"
        );

        let args = shlex::split(printed_command).unwrap();
        assert_eq!(args.first().map(String::as_str), Some("rimz"), "{label}");
        let resume_log = env.home_root.join("resume-mux.log");
        let resume = env
            .rimz()
            .arg("--mux")
            .arg("zellij")
            .args(&args[1..])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&shim))
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &resume_log)
            .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let resume_stdout = String::from_utf8_lossy(&resume.stdout).trim().to_owned();
        let resume_stderr = String::from_utf8_lossy(&resume.stderr).trim().to_owned();
        let resumed_session = resume.status.success().then(|| {
            let trace = std::fs::read_to_string(&resume_log).unwrap();
            let layout: String = serde_json::from_str(
                trace
                    .lines()
                    .find_map(|line| line.strip_prefix("layout-json\t"))
                    .unwrap_or_else(|| panic!("{label}: missing layout-json in trace:\n{trace}")),
            )
            .unwrap();
            let document: kdl::KdlDocument = layout.parse().unwrap();
            let (_, argv) = crate::common::resumed_pane(&document)
                .unwrap_or_else(|| panic!("{label}: missing resume pane in layout:\n{layout}"));
            let path_index = argv
                .iter()
                .position(|arg| arg == "--request-file")
                .unwrap_or_else(|| panic!("{label}: missing --request-file in argv: {argv:?}"));
            let payload = std::fs::read_to_string(&argv[path_index + 1]).unwrap();
            let request =
                rimz::harness::launch::decode_exec_request("claude", None, &payload).unwrap();
            match request.action {
                ExecAction::Resume { session_id, .. } => session_id,
                other => panic!("{label}: expected ExecAction::Resume, got {other:?}"),
            }
        });
        results.push((
            label,
            resume.status.success(),
            resume_stdout,
            resume_stderr,
            resumed_session,
        ));
        expected.push((
            label,
            true,
            "resumed claude:scout (holder-session)".to_owned(),
            String::new(),
            Some("holder-session".to_owned()),
        ));
    }
    assert_eq!(results, expected);
}

/// The message parked for `@planner` before its swap reaches the new session
/// alone once that session is live. The test process stands in for the
/// replacement's runtime owner by binding the reservation again, since the
/// swap's own stand-in bind exited with the restart command.
fn assert_the_parked_message_follows_the_planner(env: &Env) {
    let workspace = env.resolve_workspace(&env.project_root);
    let holder = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
        .unwrap()
        .clone();
    let identity = rimz::store::writer::AgentLaunchIdentity {
        kind: holder.kind.clone(),
        agent_id: holder.agent_id.clone(),
        launch_id: Some("launch-session".into()),
        name: "planner".into(),
        name_explicit: false,
        launch: LaunchParams {
            epoch: Some(1),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    env.store()
        .bind_agent_launch(
            &identity,
            &workspace.session_name,
            &env.project_root,
            &rimz::ids::PaneId::parse("zellij:terminal_9999").unwrap(),
            None,
        )
        .unwrap();
    let messages = env.store().list_pending_messages().unwrap();
    let parked = messages
        .iter()
        .find(|message| message.text == "rebase first")
        .unwrap_or_else(|| panic!("the parked message is still queued: {messages:#?}"));
    let snapshot = env.store().snapshot().unwrap();
    let receivers = rimz::address::addressable_agents(&snapshot)
        .into_iter()
        .filter(|agent| parked.card_ref().matches(agent.card_ref()))
        .map(|agent| (agent.agent_id.clone(), agent.epoch))
        .collect::<Vec<_>>();
    assert_eq!(
        receivers,
        vec![(holder.agent_id.clone(), 1)],
        "only the new session receives the parked message"
    );
}

/// The self wait `@planner` armed before its swap is the holder's: stored
/// under the agent's launch and, while the new session is still starting,
/// fired into the queue for it. The swap's wrapper has exited here, so its
/// card is expelled and the agent-side views are checked in a live room.
fn assert_the_wait_follows_the_planner(env: &Env, resumed: bool) {
    let waits = crate::common::wait::wait_instances(env);
    let (name, entry) = waits.0.iter().next().expect("the self wait is armed");
    let target = entry.wait.as_ref().unwrap();
    assert_eq!(
        (target.kind.as_str(), target.session.as_str()),
        ("claude", "launch-session"),
        "a wait stores its agent's launch"
    );
    if !resumed {
        // The replaced process's end arrives once its pane closes.
        append_planner_lifecycle(env, "provider-session", LifecycleSignal::Ended, None);
        let fired = env
            .rimz()
            .args(["loop", "fire", name])
            .bounded_output()
            .unwrap();
        assert!(
            fired.status.success(),
            "{}",
            String::from_utf8_lossy(&fired.stderr)
        );
        let rows = env.store().audit_rows().unwrap();
        let holder = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
            .unwrap();
        let messages = env.store().list_pending_messages().unwrap();
        let wake = messages
            .iter()
            .find(|message| {
                message.launch_id.as_deref() == Some("launch-session")
                    && message.text != "rebase first"
            })
            .unwrap_or_else(|| panic!("the wake is queued for the agent: {messages:#?}"));
        assert_eq!(
            (&wake.agent_id, wake.status),
            (
                &holder.agent_id,
                rimz::store::message::MessageStatus::Queued
            ),
            "a starting holder gets the wake parked: {wake:#?}"
        );
    }
}

/// Appends one lifecycle observation for a session of `@planner`'s launch.
fn append_planner_lifecycle(env: &Env, session: &str, signal: LifecycleSignal, epoch: Option<u32>) {
    let mut observation = AgentLifecycleObservation::new(Some(session.into()), signal);
    observation.launch_id = Some("launch-session".into());
    observation.launch.epoch = epoch;
    observation.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_9999").unwrap());
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "seed",
            &observation,
        ))
        .unwrap();
}

#[cfg(unix)]
#[test]
fn restart_whose_replacement_never_binds_leaves_the_agent_in_its_old_session() {
    let (env, output) = restart_owed_planner(false, false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("restart of @planner")
            && stderr.contains("failed: the replacement did not start (")
            && stderr.contains(
                "is still running in its old session, and nothing owed to it was touched"
            ),
        "{stderr}"
    );
    let rows = env.store().audit_rows().unwrap();
    let reservation = rows
        .iter()
        .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
        .expect("the reservation is recorded");
    assert!(
        reservation.agent_id.is_provisional() && reservation.session_over(),
        "{reservation:#?}"
    );
    let holders = rimz::agents::state::LaunchHolders::new(rows.iter());
    let old = rows
        .iter()
        .find(|row| row.agent_id == "provider-session")
        .unwrap();
    assert!(!holders.replaced(old) && old.ended_at.is_none(), "{old:#?}");
    assert_eq!(crate::common::wait::wait_instances(&env).0.len(), 1);
    let kit = rows
        .iter()
        .find(|row| row.agent_id == "kit-session")
        .unwrap();
    assert_eq!(kit.ended_at, None);
    let trace = std::fs::read_to_string(env.home_root.join("mux.log")).unwrap_or_default();
    assert!(!trace.contains("close-pane"), "{trace}");
}

/// A restart beside its checkout's dead language-server broker, whose lease holder lives, starts
/// a broker that takes the row over.
#[cfg(unix)]
#[test]
fn restart_revives_its_checkouts_lost_language_server() {
    let panes =
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#;
    let (env, mut command) = owed_planner_restart(false, panes);
    let (directory, previous) = crate::lsp::lost_row_for_relaunch(&env);
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    crate::lsp::assert_relaunch_revived(&env, &directory, &previous);
}

/// A stop cancels the starting swap's reservation before it ends the old
/// session, so the restart reads the cancellation first and the end after.
#[cfg(unix)]
#[test]
fn restart_whose_agent_a_stop_ends_meanwhile_says_the_stop_ended_it() {
    let panes =
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#;
    let (env, mut command) = owed_planner_restart(false, panes);
    command.env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "20000");
    let restart = std::thread::spawn(move || command.bounded_output().unwrap());
    let deadline = std::time::Instant::now() + crate::common::COMMAND_TIMEOUT;
    let reservation = loop {
        let rows = env.store().audit_rows().unwrap();
        if let Some(row) = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
        {
            break row.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no reservation: {rows:#?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let workspace = env.resolve_workspace(&env.project_root);
    assert!(
        env.store()
            .cancel_unbound_swap(&reservation, &workspace.session_name, &env.project_root)
            .unwrap()
    );
    std::thread::sleep(std::time::Duration::from_millis(400));
    append_planner_lifecycle(&env, "provider-session", LifecycleSignal::Ended, None);

    let output = restart.join().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "restart of @planner failed: the replacement did not start (its reservation failed \
             before binding); a stop ended @planner while its replacement was starting, so no \
             session of it is running"
        ) && !stderr.contains("still running in its old session"),
        "{stderr}"
    );
}

/// Seeds a bound codex agent `@pruner` (launch `launch_holder`) with an
/// open swap reservation `launch_swap`, returning the reservation.
fn seed_open_swap(env: &Env) -> rimz::store::writer::AgentLaunchIdentity {
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let scope = rimz::store::writer::AgentLaunchScope {
        session_name: workspace.session_name.clone(),
        cwd: env.project_root.clone(),
        branch: None,
        description: None,
    };
    let request = |key: &str| rimz::store::writer::AgentLaunchRequest {
        kind: AgentKind::new_unchecked("codex"),
        agent_id: key.into(),
        name: rimz::store::writer::AgentLaunchName::Explicit("pruner".into()),
        login: rimz::store::writer::LaunchLogin::RoomDefault,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };
    let first = store
        .begin_agent_launch_batch(&[request("launch_holder")], scope.clone())
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            &workspace.session_name,
            &env.project_root,
            &rimz::ids::PaneId::parse("tmux:%1").unwrap(),
            None,
        )
        .unwrap();
    let holder = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == "launch_holder")
        .cloned()
        .unwrap();
    store
        .begin_agent_swap(&holder, &request("launch_swap"), scope)
        .unwrap()
        .single_identity()
        .unwrap()
        .clone()
}

#[test]
fn stopping_an_agent_cancels_its_starting_swap() {
    let env = Env::new();
    env.record(&env.project_root);
    seed_open_swap(&env);
    let output = env
        .rimz()
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .args(["--mux", "zellij", "agents", "stop", "@pruner"])
        .bounded_output()
        .unwrap();
    let rows = env.store().audit_rows().unwrap();
    let reservation = rows
        .iter()
        .find(|row| row.agent_id == "launch_swap")
        .unwrap();
    assert!(
        reservation.session_over(),
        "the stop must cancel the reservation; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn a_cancelled_swap_wrapper_never_starts_the_provider() {
    let env = Env::new();
    env.record(&env.project_root);
    write_startup_relaunch_config(&env, "isolation = 'host'\nstartup-relaunches = 0");
    let reservation = seed_open_swap(&env);
    let workspace = env.resolve_workspace(&env.project_root);
    assert_eq!(
        env.store()
            .abort_agent_swap(
                &reservation,
                &rimz::store::writer::AgentLaunchScope {
                    session_name: workspace.session_name,
                    cwd: env.project_root.clone(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap(),
        rimz::store::writer::SwapAbort::Aborted
    );
    let log = env.home_root.join("cancelled-provider.log");
    let shim = write_counting_dead_agent(&env, &log);
    let mut request = fresh_exec("codex", None);
    request.identity.name = Some("pruner".into());
    request.identity.row_key = Some(reservation.agent_id.to_string());
    request.identity.launch_id = Some(reservation.launch_id().to_string());
    request.identity.params = reservation.launch.clone();
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("PATH", path_with_front(&shim))
        .env("TMUX_PANE", "%2")
        .bounded_output()
        .unwrap();
    assert_eq!(
        launch_count(&log),
        0,
        "cancelled wrapper started the provider"
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("was cancelled or failed before its replacement bound"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A swap wrapper whose launch errors settles the agent in the same process
/// once it has bound: the bound replacement was the agent, so its parked
/// message is archived. One that errors before binding leaves the old
/// session the agent and its message queued.
#[cfg(unix)]
#[test]
fn a_swap_wrapper_error_settles_the_agent_only_after_its_bind() {
    for bound in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        write_startup_relaunch_config(&env, "isolation = 'host'\nstartup-relaunches = 0");
        let reservation = seed_open_swap(&env);
        let workspace = env.resolve_workspace(&env.project_root);
        let parked = rimz::store::message::MessageRecord::new_for_card(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            "launch_holder".into(),
            Some("pruner".into()),
            "rebase first".into(),
            rimz::store::message::DeliveryGate::Done,
        )
        .with_launch_id(Some(reservation.launch_id().clone()));
        env.store()
            .queue_message(&parked, &workspace.session_name)
            .unwrap();
        let mut request = fresh_exec("codex", Some("prompt"));
        request.identity.name = Some("pruner".into());
        request.identity.row_key = Some(reservation.agent_id.to_string());
        request.identity.launch_id = Some(reservation.launch_id().to_string());
        request.identity.params = reservation.launch.clone();
        let argv = exec_args(&env, &request);
        if !bound {
            let payload = std::fs::read_to_string(argv.last().unwrap()).unwrap();
            let wire: serde_json::Value = serde_json::from_str(&payload).unwrap();
            std::fs::remove_file(wire["prompt_file"].as_str().unwrap()).unwrap();
        }
        let output = env
            .rimz()
            .args(argv)
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", "/nonexistent")
            .env("TMUX_PANE", "%2")
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        let rows = env.store().audit_rows().unwrap();
        let replacement = rows
            .iter()
            .find(|row| row.agent_id == reservation.agent_id)
            .unwrap();
        assert_eq!(
            (replacement.launch_bound, replacement.session_over()),
            (bound, true),
            "{stderr}\n{replacement:#?}"
        );
        let queued = env
            .store()
            .list_pending_messages()
            .unwrap()
            .iter()
            .any(|message| message.text == "rebase first");
        assert_eq!(queued, !bound, "bound={bound}: {stderr}");
    }
}

/// A resumed restart's wrapper that errors once its bind and attach stand
/// ends the resumed session at the new epoch and settles the agent: it reads
/// ended, its wait retires, and its parked message is archived. One that
/// errors before binding leaves the old session the agent, owed all of it.
#[cfg(unix)]
#[test]
fn a_resumed_swap_wrapper_error_settles_the_agent_only_after_its_bind() {
    for bound in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        write_startup_relaunch_config(&env, "isolation = 'host'\nstartup-relaunches = 0");
        crate::common::trust_claude_project(&env, &env.project_root);
        register_paned_planner(&env, LaunchParams::default(), None);
        arm_owed_to_planner(&env);
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        let source = store
            .audit_rows()
            .unwrap()
            .iter()
            .find(|row| row.agent_id == "provider-session")
            .cloned()
            .unwrap();
        let reservation = store
            .begin_agent_swap(
                &source,
                &rimz::store::writer::AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    agent_id: "launch_swap".into(),
                    name: rimz::store::writer::AgentLaunchName::Explicit("planner".into()),
                    login: rimz::store::writer::LaunchLogin::RoomDefault,
                    launch: LaunchParams::default(),
                    run_id: None,
                    prompt: None,
                },
                rimz::store::writer::AgentLaunchScope {
                    session_name: workspace.session_name.clone(),
                    cwd: env.project_root.clone(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap()
            .single_identity()
            .unwrap()
            .clone();
        let mut request = fresh_exec("claude", None);
        request.action = ExecAction::Resume {
            session_id: "provider-session".into(),
            extra_args: Vec::new(),
        };
        request.identity.name = Some("planner".into());
        request.identity.row_key = Some(reservation.agent_id.to_string());
        request.identity.launch_id = Some("launch-session".into());
        request.identity.params = reservation.launch.clone();
        if !bound {
            request.worktree_path = Some(env.home_root.join("missing-checkout"));
        }
        let output = env
            .rimz()
            .args(exec_args(&env, &request))
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", "/nonexistent")
            .env("TMUX_PANE", "%2")
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        let rows = store.audit_rows().unwrap();
        let resumed = rows
            .iter()
            .find(|row| row.agent_id == "provider-session")
            .unwrap();
        assert_eq!(
            (resumed.epoch, resumed.ended_at.is_some()),
            (u32::from(bound), bound),
            "bound={bound}: {stderr}\n{resumed:#?}"
        );
        assert_eq!(
            rimz::agents::state::agent_end(
                rows.iter(),
                &AgentKind::new_unchecked("claude"),
                &"launch-session".into(),
            ) == rimz::agents::state::AgentEnd::Ended,
            bound,
            "bound={bound}: {stderr}"
        );
        let waits = crate::common::wait::wait_instances(&env);
        assert_eq!(
            waits.0.len(),
            usize::from(!bound),
            "bound={bound}: {waits:?}"
        );
        let queued = store
            .list_pending_messages()
            .unwrap()
            .iter()
            .any(|message| message.text == "rebase first");
        assert_eq!(queued, !bound, "bound={bound}: {stderr}");
    }
}

/// Seeds a bound `rimz subagents` child and returns the launch id its
/// process environment carries.
fn seed_subagent_caller(env: &Env) -> AgentSessionId {
    let workspace = env.resolve_workspace(&env.project_root);
    let launch_id = AgentSessionId::from("launch_subagent");
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("provider-subagent"),
                launch_id: Some(launch_id.clone()),
                agent_name: "subagent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(AgentSessionId::from("root-session")),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("main".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed subagent caller");
    launch_id
}

#[cfg(unix)]
#[test]
fn subagent_caller_refuses_subagent_launch_before_creating_runtime_state() {
    let env = Env::new();
    let launch_id = seed_subagent_caller(&env);

    let output = env
        .rimz()
        .args(["subagents", "claude", "try to delegate again"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "codex")
        .env(rimz::harness::launch::ENV_AGENT_ID, launch_id.as_str())
        .output()
        .expect("run launch from subagent");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "subagent launch unexpectedly succeeded"
    );
    assert!(stderr.contains("subagents cannot launch"), "{stderr}");
    assert!(stderr.contains("do not retry"), "{stderr}");
    assert_eq!(
        env.store().read_events().expect("read events").len(),
        1,
        "refusal must not append a provisional launch"
    );
}

/// `rimz` against the room's shimmed live Zellij session, which a listing
/// over the published snapshot needs.
fn live_rimz(env: &Env) -> std::process::Command {
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut command = env.rimz();
    command
        .args(["--mux", "zellij"])
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.project_root.join("live-rimz.log"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        );
    command
}

#[cfg(unix)]
#[test]
fn user_shell_subagents_list_names_root_children_root_in_text_and_json() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    for (id, name, kind, parent) in [
        ("planner", "planner", "claude", None),
        ("child", "swift-otter", "claude", Some("planner")),
        ("minted", "amber-thread", "codex", Some("planner")),
    ] {
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(id),
                    launch_id: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: id != "minted",
                    launch: LaunchParams {
                        parent_agent_id: parent.map(AgentSessionId::from),
                        parent_agent_kind: parent.map(|_| AgentKind::new_unchecked("claude")),
                        launch_depth: parent.map(|_| 1),
                        lane: Some(rimz::worktree::own_lane(
                            &env.project_root,
                            &env.project_root,
                        )),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    }
    let output = live_rimz(&env)
        .args(["subagents", "list"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    let child = text
        .lines()
        .find(|line| line.contains("@swift-otter"))
        .unwrap();
    assert_eq!(
        child.split_whitespace().take(4).collect::<Vec<_>>(),
        ["@swift-otter", "-", "@planner", "root"],
        "{text}"
    );
    let minted = text
        .lines()
        .find(|line| line.contains("@amber-thread"))
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(
        minted.split_whitespace().take(3).collect::<Vec<_>>(),
        ["@codex", "@amber-thread", "@planner"],
        "{text}"
    );
    let output = live_rimz(&env)
        .args(["subagents", "list", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows[0]["channel"], "root");
    assert!(rows[0].get("lane_label").is_none());
}

#[cfg(unix)]
#[test]
fn user_shell_subagents_list_inspects_the_channel() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let rows = [
        ("claude", "planner", "planner", None, None, "feat-x"),
        (
            "codex",
            "swift-child",
            "swift-otter",
            Some("planner"),
            Some("claude"),
            "feat-x",
        ),
        ("claude", "other", "other", None, None, "other"),
        (
            "codex",
            "calm-child",
            "calm-fox",
            Some("other"),
            Some("claude"),
            "other",
        ),
    ];
    for (kind, id, name, parent_id, parent_kind, channel) in rows {
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(id),
                    launch_id: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        parent_agent_id: parent_id.map(AgentSessionId::from),
                        parent_agent_kind: parent_kind.map(AgentKind::new_unchecked),
                        launch_depth: parent_id.map(|_| 1),
                        lane: Some(crate::common::wait::stamped_lane(
                            &env,
                            &env.project_root,
                            channel,
                        )),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: Some(channel.to_owned()),
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed agent row");
    }

    let instances_path = env.store().paths().root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    let tasks = std::collections::BTreeMap::from([(
        "wait-child",
        rimz::config::TaskEntry {
            root: env.project_root.clone(),
            fire_at: Some("2099-06-15T12:00:00Z".parse().unwrap()),
            wait: Some(rimz::config::TaskTarget {
                kind: AgentKind::new_unchecked("codex"),
                session: AgentSessionId::from("swift-child"),
                handle: "@swift-otter".to_owned(),
            }),
            ..Default::default()
        },
    )]);
    std::fs::write(&instances_path, serde_json::to_vec(&tasks).unwrap()).unwrap();

    let output = live_rimz(&env)
        .args(["subagents", "list", "--json"])
        .env(rimz::workspace::ENV_CHANNEL, "feat-x")
        .output()
        .expect("list current channel subagents");
    assert!(
        output.status.success(),
        "user-shell list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("channel list json");
    let rows = rows.as_array().expect("channel list array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "swift-otter");
    assert_eq!(rows[0]["status"], "sleeping");
    assert_eq!(rows[0]["parent"], "@planner");
    assert_eq!(rows[0]["channel"], "feat-x");

    crate::common::wait::rewrite_loop_instances(&env, |tasks: &mut rimz::config::Tasks| {
        tasks.0.clear();
    });
    let output = live_rimz(&env)
        .args(["subagents", "list", "--json"])
        .output()
        .expect("list all channel subagents");
    assert!(
        output.status.success(),
        "project-root list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("all-channel list json");
    let rows = rows.as_array().expect("all-channel list array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["channel"], "feat-x");
    assert_ne!(rows[0]["status"], "sleeping");
    assert_eq!(rows[1]["channel"], "other");

    for args in [
        &["subagents", "wait"][..],
        &["subagents", "stop", "--all"],
        &["subagents", "codex", "hello"],
    ] {
        let output = env
            .rimz()
            .args(args)
            .output()
            .expect("run agent-only subagents command");
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("only available to an agent RimZ can identify"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn limit_parked_child_lists_paused_and_is_held_without_a_message() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("gatekeeper-session");
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "gate the release".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some(child_id.clone());
    run.agent_name = Some("still-silver".to_owned());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    run.timeout = Some(std::time::Duration::from_secs(1800));
    run.deadline_at = Some(run.started_at + std::time::Duration::from_secs(1800));
    let deadline = run.deadline_at.unwrap();
    rimz::harness::run::create(store.paths(), &run).expect("create open subagent run");
    seed_parent_and_child(
        &env,
        &workspace,
        &store,
        (&parent_kind, &parent_id),
        (&child_kind, &child_id),
        jiff::Timestamp::now(),
        None,
    );
    let reset = jiff::Timestamp::now() + std::time::Duration::from_secs(3600);
    publish_spent_window(&env, &child_kind, reset);
    // A progress hook after the turn start: the heartbeat runs ahead of the lifecycle clock.
    let heartbeat = || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        rimz::agent_activity::touch(
            &env.runtime_paths(),
            child_kind.as_str(),
            child_id.as_str(),
            rimz::agent_activity::ToolRun::Reset,
            true,
            jiff::Timestamp::now(),
        )
        .expect("touch the child's heartbeat");
        rimz::agent_activity::read_for_keys(
            &env.runtime_paths(),
            [(child_kind.as_str(), child_id.as_str())],
        )[0]
        .at
    };
    let child_activity = || {
        store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("read audit projection")
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == child_id)
            .expect("child row")
            .last_activity
    };
    let list = || {
        let output = live_rimz(&env)
            .args(["subagents", "list", "--json"])
            .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
            .env(rimz::harness::launch::ENV_AGENT_ID, parent_id.as_str())
            .output()
            .expect("list as the parent");
        assert!(
            output.status.success(),
            "list failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("list json");
        assert_eq!(rows.as_array().expect("list array").len(), 1, "{rows}");
        rows[0].clone()
    };
    let notify = || {
        let request = rimz::harness::park_notice::ParkNoticeRequest {
            workspace_id: workspace.workspace_id.clone(),
            run_id: run.run_id.clone(),
            horizon_secs: 6 * 3600,
            continuation: rimz::harness::park_notice::Continuation::On,
        };
        env.rimz()
            .args(rimz::child_process::agent_helper_argv(
                "park-notice",
                &request,
            ))
            .assert()
            .success();
    };
    // The agents the producer tick hands the detector: context and heartbeat folded.
    let producer_owes_notice = || {
        let runtime = env.runtime_paths();
        let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
            workspace.workspace_id.clone(),
            store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .expect("read audit projection")
                .agents,
            jiff::Timestamp::now(),
        )
        .with_agent_context(rimz::store::agent_context::read_all(&runtime));
        let activity = rimz::agent_activity::read_for_keys(
            &runtime,
            snapshot
                .agents
                .iter()
                .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
        );
        let agents = snapshot.with_agent_activity(&activity).agents;
        let run = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
        rimz::harness::park_notice::unnoticed_park(&run, &agents, jiff::Timestamp::now()).is_some()
    };
    let seed_marker = |at: jiff::Timestamp| {
        let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), at);
        context.turn_error = Some(rimz::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class: rimz::agents::TurnErrorClass::PausedRateLimit,
            at,
            label: Some("Usage limit reached".to_owned()),
            refill_at: None,
        });
        rimz::store::agent_context::write_record(
            &env.runtime_paths(),
            &rimz::agents::context::record::AgentContextRecord::new(
                child_kind.as_str(),
                child_id.as_str(),
                context,
            ),
        )
        .expect("seed the limit marker");
    };
    let queued = || store.list_messages().expect("list queued messages");

    let row = list();
    assert_eq!(row["status"], "running");
    assert!(row.get("turn_error").is_none(), "{row}");
    notify();
    assert!(queued().is_empty(), "a working child is left alone");

    // Lifecycle D < heartbeat H < marker M.
    let parked_at = heartbeat();
    assert!(
        parked_at > child_activity(),
        "the heartbeat leads the lifecycle"
    );
    seed_marker(parked_at + std::time::Duration::from_secs(1));
    assert!(producer_owes_notice(), "the producer sees the park");

    let row = list();
    assert_eq!(row["name"], "still-silver");
    assert_eq!(row["status"], "paused");
    assert_eq!(row["run_status"], "running");
    assert_eq!(row["turn_error"]["class"], "paused_rate_limit");
    assert_eq!(row["turn_error"]["label"], "Usage limit reached");

    notify();
    notify();
    assert!(queued().is_empty(), "a hold sends nobody a message");
    let held = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
    assert_eq!(
        held.park_noticed_activity,
        Some(parked_at),
        "the stamp names the park by the heartbeat the producer compares"
    );
    let hold = held.limit_hold.expect("the park holds the run");
    assert_eq!(hold.activity, parked_at);
    assert_eq!(hold.until, reset);
    assert_eq!(
        held.deadline_at,
        Some(deadline + hold.until.duration_since(hold.since)),
        "the deadline moved once, by the held time"
    );
    assert!(
        !producer_owes_notice(),
        "the producer stops spawning helpers once the park is claimed"
    );
    assert_eq!(
        list()["run_status"],
        "running",
        "the hold leaves the run open"
    );

    // The child acts and parks again on the same refill, its resume reported by no hook: a new
    // hold, inside the span the first one already added.
    let resumed_at = heartbeat();
    seed_marker(resumed_at + std::time::Duration::from_secs(1));
    assert!(producer_owes_notice(), "a later park is owed again");
    notify();
    notify();
    assert!(queued().is_empty());
    let reheld = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
    assert_eq!(reheld.park_noticed_activity, Some(resumed_at));
    let second = reheld.limit_hold.expect("the second park holds too");
    assert_eq!(second.activity, resumed_at);
    assert_eq!(
        (second.until, reheld.deadline_at),
        (reset, held.deadline_at),
        "a span already added is not added again"
    );
    assert!(!producer_owes_notice());
}

#[test]
fn limit_held_child_lets_its_settled_sibling_report_with_its_held_line() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("gatekeeper-session");
    let sibling_id = AgentSessionId::from("otter-session");
    let open_run = |id: &AgentSessionId, name: &str| {
        let mut run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            child_kind.clone(),
            rimz::agents::PermissionMode::Auto,
            format!("{name} task"),
            env.project_root.clone(),
        );
        run.agent_id = Some(id.clone());
        run.agent_name = Some(name.to_owned());
        run.subagent = true;
        run.status = rimz::store::run::RunStatus::Running;
        run
    };
    let run = open_run(&child_id, "still-silver");
    rimz::harness::run::create(store.paths(), &run).expect("create the held child's run");
    let mut sibling = open_run(&sibling_id, "calm-otter");
    sibling.status = rimz::store::run::RunStatus::Completed;
    sibling.completed_at = Some(jiff::Timestamp::now());
    sibling.last_message = Some("the sibling's answer".to_owned());
    rimz::harness::run::create(store.paths(), &sibling).expect("create the settled sibling's run");
    seed_parent_and_child(
        &env,
        &workspace,
        &store,
        (&parent_kind, &parent_id),
        (&child_kind, &child_id),
        jiff::Timestamp::now(),
        None,
    );
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &child_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: sibling_id.clone(),
                launch_id: None,
                agent_name: "calm-otter".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(parent_kind.clone()),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed the sibling's row");
    publish_spent_window(
        &env,
        &child_kind,
        jiff::Timestamp::now() + std::time::Duration::from_secs(3600),
    );
    let at = jiff::Timestamp::now() + std::time::Duration::from_secs(1);
    let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), at);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at,
        label: Some("Usage limit reached".to_owned()),
        refill_at: None,
    });
    rimz::store::agent_context::write_record(
        &env.runtime_paths(),
        &rimz::agents::context::record::AgentContextRecord::new(
            child_kind.as_str(),
            child_id.as_str(),
            context,
        ),
    )
    .expect("seed the limit marker");

    let request = rimz::harness::park_notice::ParkNoticeRequest {
        workspace_id: workspace.workspace_id.clone(),
        run_id: run.run_id.clone(),
        horizon_secs: 6 * 3600,
        continuation: rimz::harness::park_notice::Continuation::On,
    };
    env.rimz()
        .args(rimz::child_process::agent_helper_argv(
            "park-notice",
            &request,
        ))
        .assert()
        .success();

    let messages = store.list_messages().expect("list queued messages");
    assert_eq!(messages.len(), 1, "one report for the settled sibling");
    let report = &messages[0].text;
    let mut lines = report.lines();
    assert_eq!(lines.next(), Some("1 of 2 subagents settled:"), "{report}");
    assert!(
        lines
            .next()
            .is_some_and(|line| line.starts_with("- @calm-otter: completed in ")),
        "{report}"
    );
    let held_line = lines.next().unwrap_or_default();
    assert!(
        held_line.starts_with(
            "- @still-silver: paused on a provider limit: \"Usage limit reached\"; it refills in "
        ) && held_line.ends_with(" and RimZ continues it then. Its report follows"),
        "{report}"
    );
    assert_eq!(lines.next(), None, "{report}");
    let held = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
    assert!(held.limit_hold.is_some(), "the run is held");
    assert!(
        held.report_message_id.is_none(),
        "the held run is not reported"
    );
    let sibling = rimz::harness::run::load(store.paths(), &sibling.run_id).expect("load run");
    assert_eq!(
        sibling.report_message_id.as_ref(),
        Some(&messages[0].message_id)
    );
}

#[test]
fn raw_failed_limit_parked_child_is_held_failed_beyond_horizon_and_keeps_label_in_digest() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("antigravity");
    let child_id = AgentSessionId::from("agy-child-session");
    let far_child_id = AgentSessionId::from("agy-far-session");
    let sibling_id = AgentSessionId::from("otter-session");

    let open_run = |id: &AgentSessionId, name: &str| {
        let mut run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            child_kind.clone(),
            rimz::agents::PermissionMode::Auto,
            format!("{name} task"),
            env.project_root.clone(),
        );
        run.agent_id = Some(id.clone());
        run.agent_name = Some(name.to_owned());
        run.subagent = true;
        run.status = rimz::store::run::RunStatus::Running;
        run.timeout = Some(std::time::Duration::from_secs(1800));
        run.deadline_at = Some(run.started_at + std::time::Duration::from_secs(1800));
        run
    };

    let run = open_run(&child_id, "still-silver");
    let deadline = run.deadline_at.unwrap();
    rimz::harness::run::create(store.paths(), &run).expect("create held child's run");

    let mut sibling = open_run(&sibling_id, "calm-otter");
    sibling.status = rimz::store::run::RunStatus::Completed;
    sibling.completed_at = Some(jiff::Timestamp::now());
    sibling.last_message = Some("the sibling's answer".to_owned());
    rimz::harness::run::create(store.paths(), &sibling).expect("create sibling's run");

    let started = jiff::Timestamp::now();
    seed_parent_and_child(
        &env,
        &workspace,
        &store,
        (&parent_kind, &parent_id),
        (&child_kind, &child_id),
        started,
        None,
    );
    // End the child's turn errored so its stored status is raw `Failed`.
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: child_kind.clone(),
            event_name: "Stop",
            observation: &rimz::agents::AgentLifecycleObservation::new(
                Some(child_id.clone()),
                rimz::agents::LifecycleSignal::TurnEnded {
                    errored: true,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
            spawned_subagents: &[],
        })
        .expect("record child errored stop");
    // Seed the settled sibling row.
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &child_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: sibling_id.clone(),
                launch_id: None,
                agent_name: "calm-otter".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(parent_kind.clone()),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed sibling row");

    let invoke_helper = |run_id: &rimz::RunId| {
        let request = rimz::harness::park_notice::ParkNoticeRequest {
            workspace_id: workspace.workspace_id.clone(),
            run_id: run_id.clone(),
            horizon_secs: 6 * 3600,
            continuation: rimz::harness::park_notice::Continuation::On,
        };
        env.rimz()
            .args(rimz::child_process::agent_helper_argv(
                "park-notice",
                &request,
            ))
            .assert()
            .success();
    };

    // Missing sidecar leaves the raw-failed child alone (neither held nor failed).
    let reset_near = jiff::Timestamp::now() + std::time::Duration::from_secs(3600);
    publish_spent_window(&env, &child_kind, reset_near);
    invoke_helper(&run.run_id);
    let untouched = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
    assert_eq!(untouched.status, rimz::store::run::RunStatus::Running);
    assert!(untouched.limit_hold.is_none());
    assert!(untouched.limit_failure.is_none());

    // Now write the limit marker: inside the horizon the helper holds the run and
    // triggers the sibling digest carrying the provider's label on the held line.
    let label = "Individual quota reached";
    // Stamped at each call: a marker older than its child's turn start explains no stop.
    let seed_marker = |id: &AgentSessionId| {
        let marker_at = jiff::Timestamp::now() + std::time::Duration::from_secs(1);
        let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), marker_at);
        context.turn_error = Some(rimz::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class: rimz::agents::TurnErrorClass::PausedRateLimit,
            at: marker_at,
            label: Some(label.to_owned()),
            refill_at: None,
        });
        rimz::store::agent_context::write_record(
            &env.runtime_paths(),
            &rimz::agents::context::record::AgentContextRecord::new(
                child_kind.as_str(),
                id.as_str(),
                context,
            ),
        )
        .expect("seed limit marker");
    };
    seed_marker(&child_id);
    invoke_helper(&run.run_id);

    let held = rimz::harness::run::load(store.paths(), &run.run_id).expect("load held run");
    assert_eq!(held.status, rimz::store::run::RunStatus::Running);
    let hold = held.limit_hold.expect("raw-failed child run is held");
    assert_eq!(hold.until, reset_near);
    assert_eq!(
        held.deadline_at,
        Some(deadline + hold.until.duration_since(hold.since))
    );
    let messages = store.list_messages().expect("list messages");
    assert_eq!(messages.len(), 1, "sibling digest queued when child held");
    assert!(
        messages[0].text.contains(&format!(
            "- @still-silver: paused on a provider limit: \"{label}\"; it refills in "
        )),
        "held line carries provider label: {}",
        messages[0].text
    );

    // Beyond the horizon: a raw-failed child's run fails immediately with BeyondHoldLimit.
    let mut far_run = open_run(&far_child_id, "far-silver");
    far_run.keep = true;
    rimz::harness::run::create(store.paths(), &far_run).expect("create far child run");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &child_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: far_child_id.clone(),
                launch_id: None,
                agent_name: "far-silver".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(parent_kind.clone()),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed far child row");
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: child_kind.clone(),
            event_name: "PreInvocation",
            observation: &rimz::agents::AgentLifecycleObservation::new(
                Some(far_child_id.clone()),
                rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
            ),
            spawned_subagents: &[],
        })
        .expect("start far child turn");
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: child_kind.clone(),
            event_name: "Stop",
            observation: &rimz::agents::AgentLifecycleObservation::new(
                Some(far_child_id.clone()),
                rimz::agents::LifecycleSignal::TurnEnded {
                    errored: true,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
            spawned_subagents: &[],
        })
        .expect("end far child turn errored");
    seed_marker(&far_child_id);
    let reset_far = jiff::Timestamp::now() + std::time::Duration::from_secs(30 * 3600);
    publish_spent_window(&env, &child_kind, reset_far);
    invoke_helper(&far_run.run_id);

    let failed = rimz::harness::run::load(store.paths(), &far_run.run_id).expect("load far run");
    assert_eq!(failed.status, rimz::store::run::RunStatus::Failed);
    assert_eq!(
        failed.limit_failure,
        Some(rimz::store::run::LimitFailure {
            cause: rimz::store::run::LimitFailureCause::BeyondHoldLimit,
            refill_at: Some(reset_far),
            label: Some(label.to_owned()),
            refill_stated: false,
        })
    );
}

/// Seed a planner parent and its launched still-silver child, the child's turn started, every
/// event stamped `at`. A `child_host` puts the child in that pane with that owner process.
fn seed_parent_and_child(
    env: &Env,
    workspace: &rimz::ResolvedWorkspace,
    store: &rimz::Store,
    (parent_kind, parent_id): (&AgentKind, &AgentSessionId),
    (child_kind, child_id): (&AgentKind, &AgentSessionId),
    at: jiff::Timestamp,
    child_host: Option<(rimz::ids::PaneId, rimz::pane::RuntimeOwner)>,
) {
    let (child_pane, child_owner) = child_host.unzip();
    for (kind, id, name, launch, pane_id, runtime_owner) in [
        (
            parent_kind,
            parent_id,
            "planner",
            LaunchParams::default(),
            None,
            None,
        ),
        (
            child_kind,
            child_id,
            "still-silver",
            LaunchParams {
                parent_agent_id: Some(parent_id.clone()),
                parent_agent_kind: Some(parent_kind.clone()),
                launch_depth: Some(1),
                ..Default::default()
            },
            child_pane,
            child_owner,
        ),
    ] {
        let mut launched = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: id.clone(),
                launch_id: None,
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch,
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id,
                runtime_owner,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        );
        launched.timestamp = at;
        store.append_event(&launched).expect("seed agent row");
    }
    let mut started = EventEnvelope::agent_lifecycle(
        workspace.workspace_id.clone(),
        &workspace.session_name,
        child_kind.as_str(),
        "UserPromptSubmit",
        &AgentLifecycleObservation::new(
            Some(child_id.clone()),
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    started.timestamp = at;
    store
        .append_event(&started)
        .expect("start the child's turn");
}

/// The child as production hosts it: in the listed trace pane, with an owner process of its own
/// that the park helper's reclaim ends.
struct HostedChild {
    pid: u32,
}

impl HostedChild {
    fn spawn() -> Self {
        let mut command = std::process::Command::new("sleep");
        for key in [
            rimz::harness::launch::ENV_AGENT_NAME,
            rimz::harness::launch::ENV_AGENT_PROFILE,
            rimz::harness::launch::ENV_AGENT_ROLE,
            rimz::harness::launch::ENV_TEAM,
            rimz::harness::launch::ENV_LAUNCH_GROUP,
            rimz::harness::launch::ENV_LAUNCH_ORDINAL,
            rimz::workspace::ENV_CHANNEL,
            rimz::harness::launch::ENV_AGENT_MODEL,
            rimz::harness::launch::ENV_AGENT_EFFORT,
        ] {
            command.env(key, "");
        }
        let mut child = command.arg("30").spawn().expect("spawn the child's owner");
        let pid = child.id();
        std::thread::spawn(move || child.wait());
        Self { pid }
    }

    fn host(&self) -> (rimz::ids::PaneId, rimz::pane::RuntimeOwner) {
        (
            rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, crate::common::TRACE_PANE),
            rimz::store::runtime::process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "gatekeeper-session",
                self.pid,
            ),
        )
    }

    /// Point `command` at the traced multiplexer, where the room lists the child's pane.
    fn trace<'a>(
        &self,
        env: &Env,
        workspace: &rimz::ResolvedWorkspace,
        command: &'a mut std::process::Command,
    ) -> &'a mut std::process::Command {
        let panes = env.project_root.join("child-panes.json");
        std::fs::write(
            &panes,
            r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh"}]"#,
        )
        .expect("write the child's pane listing");
        // Its foreground names codex: a lazily registering kind binds its stamped pane only
        // with that evidence.
        let (pane_id, _) = self.host();
        let frame = rimz::pane::PaneRef {
            pane_id,
            session_name: workspace.session_name.clone(),
            view_id: Some("1".to_owned()),
            view_kind: Some(rimz::ids::ViewKind::Tab),
            view_name: Some("room".to_owned()),
            title: None,
            is_floating: false,
            command: Some("codex".to_owned()),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: Some(env.project_root.display().to_string()),
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        };
        let frames = env.project_root.join("child-frames.json");
        std::fs::write(&frames, serde_json::to_vec(&[frame]).unwrap())
            .expect("write the child's pane frame");
        command
            .env("RIMZ_TEST_PANE_LIST", frames)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env(
                "RIMZ_TEST_ZELLIJ_LOG",
                env.project_root.join("reclaim-trace.log"),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", panes)
    }

    /// The reclaim closed the child's pane and ended its process.
    fn assert_reclaimed(&self, env: &Env) {
        let trace =
            std::fs::read_to_string(env.project_root.join("reclaim-trace.log")).unwrap_or_default();
        assert!(
            trace.lines().any(|line| line.contains("\tclose-pane\t")
                && line.contains(&format!("\t{}", crate::common::TRACE_PANE))),
            "{trace}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while rimz::proc::process_liveness(self.pid, None) == rimz::proc::ProcessLiveness::Live {
            assert!(
                std::time::Instant::now() < deadline,
                "the child's process outlived the reclaim"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Publish the kind's default account as spent until `reset`.
fn publish_spent_window(env: &Env, kind: &AgentKind, reset: jiff::Timestamp) {
    env.runtime_paths().ensure_dirs().unwrap();
    env.publish_rate_limits(&rimz::agents::account::RateLimitsCache {
        entries: [(
            rimz::ids::LoginKey::default_for(kind.clone()).into(),
            rimz::agents::account::RateLimitCacheEntry {
                limits: rimz::agents::AgentRateLimits {
                    windows: vec![rimz::agents::RateLimitWindow {
                        used_percentage: Some(100),
                        duration_mins: Some(300),
                        resets_at: Some(reset),
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    });
}

/// A launched child bound to a live pane, with a resumable conversation and an open run, beside
/// its planner parent. `working` starts the child's turn, so a restart reads it interrupted.
#[cfg(unix)]
struct RestartChild {
    env: Env,
    workspace: rimz::ResolvedWorkspace,
    store: rimz::Store,
    run: rimz::store::run::RunRecord,
    parent_id: AgentSessionId,
    shim: std::path::PathBuf,
    shell: std::path::PathBuf,
}

#[cfg(unix)]
impl RestartChild {
    fn new(working: bool) -> Option<Self> {
        if crate::common::git::git_missing() {
            return None;
        }
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let shim = write_env_dump_shim(&env, "claude");
        let shell = write_fake_login_shell(&env, "restart-shell", &[]);
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store.record_workspace(&workspace).unwrap();
        let kind = AgentKind::new_unchecked("claude");
        let parent_id = AgentSessionId::from("planner-session");
        let child_id = AgentSessionId::from("child-session");
        let transcript = env.home_root.join("child.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        for (id, name, pane, launch) in [
            (&parent_id, "planner", "terminal_2", LaunchParams::default()),
            (
                &child_id,
                "still-silver",
                "terminal_3",
                LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(kind.clone()),
                    launch_depth: Some(1),
                    model: Some("claude-fable-5-2".to_owned()),
                    ..Default::default()
                },
            ),
        ] {
            let mut observation =
                AgentLifecycleObservation::new(Some(id.clone()), LifecycleSignal::Registered);
            observation.agent_name = Some(name.to_owned());
            observation.pane_id = Some(rimz::ids::PaneId::from_parts(
                rimz::ids::MuxName::Zellij,
                pane,
            ));
            observation.runtime_owner = Some(rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                id.as_str(),
            ));
            observation.worktree_path = Some(env.project_root.display().to_string());
            observation.transcript_path = Some(transcript.display().to_string());
            observation.launch = launch;
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    kind.as_str(),
                    "SessionStart",
                    &observation,
                ))
                .unwrap();
        }
        if working {
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    kind.as_str(),
                    "UserPromptSubmit",
                    &AgentLifecycleObservation::new(
                        Some(child_id.clone()),
                        LifecycleSignal::TurnStarted { turn_id: None },
                    ),
                ))
                .unwrap();
        }
        let mut run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            kind,
            rimz::agents::PermissionMode::Auto,
            "review the change".to_owned(),
            env.project_root.clone(),
        );
        run.agent_id = Some(child_id);
        run.agent_name = Some("still-silver".to_owned());
        run.subagent = true;
        // As `rimz subagents` writes it.
        run.self_cleanup = true;
        run.status = rimz::store::run::RunStatus::Running;
        rimz::harness::run::create(store.paths(), &run).unwrap();
        Some(Self {
            env,
            workspace,
            store,
            run,
            parent_id,
            shim,
            shell,
        })
    }

    fn mux_log(&self) -> std::path::PathBuf {
        self.env.home_root.join("restart-mux.log")
    }

    /// Run `rimz agents restart @still-silver <flags>`, as `caller` when given.
    fn restart(&self, flags: &[&str], caller: Option<&str>) -> std::process::Output {
        self.restart_with_env(flags, caller, &[])
    }

    /// [`Self::restart`] with `env` set on the command.
    fn restart_with_env(
        &self,
        flags: &[&str],
        caller: Option<&str>,
        env: &[(&str, &str)],
    ) -> std::process::Output {
        let panes = serde_json::json!([
            {"id": 2, "is_plugin": false, "tab_id": 1, "title": "claude", "pane_command": "claude"},
            {"id": 3, "is_plugin": false, "tab_id": 1, "title": "claude", "pane_command": "claude"}
        ]);
        crate::common::room::seed_live_zellij_room(
            &self.env.runtime_paths(),
            &self.workspace.session_name,
            serde_json::from_value(panes.clone()).unwrap(),
        );
        let mut command = self.env.rimz();
        command
            .args(["--mux", "zellij", "agents", "restart", "@still-silver"])
            .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
            .args(flags)
            .env("SHELL", &self.shell)
            .env("PATH", path_with_front(&self.shim))
            .env("ZELLIJ_SESSION_NAME", &self.workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", self.mux_log())
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes.to_string())
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", self.workspace.session_name),
            )
            .envs(env.iter().copied());
        if let Some(caller) = caller {
            command
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(rimz::harness::launch::ENV_AGENT_ID, caller);
        }
        command.bounded_output().unwrap()
    }

    fn run_now(&self) -> rimz::store::run::RunRecord {
        rimz::harness::run::load(self.store.paths(), &self.run.run_id).unwrap()
    }

    fn restart_notices(&self) -> Vec<rimz::store::message::MessageRecord> {
        self.store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                message.sender
                    == rimz::store::message::MessageSender::Harness {
                        notice: rimz::store::message::HarnessNotice::SubagentRestarted,
                    }
            })
            .collect()
    }

    /// The exec request the replacement pane was opened with.
    fn replacement_request(&self) -> ExecRequest {
        let trace = std::fs::read_to_string(self.mux_log()).unwrap();
        let line = trace
            .lines()
            .find(|line| line.contains("--request-file"))
            .unwrap_or_else(|| panic!("no replacement pane: {trace}"));
        let argv = line.split('\t').collect::<Vec<_>>();
        let after = |flag: &str| {
            argv.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1])
        };
        let payload = std::fs::read_to_string(after("--request-file").unwrap()).unwrap();
        rimz::harness::launch::decode_exec_request(
            "claude",
            after("--worktree-path").map(std::path::Path::new),
            &payload,
        )
        .unwrap()
    }

    fn pane_actions(&self) -> Vec<String> {
        std::fs::read_to_string(self.mux_log())
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("new-pane") || line.contains("close-pane"))
            .map(ToOwned::to_owned)
            .collect()
    }
}

#[cfg(unix)]
#[test]
fn restart_hands_a_working_childs_open_run_to_its_replacement_and_tells_the_parent_once() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    let output = fixture.restart(&[], None);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.contains("(resumed session child-session)")
            && receipt.contains("; continue queued"),
        "{receipt}"
    );
    assert!(!receipt.contains("on account"), "{receipt}");

    let run = fixture.run_now();
    assert_eq!(run.status, rimz::store::run::RunStatus::Running, "{run:?}");
    assert_eq!(
        run.handed_over_from,
        Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            "terminal_3"
        ))
    );
    let request = fixture.replacement_request();
    assert_eq!(request.run_id, Some(fixture.run.run_id.clone()));
    assert!(request.continue_session);
    assert_eq!(
        (request.close_pane_on_exit, request.exit_on_run_completion),
        rimz::harness::plan::run_exit_policy(true)
    );

    let notices = fixture.restart_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].agent_id, fixture.parent_id);
    assert_eq!(notices[0].about_run, Some(fixture.run.run_id.clone()));
    assert_eq!(
        notices[0].text,
        "@still-silver was restarted in a new pane and now runs on claude account `default`. \
         Its run is still open and carries on; nothing is needed from you."
    );
}

#[cfg(unix)]
#[test]
fn restart_by_the_parent_sends_it_no_notice_and_a_child_at_rest_gets_no_continue() {
    let Some(fixture) = RestartChild::new(false) else {
        return;
    };
    let output = fixture.restart(&[], Some("planner-session"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(!receipt.contains("continue queued"), "{receipt}");
    let request = fixture.replacement_request();
    assert_eq!(
        (request.continue_session, request.no_continue),
        (false, false)
    );
    assert_eq!(
        fixture.run_now().status,
        rimz::store::run::RunStatus::Running
    );
    assert!(
        fixture.restart_notices().is_empty(),
        "{:?}",
        fixture.restart_notices()
    );
}

#[cfg(unix)]
#[test]
fn restart_refuses_a_continue_on_a_spent_account_before_touching_any_pane() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    let reset = jiff::Timestamp::now() + std::time::Duration::from_secs(2 * 3600);
    publish_spent_window(&fixture.env, &AgentKind::new_unchecked("claude"), reset);
    let output = fixture.restart(&[], None);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "restart refused: claude account `default` is spent until {}, so the continue for \
             @still-silver's interrupted turn would stop again; pass `--no-continue` to reopen it \
             at rest",
            rimz::utils::time::format_local_timestamp(reset)
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("--account"), "{stderr}");
    // With a second shared account declared, the same refusal offers `--account <other>`.
    let work_home = fixture.env.home_root.join("claude-work");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::write(
        fixture.env.rimz_home().join("config.toml"),
        format!("[accounts.claude.work]\nhome = '{}'\n", work_home.display()),
    )
    .unwrap();
    let with_other = fixture.restart(&[], None);
    assert!(!with_other.status.success());
    let with_other_stderr = String::from_utf8_lossy(&with_other.stderr);
    assert!(
        with_other_stderr.contains(&format!(
            "restart refused: claude account `default` is spent until {}, so the continue for \
             @still-silver's interrupted turn would stop again; pass `--account <other>` to run \
             it on another account, or `--no-continue` to reopen it at rest",
            rimz::utils::time::format_local_timestamp(reset)
        )),
        "{with_other_stderr}"
    );
    assert!(
        fixture.pane_actions().is_empty(),
        "{:?}",
        fixture.pane_actions()
    );
    let run = fixture.run_now();
    assert_eq!(run.status, rimz::store::run::RunStatus::Running);
    assert_eq!(run.handed_over_from, None);
}

#[cfg(unix)]
#[test]
fn restart_refuses_a_continue_on_a_model_the_account_refuses() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    let reset = jiff::Timestamp::now() + std::time::Duration::from_secs(2 * 3600);
    let mut cache = rimz::agents::account::RateLimitsCache::default();
    cache.entries.insert(
        rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
        rimz::agents::account::RateLimitCacheEntry {
            limits: rimz::agents::AgentRateLimits {
                windows: vec![rimz::agents::RateLimitWindow {
                    used_percentage: Some(20),
                    duration_mins: Some(300),
                    resets_at: Some(reset),
                    ..Default::default()
                }],
            },
            ..Default::default()
        },
    );
    fixture.env.runtime_paths().ensure_dirs().unwrap();
    fixture.env.publish_rate_limits(&cache);
    std::fs::write(
        fixture
            .env
            .rimz_home()
            .join("cache/providers/model_refusals.v1.json"),
        r#"{"logins":{"claude@default":{"fable 5.2":{"refused_at":"2026-11-17T09:00:00Z"}}}}"#,
    )
    .unwrap();
    let output = fixture.restart(&[], None);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "restart refused: the provider refuses Fable 5.2 on claude account `default`, so the \
             continue for @still-silver's interrupted turn would stop again; pass `--no-continue` \
             to reopen it at rest"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("--account"), "{stderr}");
    assert!(!stderr.contains("is spent"), "{stderr}");
    assert!(
        fixture.pane_actions().is_empty(),
        "{:?}",
        fixture.pane_actions()
    );
}

#[cfg(unix)]
#[test]
fn restart_continues_on_a_spent_window_when_paid_credit_is_usable() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    publish_spent_window(
        &fixture.env,
        &AgentKind::new_unchecked("claude"),
        jiff::Timestamp::now() + std::time::Duration::from_secs(3600),
    );
    std::fs::write(
        fixture.env.runtime_paths().shared_credits_path(),
        serde_json::json!({"refreshed_at_ms": 1, "logins": {"claude@default": {
            "observed_at_ms": jiff::Timestamp::now().as_millisecond(),
            "ok": true,
            "extra_credits": {"known": {"used_usd": 7.0, "remaining_usd": 43.0, "limit_usd": 50.0}}
        }}})
        .to_string(),
    )
    .unwrap();
    let output = fixture.restart(&[], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(receipt.contains("; continue queued"), "{receipt}");
    assert!(fixture.replacement_request().continue_session);
}

#[cfg(unix)]
#[test]
fn restart_no_continue_on_an_interrupted_child_fails_its_run_before_the_pane_closes() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    // A spent account allows a restart that sends no continue.
    publish_spent_window(
        &fixture.env,
        &AgentKind::new_unchecked("claude"),
        jiff::Timestamp::now() + std::time::Duration::from_secs(3600),
    );
    let output = fixture.restart(&["--no-continue"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = fixture.run_now();
    assert_eq!(run.status, rimz::store::run::RunStatus::Failed, "{run:?}");
    assert_eq!(
        run.failure_tail.as_deref(),
        Some("restarted with --no-continue; its interrupted turn was abandoned")
    );
    assert_eq!(run.handed_over_from, None);
    let request = fixture.replacement_request();
    assert_eq!(
        (
            request.run_id,
            request.continue_session,
            request.no_continue
        ),
        (None, false, true),
        "the wrapper is told to send no continue of any kind"
    );
    assert!(fixture.restart_notices().is_empty());
}

#[cfg(unix)]
#[test]
fn restart_whose_split_fails_gives_the_run_back_to_the_old_pane() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    let output = fixture.restart_with_env(&[], None, &[("RIMZ_TEST_ZELLIJ_FAIL_NEW_PANE", "1")]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("opening the replacement agent pane"),
        "{stderr}"
    );
    let run = fixture.run_now();
    assert_eq!(run.status, rimz::store::run::RunStatus::Running, "{run:?}");
    assert_eq!(run.handed_over_from, None);
    assert!(
        fixture
            .pane_actions()
            .iter()
            .all(|line| !line.contains("close-pane")),
        "{:?}",
        fixture.pane_actions()
    );
    assert!(fixture.restart_notices().is_empty());
}

#[cfg(unix)]
#[test]
fn restart_with_a_blank_continue_text_queues_nothing_and_reads_as_no_continue() {
    for spent in [true, false] {
        let Some(fixture) = RestartChild::new(true) else {
            return;
        };
        let config = fixture.env.rimz_home().join("config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[resume]\nauto_continue_text = '  '\n");
        std::fs::write(&config, text).unwrap();
        if spent {
            publish_spent_window(
                &fixture.env,
                &AgentKind::new_unchecked("claude"),
                jiff::Timestamp::now() + std::time::Duration::from_secs(3600),
            );
        }
        let output = fixture.restart(&[], None);
        assert!(
            output.status.success(),
            "spent={spent}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(!receipt.contains("continue queued"), "{receipt}");
        let request = fixture.replacement_request();
        assert_eq!((request.run_id, request.continue_session), (None, false));
        let run = fixture.run_now();
        assert_eq!(run.status, rimz::store::run::RunStatus::Failed, "{run:?}");
        assert_eq!(
            run.failure_tail.as_deref(),
            Some(
                "restarted with a blank `resume.auto_continue_text`; its interrupted turn was \
                 abandoned"
            )
        );
        assert_eq!(run.handed_over_from, None);
    }
}

#[cfg(unix)]
#[test]
fn restart_account_runs_one_agent_on_the_named_account_without_moving_the_room() {
    let Some(fixture) = RestartChild::new(false) else {
        return;
    };
    let env = &fixture.env;
    for (name, history) in [("second", "shared"), ("apart", "standalone")] {
        let home = env.home_root.join(format!("claude-{name}"));
        env.rimz()
            .args([
                "accounts",
                "add",
                "claude",
                name,
                "--history",
                history,
                "--home",
            ])
            .arg(&home)
            .env("PATH", path_with_front(&fixture.shim))
            .assert_success_within_timeout("add a claude account");
    }
    let selection = || {
        rimz::workspace::record::read(&fixture.store.paths().workspace_record)
            .unwrap()
            .pins
    };
    let before = selection();

    let refused = fixture.restart(&["--account", "apart"], None);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(
            "restart refused: @still-silver's session belongs to claude account `default`, and \
             `apart` keeps its history apart, so the session cannot resume there; pass an \
             account that shares `default`'s history, or `default` itself"
        ) && !stderr.contains("accounts use"),
        "{stderr}"
    );
    assert!(
        fixture.pane_actions().is_empty(),
        "{:?}",
        fixture.pane_actions()
    );

    let output = fixture.restart(&["--account", "second"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(receipt.contains("; on account `second`"), "{receipt}");
    assert_eq!(
        fixture
            .replacement_request()
            .identity
            .params
            .login
            .map(|login| login.to_string()),
        Some("second".to_owned())
    );
    assert_eq!(selection(), before, "the room's selection is unchanged");
}

#[cfg(unix)]
#[test]
fn restart_account_falls_back_to_a_fresh_launch_on_the_named_account() {
    let Some(fixture) = RestartChild::new(true) else {
        return;
    };
    let env = &fixture.env;
    env.rimz()
        .args(["accounts", "add", "claude", "second", "--home"])
        .arg(env.home_root.join("claude-second"))
        .env("PATH", path_with_front(&fixture.shim))
        .assert_success_within_timeout("add a claude account");
    std::fs::remove_file(env.home_root.join("child.jsonl")).unwrap();

    let output = fixture.restart(&["--account", "second"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.starts_with("restarted @still-silver fresh — ")
            && receipt.contains("; on account `second`")
            && !receipt.contains("continue queued"),
        "{receipt}"
    );
    let request = fixture.replacement_request();
    assert_eq!(
        request.identity.params.login.map(|login| login.to_string()),
        Some("second".to_owned())
    );
    assert_eq!((request.run_id, request.continue_session), (None, false));
    assert!(
        matches!(
            &request.action,
            rimz::harness::launch::ExecAction::Launch { prompt: None, .. }
        ),
        "with nothing outstanding a fresh restart stays promptless: {:?}",
        request.action
    );
    let run = fixture.run_now();
    assert_eq!(run.status, rimz::store::run::RunStatus::Failed, "{run:?}");
    assert!(
        run.failure_tail
            .as_deref()
            .is_some_and(|tail| tail.starts_with("restarted fresh (")
                && tail.ends_with("); its session did not resume")),
        "{run:?}"
    );
}

#[cfg(unix)]
#[test]
fn restart_without_account_keeps_recorded_account_on_resume_and_fresh_fallback_after_room_switch() {
    // Part 1: resuming restart + explain @handle keep the session's recorded `default` account
    // even after the room switches to a standalone account (and even when that room account is
    // broken/unhooked).
    let Some(fixture) = RestartChild::new(false) else {
        return;
    };
    let env = &fixture.env;
    let apart_home = env.home_root.join("claude-apart");
    env.rimz()
        .args([
            "accounts",
            "add",
            "claude",
            "apart",
            "--history",
            "standalone",
            "--home",
        ])
        .arg(&apart_home)
        .env("PATH", path_with_front(&fixture.shim))
        .assert_success_within_timeout("add standalone claude account");
    let workspace = env.resolve_workspace(&env.project_root);
    let mut record =
        rimz::workspace::record::read(&fixture.store.paths().workspace_record).unwrap();
    record
        .pins
        .insert(AgentKind::new_unchecked("claude"), "apart".parse().unwrap());
    rimz::workspace::record::write(fixture.store.paths(), &record).unwrap();
    // Break the room's selected account home so any read of the room's selection would fail.
    std::fs::remove_dir_all(&apart_home).unwrap();

    let explained = env
        .rimz()
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .args(["agents", "explain", "@still-silver", "--json"])
        .env("PATH", path_with_front(&fixture.shim))
        .bounded_output_within(std::time::Duration::from_secs(30))
        .unwrap();
    assert!(
        explained.status.success(),
        "explain @handle must not read broken room selection: {}",
        String::from_utf8_lossy(&explained.stderr)
    );
    let explain_json: serde_json::Value = serde_json::from_slice(&explained.stdout).unwrap();
    assert_eq!(
        explain_json["account"], "claude@default",
        "explain @handle reports the session's own account: {explain_json}"
    );

    let resumed = fixture.restart(&[], None);
    assert!(
        resumed.status.success(),
        "resuming restart must keep recorded `default` account: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(
        fixture.replacement_request().identity.params.login,
        None,
        "restarted session stays on `default`, not the room's `apart`"
    );

    // Part 2: fresh-fallback restart (no conversation on disk) without `--account` also keeps
    // the session's recorded `default` account and pins it at allocation.
    let Some(fresh_fixture) = RestartChild::new(true) else {
        return;
    };
    let fresh_env = &fresh_fixture.env;
    let fresh_apart = fresh_env.home_root.join("claude-apart");
    fresh_env
        .rimz()
        .args([
            "accounts",
            "add",
            "claude",
            "apart",
            "--history",
            "standalone",
            "--home",
        ])
        .arg(&fresh_apart)
        .env("PATH", path_with_front(&fresh_fixture.shim))
        .assert_success_within_timeout("add standalone claude account");
    let mut record =
        rimz::workspace::record::read(&fresh_fixture.store.paths().workspace_record).unwrap();
    record
        .pins
        .insert(AgentKind::new_unchecked("claude"), "apart".parse().unwrap());
    rimz::workspace::record::write(fresh_fixture.store.paths(), &record).unwrap();
    std::fs::remove_file(fresh_env.home_root.join("child.jsonl")).unwrap();

    let fresh = fresh_fixture.restart(&[], None);
    assert!(
        fresh.status.success(),
        "fresh-fallback restart must keep recorded `default` account: {}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    assert_eq!(
        fresh_fixture.replacement_request().identity.params.login,
        None,
        "fresh-fallback restart pins `default`, not the room's `apart`"
    );

    // Part 3: an undeclared recorded account refuses naming the account and writes no pane action.
    let Some(gone_fixture) = RestartChild::new(false) else {
        return;
    };
    let mut stamp = rimz::agents::AgentLifecycleObservation::new(
        Some("child-session".into()),
        rimz::agents::lifecycle::LifecycleSignal::Registered,
    );
    stamp.launch.login = Some("removed".parse().unwrap());
    gone_fixture
        .store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            gone_fixture.store.paths().workspace_id.clone(),
            &gone_fixture
                .env
                .resolve_workspace(&gone_fixture.env.project_root)
                .session_name,
            "claude",
            "SessionStart",
            &stamp,
        ))
        .unwrap();
    let refused = gone_fixture.restart(&[], None);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("removed")
            && stderr.contains("rimz accounts add claude removed")
            && !stderr.contains("--account")
            && !stderr.contains("accounts use"),
        "{stderr}"
    );
    assert!(
        gone_fixture.pane_actions().is_empty(),
        "refused restart writes no pane action: {:?}",
        gone_fixture.pane_actions()
    );
}

#[cfg(unix)]
#[test]
fn limit_parked_child_past_the_hold_limit_fails_at_once_with_its_typed_cause() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("gatekeeper-session");
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "gate the release".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some(child_id.clone());
    run.agent_name = Some("still-silver".to_owned());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).expect("create open subagent run");
    let child = HostedChild::spawn();
    seed_parent_and_child(
        &env,
        &workspace,
        &store,
        (&parent_kind, &parent_id),
        (&child_kind, &child_id),
        jiff::Timestamp::now(),
        Some(child.host()),
    );
    let reset = jiff::Timestamp::now() + std::time::Duration::from_secs(9 * 3600);
    publish_spent_window(&env, &child_kind, reset);
    let at = jiff::Timestamp::now();
    let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), at);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedRateLimit,
        at,
        label: Some("Usage limit reached".to_owned()),
        refill_at: None,
    });
    rimz::store::agent_context::write_record(
        &env.runtime_paths(),
        &rimz::agents::context::record::AgentContextRecord::new(
            child_kind.as_str(),
            child_id.as_str(),
            context,
        ),
    )
    .expect("seed the limit marker");

    let request = rimz::harness::park_notice::ParkNoticeRequest {
        workspace_id: workspace.workspace_id.clone(),
        run_id: run.run_id.clone(),
        horizon_secs: 6 * 3600,
        continuation: rimz::harness::park_notice::Continuation::On,
    };
    let output = child
        .trace(&env, &workspace, &mut env.rimz())
        .args(rimz::child_process::agent_helper_argv(
            "park-notice",
            &request,
        ))
        .output()
        .expect("run the park helper");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let failed = rimz::harness::run::load(store.paths(), &run.run_id).expect("load run");
    assert_eq!(failed.status, rimz::store::run::RunStatus::Failed);
    child.assert_reclaimed(&env);
    assert_eq!(failed.limit_hold, None);
    let failure = failed.limit_failure.as_ref().expect("the typed cause");
    assert_eq!(
        failure.cause,
        rimz::store::run::LimitFailureCause::BeyondHoldLimit
    );
    assert_eq!(failure.label.as_deref(), Some("Usage limit reached"));
    let refill_at = failure.refill_at.expect("the refill instant");
    assert!(
        refill_at.duration_since(reset).abs() < jiff::SignedDuration::from_secs(1),
        "{refill_at} vs {reset}"
    );
    let reason = format!(
        "stopped on a provider limit: \"Usage limit reached\"; it refills at {}",
        rimz::utils::time::format_local_timestamp(refill_at)
    );
    assert_eq!(failed.failure_tail.as_deref(), Some(reason.as_str()));
    assert!(
        store
            .list_messages()
            .expect("list queued messages")
            .is_empty(),
        "a failure sends nothing before the report"
    );

    let digest = serde_json::json!({
        "workspace_id": workspace.workspace_id,
        "parent_agent_id": parent_id,
    });
    env.rimz()
        .args([
            "agents",
            "subagent-digest",
            "--request",
            &digest.to_string(),
        ])
        .assert()
        .success();
    let report = store
        .list_messages()
        .expect("list queued messages")
        .into_iter()
        .find(|message| message.agent_id == parent_id)
        .expect("the parent's digest");
    let row = report
        .text
        .lines()
        .find(|line| line.starts_with("- @still-silver: failed in "))
        .unwrap_or_default();
    assert!(
        row.contains("; stopped on a provider limit: \"Usage limit reached\"; it refills in ")
            && row.contains(
                "). Do the task yourself; a message after the refill continues it, task: "
            ),
        "the report row renders the typed cause: {}",
        report.text
    );
    assert!(!row.contains("refills at"), "{}", report.text);
    assert!(
        !report.text.contains("cache_keepalive_max"),
        "{}",
        report.text
    );
}

/// With auto-continue off, a refill inside the hold limit holds nothing: the park waits out the
/// fail window untouched, then fails with the refill it knows.
#[cfg(unix)]
#[test]
fn limit_parked_child_with_auto_continue_off_fails_after_the_window_with_its_refill() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("gatekeeper-session");
    let started = jiff::Timestamp::now() - std::time::Duration::from_secs(20 * 60);
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "gate the release".to_owned(),
        env.project_root.clone(),
    );
    run.started_at = started;
    run.agent_id = Some(child_id.clone());
    run.agent_name = Some("still-silver".to_owned());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).expect("create open subagent run");
    let child = HostedChild::spawn();
    seed_parent_and_child(
        &env,
        &workspace,
        &store,
        (&parent_kind, &parent_id),
        (&child_kind, &child_id),
        started,
        Some(child.host()),
    );
    let reset = jiff::Timestamp::now() + std::time::Duration::from_secs(2 * 3600);
    publish_spent_window(&env, &child_kind, reset);
    let seed_marker = |at: jiff::Timestamp| {
        let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), at);
        context.turn_error = Some(rimz::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class: rimz::agents::TurnErrorClass::PausedRateLimit,
            at,
            label: Some("Usage limit reached".to_owned()),
            refill_at: None,
        });
        rimz::store::agent_context::write_record(
            &env.runtime_paths(),
            &rimz::agents::context::record::AgentContextRecord::new(
                child_kind.as_str(),
                child_id.as_str(),
                context,
            ),
        )
        .expect("seed the limit marker");
    };
    let help = || {
        let request = rimz::harness::park_notice::ParkNoticeRequest {
            workspace_id: workspace.workspace_id.clone(),
            run_id: run.run_id.clone(),
            horizon_secs: 6 * 3600,
            continuation: rimz::harness::park_notice::Continuation::Off,
        };
        child
            .trace(&env, &workspace, &mut env.rimz())
            .args(rimz::child_process::agent_helper_argv(
                "park-notice",
                &request,
            ))
            .assert()
            .success();
        rimz::harness::run::load(store.paths(), &run.run_id).expect("load run")
    };

    seed_marker(jiff::Timestamp::now() - std::time::Duration::from_secs(60));
    let waiting = help();
    assert_eq!(waiting.status, rimz::store::run::RunStatus::Running);
    assert_eq!(waiting.limit_hold, None, "auto-continue off holds nothing");
    assert_eq!(waiting.park_noticed_activity, None);
    assert_eq!(waiting.limit_failure, None);

    seed_marker(jiff::Timestamp::now() - std::time::Duration::from_secs(11 * 60));
    let failed = help();
    assert_eq!(failed.status, rimz::store::run::RunStatus::Failed);
    child.assert_reclaimed(&env);
    let failure = failed.limit_failure.as_ref().expect("the typed cause");
    assert_eq!(
        failure.cause,
        rimz::store::run::LimitFailureCause::RefillKnown
    );
    let refill_at = failure.refill_at.expect("the refill instant");
    assert!(
        refill_at.duration_since(reset).abs() < jiff::SignedDuration::from_secs(1),
        "{refill_at} vs {reset}"
    );
    assert_eq!(
        failed.failure_tail.as_deref(),
        Some(
            format!(
                "stopped on a provider limit: \"Usage limit reached\"; it refills at {}",
                rimz::utils::time::format_local_timestamp(refill_at)
            )
            .as_str()
        )
    );
    assert!(store.list_messages().expect("list messages").is_empty());
}

#[cfg(unix)]
#[test]
fn user_shell_subagent_entrypoints_do_not_create_room_state() {
    let env = Env::new();
    let state = env.state_path_for(&env.project_root);
    let long_runtime = env.home_root.join("r".repeat(180));
    std::fs::create_dir_all(&long_runtime).expect("long runtime root");

    let profiles = env
        .rimz()
        .env("XDG_RUNTIME_DIR", &long_runtime)
        .args(["subagents", "profiles"])
        .output()
        .expect("list profiles");
    assert!(
        profiles.status.success(),
        "profiles failed: {}",
        String::from_utf8_lossy(&profiles.stderr)
    );
    assert!(!state.root.exists(), "profiles created room state");

    let launch = env
        .rimz()
        .env("XDG_RUNTIME_DIR", &long_runtime)
        .args(["subagents", "codex", "hello"])
        .output()
        .expect("reject user-shell launch");
    assert!(!launch.status.success(), "user-shell launch succeeded");
    assert!(
        String::from_utf8_lossy(&launch.stderr)
            .contains("only available to an agent RimZ can identify"),
        "{}",
        String::from_utf8_lossy(&launch.stderr)
    );
    assert!(!state.root.exists(), "launch refusal created room state");
}

#[cfg(unix)]
#[test]
fn user_shell_launches_a_subagent_profile_as_a_top_level_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    // One tree refuses a name in both namespaces, so the planner tests own that case.
    for (namespace, name, front, body) in [
        (
            "agents",
            "claude",
            "description: Claude base",
            "Base instructions.",
        ),
        (
            "agents",
            "main-only",
            "description: Main\nharness: claude\ntools: []",
            "",
        ),
        (
            "subagents",
            "scout",
            "description: Scout\nharness: claude\nmodel: sonnet\ntools: []",
            "",
        ),
    ] {
        crate::common::write_definition(&env, namespace, name, front, body);
    }
    let explained_model = |args: &[&str]| {
        let output = env
            .rimz()
            .args(["agents", "explain"])
            .args(args)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .clone();
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("explain JSON");
        let argv = report["provider_argv"].as_array().unwrap().clone();
        argv.windows(2)
            .find(|pair| pair[0] == "--model")
            .map(|pair| pair[1].as_str().unwrap().to_owned())
    };
    let wrong_doorway = env
        .rimz()
        .args(["agents", "explain", "scout"])
        .output()
        .unwrap();
    assert!(!wrong_doorway.status.success());
    assert!(
        String::from_utf8_lossy(&wrong_doorway.stderr).contains(
            "profile `scout` is defined in `subagents/`, but `rimz agents` resolves `agents/`; launch it with `rimz agents scout --subagent-profile`, or move or copy the definition to `agents/`"
        ),
        "{}",
        String::from_utf8_lossy(&wrong_doorway.stderr)
    );
    assert_eq!(
        explained_model(&["scout", "--subagent-profile"]).as_deref(),
        Some("sonnet")
    );

    let shim = write_env_dump_shim(&env, "claude");
    let session_name = env.resolve_workspace(&env.project_root).session_name;
    let launch = |spec: &str, place: &[&str]| {
        env.rimz()
            .args(["--mux", "zellij", "agents", spec, "--subagent-profile"])
            .args(["--bg", "--new-pane"])
            .args(place)
            .arg("task")
            .env("SHELL", write_fake_login_shell(&env, "probe-sh", &[]))
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &session_name)
            .env("PATH", path_with_front(&shim))
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session_name} [Created 1s ago]\n"),
            )
            .bounded_output()
            .unwrap()
    };
    let events = env.state_path_for(&env.project_root).events_log;
    let events_before = std::fs::read(&events).unwrap_or_default();
    let refused = launch("main-only", &["--name", "probe"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(
            "--subagent-profile takes one profile name defined in subagents/, and `main-only` is defined only in agents/; drop --subagent-profile to launch it"
        ),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&events).unwrap_or_default(), events_before);
    assert!(
        !env.home_root.join("mux.log").exists(),
        "a refused launch must not reach the mux"
    );

    let out = launch("scout", &["--name", "probe"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let snapshot = env.store().snapshot_cached().unwrap();
    let row = snapshot
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("probe"))
        .expect("the launched row");
    assert_eq!(row.profile.as_deref(), Some("scout"));
    assert_eq!(
        row.profile_scope,
        Some(rimz::config::effective::ProfileScope::Subagents)
    );
    assert_eq!(row.parent_agent_id, None);
    assert_eq!(row.launch_depth, None);
    // The relaunch of the row replays the subagent definition.
    assert_eq!(explained_model(&["@probe"]).as_deref(), Some("sonnet"));
    let refused = env
        .rimz()
        .args(["agents", "explain", "@probe", "--subagent-profile"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(
            "--subagent-profile applies to a profile name; `@probe` explains the profile table its launch recorded; drop the flag"
        ),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // In a team's lane, a role named like the profile does not take the flagged name over.
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: scout\nstages: [Build]\nroles:\n  - {role: scout, profile: main-only, owns: [Build]}",
        "Ship it.",
    );
    crate::channel::register_idle_lane_agent(&env, "sess-forge", "forge", Some("forge"));
    let explained = env
        .rimz()
        .env(rimz::workspace::ENV_CHANNEL, "forge")
        .args(["agents", "explain", "scout", "--subagent-profile", "--json"])
        .output()
        .unwrap();
    assert!(
        explained.status.success(),
        "{}",
        String::from_utf8_lossy(&explained.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&explained.stdout).unwrap();
    assert!(
        report["provider_argv"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| pair[0] == "--model" && pair[1] == "sonnet"),
        "{report}"
    );
    let out = launch("scout", &["--name", "laned", "--channel", "forge"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let snapshot = env.store().snapshot_cached().unwrap();
    let row = snapshot
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("laned"))
        .expect("the lane launch's row");
    assert_eq!(row.profile.as_deref(), Some("scout"));
    assert_eq!((row.team.as_deref(), row.role.as_deref()), (None, None));
    assert_eq!(
        row.profile_scope,
        Some(rimz::config::effective::ProfileScope::Subagents)
    );
}

#[cfg(unix)]
struct SilentChildFixture {
    env: Env,
    workspace: rimz::ResolvedWorkspace,
    store: rimz::Store,
    parent_id: AgentSessionId,
    child_kind: AgentKind,
    child_id: AgentSessionId,
    run: rimz::store::run::RunRecord,
    now: jiff::Timestamp,
}

#[cfg(unix)]
impl SilentChildFixture {
    fn new(child_kind: &str, turn_age_secs: u64) -> Self {
        let env = Env::new();
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store.record_workspace(&workspace).unwrap();
        let parent_kind = AgentKind::new_unchecked("claude");
        let parent_id = AgentSessionId::from("planner-session");
        let child_kind = AgentKind::new_unchecked(child_kind);
        let child_id = AgentSessionId::from("child-session");
        let now = jiff::Timestamp::now();
        let turn_started = now - std::time::Duration::from_secs(turn_age_secs);
        for (kind, id, name, launch) in [
            (&parent_kind, &parent_id, "planner", LaunchParams::default()),
            (
                &child_kind,
                &child_id,
                "still-silver",
                LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(parent_kind.clone()),
                    launch_depth: Some(1),
                    ..Default::default()
                },
            ),
        ] {
            let mut event = EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: id.clone(),
                    launch_id: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch,
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            );
            event.timestamp = turn_started;
            store.append_event(&event).expect("seed live agent");
        }
        let mut event = EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            child_kind.as_str(),
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(child_id.clone()),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        );
        event.timestamp = turn_started;
        store
            .append_event(&event)
            .expect("start a silent child turn");
        let mut run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            child_kind.clone(),
            rimz::agents::PermissionMode::Auto,
            "gate the release".to_owned(),
            env.project_root.clone(),
        );
        run.agent_id = Some(child_id.clone());
        run.subagent = true;
        run.status = rimz::store::run::RunStatus::Running;
        rimz::harness::run::create(store.paths(), &run).unwrap();
        Self {
            env,
            workspace,
            store,
            parent_id,
            child_kind,
            child_id,
            run,
            now,
        }
    }

    #[track_caller]
    fn notify(&self, window: u32) {
        self.env
            .rimz()
            .args(rimz::child_process::agent_helper_argv(
                "stall-notice",
                &rimz::harness::stall_notice::StallNoticeRequest {
                    workspace_id: self.workspace.workspace_id.clone(),
                    run_id: self.run.run_id.clone(),
                    stalled_after_secs: window,
                    no_request_after_secs: 60,
                    continuation: rimz::harness::park_notice::Continuation::Off,
                },
            ))
            .assert()
            .success();
    }

    fn notices(&self) -> Vec<rimz::store::message::MessageRecord> {
        self.store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                serde_json::to_value(&message.sender).unwrap()["notice"] == "subagent_stalled"
            })
            .collect()
    }

    #[track_caller]
    fn stats_assists(&self) -> serde_json::Value {
        let stats = self
            .env
            .rimz()
            .args(["stats", "--assists", "--all", "--json"])
            .output()
            .unwrap();
        assert!(
            stats.status.success(),
            "stats --assists failed: {}",
            String::from_utf8_lossy(&stats.stderr)
        );
        serde_json::from_slice(&stats.stdout).unwrap()
    }
}

#[cfg(unix)]
#[test]
fn silent_child_tells_its_parent_once_and_records_the_queued_assist() {
    use rimz::harness::assist_log::AssistRecord;
    use rimz::store::message::{DeliveryGate, MessageSender};

    let fixture = SilentChildFixture::new("codex", 3_600);
    rimz::agent_activity::touch(
        &fixture.env.runtime_paths(),
        fixture.child_kind.as_str(),
        fixture.child_id.as_str(),
        rimz::agent_activity::ToolRun::Reset,
        true,
        jiff::Timestamp::now(),
    )
    .unwrap();
    fixture.notify(1_800);
    assert!(
        fixture.notices().is_empty(),
        "a fresh heartbeat suppresses the stale lifecycle clock"
    );
    let heartbeat_path = std::fs::read_dir(&fixture.env.runtime_paths().agent_activity_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let heartbeat = rimz::agent_activity::AgentActivity {
        kind: fixture.child_kind.clone(),
        agent_id: fixture.child_id.clone(),
        at: fixture.now - std::time::Duration::from_secs(1_920),
        tool_at: None,
        repeat: None,
        running_tool: None,
        running_tool_at: None,
    };
    rimz::disk::atomic::write_temp_then_rename_cache(&heartbeat_path, &heartbeat).unwrap();
    fixture.notify(3_000);
    assert!(
        fixture.notices().is_empty(),
        "helper uses the request's window and the folded heartbeat"
    );
    fixture.notify(1_900);
    assert!(
        fixture.notices().is_empty(),
        "mid-turn parent notice waits 60s past the configured stall window"
    );
    fixture.notify(1_800);
    fixture.notify(1_800);
    let queued = fixture.notices();
    assert_eq!(queued.len(), 1, "one notice per run");
    assert_eq!(queued[0].agent_id, fixture.parent_id);
    assert_eq!(queued[0].about_run, Some(fixture.run.run_id.clone()));
    assert_eq!(queued[0].gate, DeliveryGate::Done);
    assert!(matches!(queued[0].sender, MessageSender::Harness { .. }));
    assert_eq!(
        queued[0].text,
        "@still-silver has been silent for 32m and is still running; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
    let stamped = rimz::harness::run::load(fixture.store.paths(), &fixture.run.run_id).unwrap();
    assert!(stamped.stall_noticed_at.is_some());
    assert_eq!(stamped.status, rimz::store::run::RunStatus::Running);
    let stats = fixture.stats_assists();
    assert_eq!(stats["rollup"]["stall_notices"], 1, "{stats}");
    let assist: AssistRecord = serde_json::from_value(serde_json::json!({
        "at": stats["events"][0]["at"], "assist": "stall_notice", "kind": "codex",
        "agent_id": fixture.child_id, "label": "@still-silver", "parent": "@planner",
        "silent_secs": stats["events"][0]["silent_secs"], "message_id": queued[0].message_id,
        "delivered": false
    }))
    .unwrap();
    assert_eq!(stats["events"][0], serde_json::to_value(assist).unwrap());
    rimz::agent_activity::touch(
        &fixture.env.runtime_paths(),
        fixture.child_kind.as_str(),
        fixture.child_id.as_str(),
        rimz::agent_activity::ToolRun::Reset,
        true,
        jiff::Timestamp::now(),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(&heartbeat_path, &heartbeat).unwrap();
    fixture.notify(1_800);
    assert_eq!(
        fixture.notices().len(),
        1,
        "recovery and another stall do not rearm the run"
    );
}

#[cfg(unix)]
#[test]
fn silent_child_notice_reports_prior_stall_interrupt_mark() {
    use rimz::ids::MessageId;
    use rimz::store::message::{
        DeliveryGate, HarnessNotice, MessageBody, MessageSender, MessageStatus,
    };

    let fixture = SilentChildFixture::new("codex", 1_920);
    let interrupt_id = MessageId::new();
    let queued_at = fixture.now - std::time::Duration::from_secs(130);
    let typed_at = fixture.now - std::time::Duration::from_secs(125);
    for (method, status, at) in [
        ("message.queued", MessageStatus::Queued, queued_at),
        ("message.sent", MessageStatus::Sent, typed_at),
    ] {
        let mut event = EventEnvelope::new(
            fixture.workspace.workspace_id.clone(),
            &fixture.workspace.session_name,
            fixture.child_kind.as_str(),
            "message",
            method,
            serde_json::json!({
                "message_id": interrupt_id,
                "kind": fixture.child_kind,
                "agent_id": fixture.child_id,
                "gate": DeliveryGate::Done,
                "status": status,
                "body": MessageBody::Prompt,
                "forced": false,
                "text_len": 40,
                "attempts": 1,
                "sender": MessageSender::Harness {
                    notice: HarnessNotice::StallInterrupt,
                },
            }),
        );
        event.timestamp = at;
        fixture
            .store
            .append_event(&event)
            .expect("seed stall interrupt mark");
    }

    fixture.notify(1_900);
    assert!(
        fixture.notices().is_empty(),
        "marked mid-turn child still waits for the 60s settle period"
    );
    fixture.notify(1_800);
    let queued = fixture.notices();
    assert_eq!(
        queued.len(),
        1,
        "expected one parent notice past settle time"
    );
    assert_eq!(queued[0].agent_id, fixture.parent_id);
    assert_eq!(
        queued[0].text,
        "@still-silver is still silent (32m) after RimZ interrupted it once 2m ago; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
}

#[cfg(unix)]
#[test]
fn released_native_wait_restarts_the_stall_notice_helper_clock() {
    use rimz::agents::{
        FieldPatch, LocalContextPatch, LocalContextRefresh, TurnSettle, TurnSettleOutcome,
        spec_by_kind,
    };
    use rimz::store::message::{DeliveryGate, MessageSender};

    let release_native_wait = |fixture: &SilentChildFixture, release_at: jiff::Timestamp| {
        let runtime = fixture.env.runtime_paths();
        let droid = spec_by_kind("droid").expect("droid spec");
        let ask_at = fixture.now - std::time::Duration::from_secs(7_195);
        let wait = LocalContextRefresh {
            context: LocalContextPatch {
                settle: FieldPatch::Set(TurnSettle::new(ask_at, TurnSettleOutcome::NativeWait)),
                ..LocalContextPatch::default()
            },
            ..LocalContextRefresh::default()
        };
        rimz::store::agent_context::merge_local_context(
            &runtime,
            droid,
            fixture.child_id.as_str(),
            wait,
            ask_at,
        )
        .unwrap();
        let clear = LocalContextRefresh {
            context: LocalContextPatch {
                settle: FieldPatch::Clear,
                ..LocalContextPatch::default()
            },
            ..LocalContextRefresh::default()
        };
        rimz::store::agent_context::merge_local_context(
            &runtime,
            droid,
            fixture.child_id.as_str(),
            clear,
            release_at,
        )
        .unwrap();
    };

    // Fresh fixture 1: native wait held past the 1800s window (7200s since ask) and cleared just
    // now with no lifecycle hook. The helper must claim nothing, queue nothing, and log no assist.
    let fresh = SilentChildFixture::new("droid", 7_200);
    release_native_wait(&fresh, jiff::Timestamp::now());
    fresh.notify(1_800);
    let fresh_run = rimz::harness::run::load(fresh.store.paths(), &fresh.run.run_id).unwrap();
    let fresh_notices = fresh.notices();
    let fresh_stats = fresh.stats_assists();
    assert!(
        fresh_run.stall_noticed_at.is_none(),
        "released-just-now run must not be claimed; run={fresh_run:?}, notices={fresh_notices:?}"
    );
    assert!(
        fresh_notices.is_empty(),
        "released-just-now wait must queue no SUBAGENT_STALLED; notices={fresh_notices:?}"
    );
    assert_eq!(
        fresh_stats["rollup"]["stall_notices"], 0,
        "released-just-now wait must record no stall_notice assist; stats={fresh_stats}"
    );

    // Fresh fixture 2: native wait held past the window (7200s since ask) and cleared 1920s (32m)
    // ago with no lifecycle hook. The helper claims once, and silence counts from the release.
    let stale = SilentChildFixture::new("droid", 7_200);
    release_native_wait(&stale, stale.now - std::time::Duration::from_secs(1_920));
    stale.notify(1_800);
    stale.notify(1_800);
    let stale_notices = stale.notices();
    assert_eq!(
        stale_notices.len(),
        1,
        "expected one SUBAGENT_STALLED notice after a full post-release window; notices={stale_notices:?}"
    );
    assert_eq!(
        stale_notices[0].agent_id, stale.parent_id,
        "notice target mismatch; notice={:?}",
        stale_notices[0]
    );
    assert_eq!(
        stale_notices[0].about_run,
        Some(stale.run.run_id.clone()),
        "notice run link mismatch; notice={:?}",
        stale_notices[0]
    );
    assert_eq!(
        stale_notices[0].gate,
        DeliveryGate::Done,
        "notice gate mismatch; notice={:?}",
        stale_notices[0]
    );
    assert!(
        matches!(stale_notices[0].sender, MessageSender::Harness { .. }),
        "notice sender mismatch; notice={:?}",
        stale_notices[0]
    );
    let stale_run = rimz::harness::run::load(stale.store.paths(), &stale.run.run_id).unwrap();
    assert!(
        stale_run.stall_noticed_at.is_some(),
        "stale post-release run must be claimed; run={stale_run:?}"
    );
    assert_eq!(
        stale_run.status,
        rimz::store::run::RunStatus::Running,
        "stall notice must leave the run open; run={stale_run:?}"
    );
    let stale_stats = stale.stats_assists();
    assert_eq!(
        stale_stats["rollup"]["stall_notices"], 1,
        "expected one stall_notice assist; stats={stale_stats}"
    );
    let assist_silent_secs = stale_stats["events"][0]["silent_secs"]
        .as_u64()
        .unwrap_or_else(|| panic!("missing numeric silent_secs in assist; stats={stale_stats}"));
    assert!(
        (1_920..3_600).contains(&assist_silent_secs),
        "assist silent_secs must count from release (>=1920s) and stay well below ask age (7200s); silent_secs={assist_silent_secs}, stats={stale_stats}"
    );
    let expected_minutes = assist_silent_secs / 60;
    assert_eq!(
        stale_notices[0].text,
        format!(
            "@still-silver has been silent for {expected_minutes}m and is still running; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
        ),
        "silence must count from the release ({expected_minutes}m), not the ask (2h); notice={:?}",
        stale_notices[0]
    );
    assert_eq!(
        stale_stats["events"][0]["message_id"],
        stale_notices[0].message_id.to_string(),
        "assist must link to the queued notice; stats={stale_stats}, notice={:?}",
        stale_notices[0]
    );
}

#[cfg(unix)]
#[test]
fn stalled_team_gets_one_notice_and_one_assist_per_visit() {
    use rimz::harness::stall_nudge::StallNudgeRequest;

    let env = Env::new();
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();
    let team: rimz::config::Team = toml::from_str(concat!(
        "stages = ['Build']\nleader = 'lead'\n",
        "[[roles]]\nrole = 'lead'\nprofile = 'claude'\nowns = ['Build']",
    ))
    .unwrap();
    rimz::harness::team_notes::register(
        &store,
        &env.project_root,
        "crew",
        &team,
        rimz::harness::team_notes::Launch::Fresh,
    )
    .unwrap();
    let started = jiff::Timestamp::now() - std::time::Duration::from_secs(4_000);
    let stamp = started
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    let visit = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", &stamp)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .unwrap()
        .timestamp();
    std::fs::write(
        env.project_root.join(".rimz/team/blackboard.md"),
        format!("Stage: Build (@lead)\n## Progress\n- {stamp} @user: opened Build\n"),
    )
    .unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("lead-session");
    let mut event = EventEnvelope::agent_launched(
        workspace.workspace_id.clone(),
        &workspace.session_name,
        &kind,
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: agent_id.clone(),
            launch_id: None,
            agent_name: "lead".into(),
            agent_name_explicit: true,
            launch: LaunchParams {
                team: Some("crew".into()),
                role: Some("lead".into()),
                ..Default::default()
            },
            state: AgentLaunchState::Bound,
            run_id: None,
            pane_id: None,
            runtime_owner: None,
            worktree_path: Some(env.project_root.display().to_string()),
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    event.timestamp = started;
    store.append_event(&event).unwrap();
    let request = StallNudgeRequest {
        workspace_id: workspace.workspace_id.clone(),
        checkout: env.project_root.clone(),
        team: "crew".into(),
        leader_role: Some("lead".into()),
        stage: "Build".into(),
        visit_started_at: visit,
        stalled_since: started,
        target: (kind.clone(), agent_id.clone()),
        members: vec![(kind, agent_id.clone())],
    };
    let mut counts = Vec::new();
    for _ in 0..2 {
        env.rimz()
            .args(rimz::child_process::agent_helper_argv(
                "stall-nudge",
                &request,
            ))
            .assert()
            .success();
        let messages = store.list_messages().unwrap();
        let notices = messages
            .iter()
            .filter(|message| {
                serde_json::to_value(&message.sender).unwrap()["notice"] == "team_stalled"
            })
            .collect::<Vec<_>>();
        let output = env
            .rimz()
            .args(["stats", "--assists", "--all", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stats: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        counts.push((
            notices.len(),
            stats["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["assist"] == "stall_nudge")
                .count(),
        ));
    }
    assert_eq!(
        counts,
        [(1, 1), (1, 1)],
        "one TEAM_STALLED notice and assist per visit"
    );

    // Each premise withdraws its notice at the next attempt, untyped: a later visit to the same
    // stage ends the first notice's visit, and a prompt to the lead withdraws the second.
    let minute = |at: jiff::Timestamp| {
        let stamp = at
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%Y-%m-%d %H:%M")
            .to_string();
        let parsed = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", &stamp)
            .unwrap()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .unwrap()
            .timestamp();
        (stamp, parsed)
    };
    let (reentered, revisit) = minute(jiff::Timestamp::now() + std::time::Duration::from_secs(120));
    std::fs::write(
        env.project_root.join(".rimz/team/blackboard.md"),
        format!(
            "Stage: Build (@lead)\n## Progress\n- {stamp} @user: opened Build\n\
             - {reentered} @user: opened Build\n"
        ),
    )
    .unwrap();
    let first = store.list_messages().unwrap().remove(0).message_id;
    env.rimz().args(["message", "sweep"]).assert().success();
    let request = StallNudgeRequest {
        visit_started_at: revisit,
        ..request
    };
    env.rimz()
        .args(rimz::child_process::agent_helper_argv(
            "stall-nudge",
            &request,
        ))
        .assert()
        .success();
    let second = store.list_messages().unwrap().remove(0).message_id;
    let prompt = rimz::agents::AgentLifecycleObservation::new(
        Some(agent_id.clone()),
        rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
    );
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &prompt,
        ))
        .unwrap();
    env.rimz().args(["message", "sweep"]).assert().success();
    let history = store.list_message_history().unwrap();
    let ending = |id: &rimz::ids::MessageId| {
        history
            .iter()
            .find(|record| &record.message_id == id)
            .map(|record| {
                (
                    record.status,
                    record.last_error.clone(),
                    record.last_sent_at.is_none(),
                )
            })
    };
    assert_eq!(
        [ending(&first), ending(&second)],
        [
            Some((
                rimz::store::message::MessageStatus::Canceled,
                Some("stage Build ended before delivery".to_owned()),
                true
            )),
            Some((
                rimz::store::message::MessageStatus::Canceled,
                Some("agent was prompted after this message was queued".to_owned()),
                true
            )),
        ],
        "{history:?}"
    );
    assert!(store.list_messages().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn overload_held_child_on_a_failed_row_tells_its_parent_it_stopped() {
    use rimz::harness::stall_notice::StallNoticeRequest;

    let env = Env::new();
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("qwen");
    let child_id = AgentSessionId::from("child-session");
    let stopped_at = jiff::Timestamp::now() - std::time::Duration::from_secs(3_600);
    for (kind, id, name, launch) in [
        (&parent_kind, &parent_id, "planner", LaunchParams::default()),
        (
            &child_kind,
            &child_id,
            "still-silver",
            LaunchParams {
                parent_agent_id: Some(parent_id.clone()),
                parent_agent_kind: Some(parent_kind.clone()),
                launch_depth: Some(1),
                ..Default::default()
            },
        ),
    ] {
        let mut event = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: id.clone(),
                launch_id: None,
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch,
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        );
        event.timestamp = stopped_at;
        store.append_event(&event).expect("seed live agent");
    }
    // The overload stop leaves the child's row raw `Failed` while its run stays open.
    for (hook, signal) in [
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "StopFailure",
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        let mut event = EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            child_kind.as_str(),
            hook,
            &AgentLifecycleObservation::new(Some(child_id.clone()), signal),
        );
        event.timestamp = stopped_at;
        store.append_event(&event).expect("stop the child's turn");
    }
    let mut context = rimz::agents::AgentContext::new(child_kind.as_str(), stopped_at);
    context.turn_error = Some(rimz::agents::AgentTurnError {
        model: None,
        ended_turn: false,
        class: rimz::agents::TurnErrorClass::PausedOverloaded,
        at: stopped_at,
        label: Some("API Error: Overloaded".to_owned()),
        refill_at: None,
    });
    rimz::store::agent_context::write_record(
        &env.runtime_paths(),
        &rimz::agents::context::record::AgentContextRecord::new(
            child_kind.as_str(),
            child_id.as_str(),
            context,
        ),
    )
    .expect("seed the overload marker");
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind,
        rimz::agents::PermissionMode::Auto,
        "gate the release".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some(child_id);
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    env.rimz()
        .args(rimz::child_process::agent_helper_argv(
            "stall-notice",
            &StallNoticeRequest {
                workspace_id: workspace.workspace_id.clone(),
                run_id: run.run_id.clone(),
                stalled_after_secs: 1_800,
                no_request_after_secs: 60,
                continuation: rimz::harness::park_notice::Continuation::Off,
            },
        ))
        .assert()
        .success();
    let queued: Vec<_> = store
        .list_messages()
        .unwrap()
        .into_iter()
        .filter(|message| {
            serde_json::to_value(&message.sender).unwrap()["notice"] == "subagent_stalled"
        })
        .collect();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].agent_id, parent_id);
    assert_eq!(
        queued[0].text,
        "@still-silver stopped on a turn error 1h ago: \"API Error: Overloaded\"; its pane is open. Its run stays open. RimZ will not continue it: look with `rimz pane capture @still-silver`, continue it with `rimz message @still-silver \"continue\"`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
    let stamped = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert!(stamped.stall_noticed_at.is_some());
}

#[cfg(unix)]
#[test]
fn registered_child_that_never_starts_tells_its_parent_once_and_records_the_queued_assist() {
    never_started_child_notice(true);
}

#[cfg(unix)]
#[test]
fn provisional_child_that_never_registers_tells_its_parent_once_and_records_the_queued_assist() {
    never_started_child_notice(false);
}

#[cfg(unix)]
fn never_started_child_notice(registered: bool) {
    use rimz::harness::stall_notice::StallNoticeRequest;
    use rimz::store::message::{DeliveryGate, MessageSender};

    let env = Env::new();
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("planner-session");
    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("launch_child");
    let launched_at = jiff::Timestamp::now() - std::time::Duration::from_secs(3_600);
    for (kind, id, name, launch, prompt, state) in [
        (
            &parent_kind,
            &parent_id,
            "planner",
            LaunchParams::default(),
            None,
            AgentLaunchState::Bound,
        ),
        (
            &child_kind,
            &child_id,
            "still-silver",
            LaunchParams {
                parent_agent_id: Some(parent_id.clone()),
                parent_agent_kind: Some(parent_kind.clone()),
                launch_depth: Some(1),
                ..Default::default()
            },
            Some("gate the release".to_owned()),
            AgentLaunchState::Starting,
        ),
    ] {
        let mut event = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: id.clone(),
                launch_id: None,
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch,
                state,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt,
                description: None,
            },
        );
        event.timestamp = launched_at;
        store.append_event(&event).unwrap();
    }
    let bound_id = AgentSessionId::from("child-session");
    if registered {
        let mut observation =
            AgentLifecycleObservation::new(Some(bound_id.clone()), LifecycleSignal::Registered);
        observation.agent_name = Some("still-silver".to_owned());
        let mut event = EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            child_kind.as_str(),
            "SessionStart",
            &observation,
        );
        event.timestamp = launched_at;
        store.append_event(&event).unwrap();
    }
    let mut run = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind,
        rimz::agents::PermissionMode::Auto,
        "gate the release".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = registered.then_some(bound_id);
    run.agent_name = Some("still-silver".to_owned());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let notify = |window| {
        env.rimz()
            .args(rimz::child_process::agent_helper_argv(
                "stall-notice",
                &StallNoticeRequest {
                    workspace_id: workspace.workspace_id.clone(),
                    run_id: run.run_id.clone(),
                    stalled_after_secs: window,
                    no_request_after_secs: 60,
                    continuation: rimz::harness::park_notice::Continuation::Off,
                },
            ))
            .assert()
            .success();
    };
    let notices = || {
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                serde_json::to_value(&message.sender).unwrap()["notice"] == "subagent_stalled"
            })
            .collect::<Vec<_>>()
    };
    notify(7_200);
    assert!(notices().is_empty(), "inside the configured window");
    notify(1_800);
    notify(1_800);
    let queued = notices();
    assert_eq!(queued.len(), 1, "one never-started notice per run");
    assert_eq!(queued[0].agent_id, parent_id);
    assert_eq!(queued[0].gate, DeliveryGate::Done);
    assert!(matches!(queued[0].sender, MessageSender::Harness { .. }));
    assert_eq!(
        queued[0].text,
        "@still-silver has not started its first turn for 1h; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
    let stamped = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert!(stamped.stall_noticed_at.is_some());
    assert_eq!(stamped.status, rimz::store::run::RunStatus::Running);
    let stats = env
        .rimz()
        .args(["stats", "--assists", "--all", "--json"])
        .output()
        .unwrap();
    assert!(
        stats.status.success(),
        "{}",
        String::from_utf8_lossy(&stats.stderr)
    );
    let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["rollup"]["stall_notices"], 1);
    assert_eq!(stats["events"].as_array().unwrap().len(), 1);
    assert_eq!(stats["events"][0]["assist"], "stall_notice");
    assert_eq!(
        stats["events"][0]["message_id"],
        queued[0].message_id.to_string()
    );
    assert!(stats["events"][0]["silent_secs"].as_u64().unwrap() >= 3_600);
}

#[cfg(unix)]
#[test]
fn explain_uses_the_room_account_before_a_launch_batch_exists() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let home = env.home_root.join("claude-work");
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[agents]\nisolation = \"host\"\n[accounts.claude.work]\nhome = {:?}\n",
            home.display().to_string()
        ),
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .switch_room_login(
            &workspace,
            &rimz::ids::AgentKind::new_unchecked("claude"),
            &"work".parse().unwrap(),
        )
        .unwrap();
    let output = env
        .rimz()
        .args(["agents", "explain", "claude", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["account"], "claude@work");
}

#[test]
fn explain_names_where_each_tuning_value_came_from() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n\
         [tiers]\nintern = []\njunior = ['opus']\nsenior = ['astra']\nprincipal = []\n",
    )
    .unwrap();
    crate::common::write_repo_definition(
        &env,
        "agents",
        "hand",
        "description: Hand\nharness: claude",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "teams",
        "crew",
        "leader: lead\nstages: [Build]\nroles:\n  \
         - {role: lead, profile: hand, owns: [Build], fast: off, auto-compact: 400k}\n  \
         - {role: mate, profile: hand}",
        "Build.",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read]\nfast: on\ncode-mode: on\neffort: high\nauto-compact: 300k",
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        "description: Codex base\ntools: [Read]\neffort: medium\nfast: on",
        "Codex base.",
    );
    for (name, extra) in [
        ("plain", ""),
        ("cleared", "\nfast: auto"),
        ("slow", "\nfast: off"),
    ] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: Tuned\nharness: claude\ntools: [Read]{extra}"),
            "",
        );
    }
    crate::common::write_definition(
        &env,
        "teams",
        "squad",
        "description: Squad\nleader: lead\nstages: [Plan, Review]\nroles:\n  \
         - profile: plain\n    role: lead\n    owns: [Plan]\n    fast: off\n  \
         - profile: plain\n    role: judge\n    owns: [Review]",
        "Plan, then review.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "scout",
        "description: Scout\nharness: codex\ntools: [Read]",
        "",
    );
    let explain = |args: &[&str]| -> serde_json::Value {
        let output = env
            .rimz()
            .args(["agents", "explain"])
            .args(args)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };
    let tuning = |report: &serde_json::Value| {
        ["effort", "fast", "code_mode", "auto_compact"]
            .map(|key| (report[key].clone(), report[format!("{key}_source")].clone()))
    };
    let base = serde_json::json!("harness base claude");
    let from_base = [
        (serde_json::json!("high"), base.clone()),
        (serde_json::json!(true), base.clone()),
        (serde_json::json!(true), base.clone()),
        (serde_json::json!(300_000), base.clone()),
    ];
    assert_eq!(tuning(&explain(&["plain"])), from_base);
    assert_eq!(tuning(&explain(&["claude"])), from_base);

    let cleared = tuning(&explain(&["cleared"]));
    assert_eq!(
        cleared[1],
        (serde_json::Value::Null, serde_json::Value::Null)
    );
    assert_eq!(cleared[0], from_base[0]);
    let slow = explain(&["slow"]);
    assert_eq!(
        tuning(&slow)[1],
        (serde_json::json!(false), serde_json::json!("profile slow"))
    );
    assert!(
        slow["provider_argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg
                .as_str()
                .is_some_and(|arg| arg.contains("\"fastMode\":false"))),
        "{slow}"
    );
    assert_eq!(
        tuning(&explain(&["plain", "--no-fast"]))[1],
        (serde_json::json!(false), serde_json::json!("--no-fast"))
    );
    assert_eq!(
        tuning(&explain(&["slow", "--effort", "low"]))[0],
        (serde_json::json!("low"), serde_json::json!("--effort"))
    );
    assert_eq!(
        tuning(&explain(&["cleared", "--fast"]))[1],
        (serde_json::json!(true), serde_json::json!("--fast"))
    );
    assert_eq!(
        tuning(&explain(&["claude-fast"]))[1],
        (serde_json::json!(true), serde_json::json!("claude-fast"))
    );
    let codex = tuning(&explain(&[
        "plain",
        "--harness",
        "codex",
        "--model",
        "gpt-5.4",
    ]));
    assert_eq!(
        codex[0],
        (
            serde_json::json!("medium"),
            serde_json::json!("harness base codex")
        )
    );
    assert_eq!(
        codex[1],
        (
            serde_json::json!(true),
            serde_json::json!("harness base codex")
        )
    );

    // A bare kind routed by `--model` or `--tier` keeps the base of the kind it lands on, and
    // a tier credits nothing it did not choose.
    let effort_high = (serde_json::json!("high"), base.clone());
    assert_eq!(
        tuning(&explain(&["claude", "--model", "opus"]))[0],
        effort_high
    );
    let tiered = explain(&["claude", "--tier", "senior"]);
    assert_eq!(tiered["kind"], "codex", "{tiered}");
    assert_eq!(
        tuning(&tiered)[0],
        (
            serde_json::json!("medium"),
            serde_json::json!("harness base codex")
        )
    );
    assert_eq!(
        tuning(&explain(&["plain", "--tier", "junior"]))[0],
        effort_high
    );

    let lead = tuning(&explain(&["crew.lead"]));
    let role = serde_json::json!("role lead");
    assert_eq!(lead[1], (serde_json::json!(false), role.clone()));
    assert_eq!(
        lead[3],
        (
            serde_json::json!(400_000),
            serde_json::json!("profile crew.lead")
        )
    );
    assert_eq!(lead[0], effort_high);
    let lead = explain(&["crew.lead", "--harness", "codex", "--model", "gpt-5.4"]);
    assert_eq!(tuning(&lead)[1], (serde_json::json!(false), role));
    assert!(
        lead["provider_argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "service_tier=default"),
        "{lead}"
    );
    assert_eq!(
        tuning(&explain(&[
            "crew.mate",
            "--harness",
            "codex",
            "--model",
            "gpt-5.4"
        ]))[1],
        (
            serde_json::json!(true),
            serde_json::json!("harness base codex")
        )
    );
    // A Markdown role's own fast outlives `--harness` onto another kind as a TOML role's does.
    assert_eq!(
        tuning(&explain(&[
            "squad.lead",
            "--harness",
            "codex",
            "--model",
            "gpt-5.4"
        ]))[1],
        (serde_json::json!(false), serde_json::json!("role lead"))
    );
    assert_eq!(
        tuning(&explain(&[
            "squad.judge",
            "--harness",
            "codex",
            "--model",
            "gpt-5.4"
        ]))[1],
        (
            serde_json::json!(true),
            serde_json::json!("harness base codex")
        )
    );

    let human = |args: &[&str]| {
        let output = env
            .rimz()
            .args(["agents", "explain"])
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).unwrap()
    };
    let row = |text: &str, label: &str| {
        text.lines()
            .map(str::trim)
            .find_map(|line| line.strip_prefix(&format!("{label}:")).map(str::trim))
            .map(str::to_owned)
    };
    let plain = human(&["plain"]);
    for (label, value) in [
        ("effort", "high (harness base claude)"),
        ("fast", "on (harness base claude)"),
        ("code-mode", "on (harness base claude)"),
        ("auto-compact", "300000 (harness base claude)"),
    ] {
        assert_eq!(row(&plain, label).as_deref(), Some(value), "{plain}");
    }
    let cleared = human(&["cleared"]);
    assert_eq!(row(&cleared, "fast").as_deref(), Some("auto"), "{cleared}");
    let slow = human(&["slow"]);
    assert_eq!(row(&slow, "fast").as_deref(), Some("off"), "{slow}");

    // Listings show what the launch takes: an unwritten effort or fast lists the harness base's,
    // and a written one, `auto` included, still wins.
    let listed = |args: &[&str], rows: &str| -> Vec<(String, Option<String>, bool)> {
        let output = env
            .rimz()
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        let entries = if rows.is_empty() { &json } else { &json[rows] };
        let mut listed = entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["namespace"] != "subagents")
            .filter(|entry| ["plain", "cleared", "slow"].contains(&entry["name"].as_str().unwrap()))
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap().to_owned(),
                    entry["effort"].as_str().map(str::to_owned),
                    entry["fast"].as_bool().unwrap_or(false),
                )
            })
            .collect::<Vec<_>>();
        listed.sort();
        listed
    };
    let high = || Some("high".to_owned());
    assert_eq!(
        listed(&["agents", "profiles", "--json"], ""),
        [
            ("cleared".to_owned(), high(), false),
            ("plain".to_owned(), high(), true),
            ("slow".to_owned(), high(), false),
        ]
    );
    assert_eq!(
        listed(&["agents", "validate", "--json"], "rows"),
        [
            ("cleared".to_owned(), high(), false),
            ("plain".to_owned(), high(), true),
            ("slow".to_owned(), high(), false),
        ]
    );
    let scout = env
        .rimz()
        .args(["subagents", "profiles", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let scout: serde_json::Value = serde_json::from_slice(&scout).unwrap();
    let scout = scout
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "scout")
        .unwrap();
    assert_eq!(
        (&scout["effort"], &scout["fast"]),
        (&serde_json::json!("medium"), &serde_json::json!(true)),
        "{scout}"
    );
}

#[test]
fn explain_kind_override_uses_only_the_final_kinds_defaults() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for kind in ["qwen", "opencode"] {
        crate::common::write_kind_base(&env, kind);
        crate::common::write_definition(
            &env,
            "agents",
            "reviewer",
            "description: Reviewer\nharness: claude\ntools: [Read]",
            "Review the code.",
        );
        let output = env
            .rimz()
            .args([
                "agents",
                "explain",
                "reviewer",
                "--harness",
                kind,
                "--model",
                "custom-model",
                "--json",
            ])
            .assert()
            .success()
            .get_output()
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["kind"], kind);
        assert!(report["effort"].is_null(), "{report}");
        assert_eq!(
            report["mode"].as_str(),
            (kind == "opencode").then_some("auto"),
            "{report}"
        );
        let argv = report["provider_argv"].as_array().unwrap();
        assert!(
            !argv
                .iter()
                .any(|arg| arg == "--approval-mode" || arg == "--effort"),
            "{report}"
        );

        let (fm, explain_args, warning) = if kind == "opencode" {
            (
                "description: Reviewer\nharness: opencode\ntools: [Read]\neffort: high",
                vec!["agents", "explain", "reviewer", "--json"],
                "warning: `reviewer` effort high needs a model on opencode; launching without it; \
                 set `model:` or pass --model"
                    .to_owned(),
            )
        } else {
            (
                "description: Reviewer\nharness: claude\ntools: [Read]\neffort: high",
                vec![
                    "agents",
                    "explain",
                    "reviewer",
                    "--harness",
                    kind,
                    "--model",
                    "custom-model",
                    "--json",
                ],
                format!(
                    "warning: `reviewer` effort high is unsupported on {kind}; launching without it"
                ),
            )
        };
        crate::common::write_definition(&env, "agents", "reviewer", fm, "Review the code.");
        let output = env
            .rimz()
            .args(explain_args)
            .assert()
            .success()
            .stderr(contains(warning))
            .get_output()
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["kind"], kind);
        assert!(report["effort"].is_null(), "{report}");
        assert!(
            report["provider_argv"]
                .as_array()
                .unwrap()
                .iter()
                .all(|arg| arg != "--effort" && arg != "high"),
            "{report}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches("effort high").count(), 1, "{stderr}");
    }
}

/// Claude's `default` tool preset refuses the definition, alone or beside other names, in
/// `rimz agents validate` and at launch, with the fix.
#[test]
fn validate_and_explain_refuse_claude_default_tools() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    std::fs::create_dir_all(env.agents_home().join("agents")).unwrap();
    let reason = |entry: &str| {
        format!(
            "`{entry}` in `tools:` is Claude's tool preset, which RimZ does not read; list the \
             tools by name, or write `capabilities:`"
        )
    };
    let cases = [
        ("alone", "[default]", "default"),
        ("mixed", "[Default, Agent]", "Default"),
    ];
    for (name, tools, _) in cases {
        // Written by hand: `write_definition` would add a home harness base over the built-in one.
        std::fs::write(
            env.agents_home().join(format!("agents/{name}.md")),
            format!("---\ndescription: probe\nharness: claude\ntools: {tools}\n---\n"),
        )
        .unwrap();
    }
    let validate = env
        .rimz()
        .args(["agents", "validate"])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let stdout = String::from_utf8(validate.stdout).unwrap();
    for (name, _, entry) in cases {
        let file = format!("agents/{name}.md");
        assert!(
            stdout
                .lines()
                .any(|line| line.contains(&file) && line.contains(&reason(entry))),
            "{stdout}"
        );
        env.rimz()
            .args(["agents", "explain", name])
            .assert()
            .code(1)
            .stderr(contains(reason(entry)));
    }
}

#[test]
fn explain_skill_callability_follows_the_applied_tools_list() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_kind_base(&env, "pi");
    let mut actual = Vec::new();
    for (name, tools) in [("reader", "\ntools: [Read, Bash]"), ("native", "")] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: Reader\nharness: pi{tools}"),
            "Read the code.",
        );
        let output = env
            .rimz()
            .args(["agents", "explain", name, "--json"])
            .assert()
            .success()
            .get_output()
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let human = env
            .rimz()
            .args(["agents", "explain", name])
            .assert()
            .success()
            .get_output()
            .clone();
        let human = String::from_utf8(human.stdout).unwrap();
        actual.push((
            name,
            report["skills"]["callable"].clone(),
            report["prompt"]["reminder"]
                .as_str()
                .unwrap()
                .contains("### Skills"),
            report["skills"]["host"].clone(),
            human
                .lines()
                .find(|line| line.trim().starts_with("callable:"))
                .unwrap()
                .trim()
                .to_owned(),
        ));
        assert!(
            report["warnings"].as_array().unwrap().is_empty(),
            "{report}"
        );
    }
    assert_eq!(
        actual,
        [
            (
                "reader",
                serde_json::json!([]),
                false,
                serde_json::Value::Null,
                "callable: none (tools list has no Skill)".into()
            ),
            (
                "native",
                serde_json::Value::Null,
                true,
                serde_json::Value::Null,
                "callable: native discovery".into()
            ),
        ]
    );
}

#[test]
fn explain_shows_the_grant_of_the_launch() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_kind_base(&env, "claude");
    crate::common::write_kind_base(&env, "pi");
    for (name, frontmatter) in [
        (
            "crew",
            "harness: claude\ncapabilities: [read]\nallowed-tools: [\"Read(src/*)\"]",
        ),
        ("pi-crew", "harness: pi\ncapabilities: [read]"),
    ] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: Crew\n{frontmatter}"),
            "Crew.",
        );
    }
    let mut actual = Vec::new();
    for (name, frontmatter) in [
        (
            "granted",
            "extends: crew\ncapabilities: [+bash, +rimz-lsp]\nallowed-tools: [\"+Bash(git *)\"]",
        ),
        ("web", "extends: pi-crew\ncapabilities: [+web]"),
        (
            "skill-less",
            "extends: pi-crew\ncapabilities: [+rimz-lsp]\nskills: []",
        ),
        ("native", "harness: pi"),
    ] {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: Granted\n{frontmatter}"),
            "Work.",
        );
        let output = env
            .rimz()
            .args(["agents", "explain", name, "--json"])
            .assert()
            .success()
            .get_output()
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let human = env
            .rimz()
            .args(["agents", "explain", name])
            .assert()
            .success()
            .get_output()
            .clone();
        let human = String::from_utf8(human.stdout).unwrap();
        let callable = human.lines().find(|line| line.starts_with("  callable:"));
        let section: Vec<String> = human
            .lines()
            .skip_while(|line| *line != "Grant")
            .skip(1)
            .take_while(|line| !line.is_empty())
            .chain(callable)
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        actual.push((name, report["grant"].clone(), section));
    }
    let lsp = "mcp(lsp)";
    let native_reach = [
        ("rimz-lsp", lsp),
        ("rimz-shell", "mcp(shell)"),
        ("rimz-watch", "mcp(watch)"),
        ("rimz-subagents", "mcp(subagent)"),
        ("rimz-agents", "mcp(agent)"),
        ("rimz-teams", "mcp(team)"),
        ("rimz-workflow", "mcp(workflow)"),
        ("rimz-loop", "mcp(schedule)"),
        ("rimz-message", "mcp(message)"),
        ("rimz-ask", "mcp(ask)"),
        (
            "rimz-control",
            "mcp(self_stop), mcp(self_compact), mcp(self_molt)",
        ),
        ("rimz-notes", "mcp(notes)"),
    ];
    assert_eq!(
        actual,
        [
            (
                "granted",
                serde_json::json!({
                    "tools": ["Read", "Grep", "Glob", "LS", "Bash", "Skill"],
                    "rimz_capabilities": [{"name": "rimz-lsp", "via": lsp}],
                    "subagents": null,
                    "allowed_tools": ["Read(src/*)", "Bash(git *)"],
                }),
                vec![
                    "tools: Read, Grep, Glob, LS, Bash, Skill".to_owned(),
                    format!("rimz-lsp: {lsp}"),
                    "subagents: unrestricted".to_owned(),
                    "allowed-tools: Read(src/*), Bash(git *)".to_owned(),
                    "callable: native discovery, less the RimZ skills outside the grant".to_owned(),
                ],
            ),
            (
                "web",
                serde_json::json!({
                    "tools": ["Read", "Grep", "Glob", "LS", "Skill"],
                    "rimz_capabilities": [],
                    "subagents": null,
                    "allowed_tools": null,
                }),
                vec![
                    "tools: Read, Grep, Glob, LS, Skill".to_owned(),
                    "rimz: no RimZ capability".to_owned(),
                    "subagents: unrestricted".to_owned(),
                    "allowed-tools: none".to_owned(),
                    "callable: native discovery, less the RimZ skills outside the grant".to_owned(),
                ],
            ),
            // Pi is served RimZ's MCP server, so a grant reaches its capability without the
            // skill, and a profile with no grant reaches every capability.
            (
                "skill-less",
                serde_json::json!({
                    "tools": ["Read", "Grep", "Glob", "LS", "Skill"],
                    "rimz_capabilities": [{"name": "rimz-lsp", "via": lsp}],
                    "subagents": null,
                    "allowed_tools": null,
                }),
                vec![
                    "tools: Read, Grep, Glob, LS, Skill".to_owned(),
                    format!("rimz-lsp: {lsp}"),
                    "subagents: unrestricted".to_owned(),
                    "allowed-tools: none".to_owned(),
                    "callable: rimz-lsp".to_owned(),
                ],
            ),
            (
                "native",
                serde_json::json!({
                    "tools": null,
                    "rimz_capabilities": native_reach
                        .iter()
                        .map(|(name, via)| serde_json::json!({"name": name, "via": via}))
                        .collect::<Vec<_>>(),
                    "subagents": null,
                    "allowed_tools": null,
                }),
                std::iter::once("tools: provider default (no tools list)".to_owned())
                    .chain(
                        native_reach
                            .iter()
                            .map(|(name, via)| format!("{name}: {via}"))
                    )
                    .chain([
                        "subagents: unrestricted".to_owned(),
                        "allowed-tools: none".to_owned(),
                        "callable: native discovery".to_owned(),
                    ])
                    .collect(),
            ),
        ]
    );
}

#[test]
fn explain_prints_the_plan_without_side_effects() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let state = env.state_path_for(&env.project_root);
    let runtime = env.runtime_paths();
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("write explain profiles");
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base",
        "Base instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        "description: Codex base",
        "Base instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "writer",
        "description: Writer\nharness: claude\nmodel: fable\neffort: high\nmode: ask\ntools: [Skill]",
        "More instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nextends: writer\nskills: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "fast",
        "description: Fast worker\nharness: codex\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "captain",
        "description: Team leader\nharness: claude\ntools: [Skill]",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "duo",
        "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: captain, owns: [Build]}",
        "Complete the work.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "scout",
        "description: Inspect the code\nharness: codex\ntools: []",
        "",
    );
    assert!(!state.root.exists());
    assert!(!runtime.prompt_dir().exists());

    let output = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("explain JSON");
    assert!(report.get("tier").is_none());
    assert!(report.get("reentry").is_none());
    let artifact = std::path::Path::new(report["prompt"]["artifact"].as_str().unwrap());
    assert_eq!(artifact.parent(), Some(runtime.prompt_dir().as_path()));
    let filename = artifact.file_name().unwrap().to_str().unwrap();
    let digest = filename
        .strip_prefix("sys.")
        .unwrap()
        .strip_suffix(".md")
        .unwrap();
    assert_eq!(digest.len(), 32);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(
        !artifact.exists(),
        "explain materialized its planned prompt"
    );
    let provider_argv = report["provider_argv"].as_array().unwrap();
    assert!(provider_argv.windows(2).any(|pair| {
        pair[0] == "--system-prompt-file" && pair[1] == report["prompt"]["artifact"]
    }));
    assert!(
        provider_argv
            .windows(2)
            .any(|pair| pair[0] == "--model" && pair[1] == "fable")
    );
    let reminder = report["prompt"]["reminder"].as_str().unwrap();
    assert!(reminder.contains("- shell: sh"));
    assert!(!reminder.contains("git status"));
    assert!(reminder.starts_with("<system_reminder>\nYou are @worker, running on"));
    assert!(!reminder.contains("effort"));
    assert!(reminder.contains(
        "Launch them through mcp(subagent). `subagent(x)` in any text means the profile `x` in \
         this list:"
    ));
    assert!(!reminder.contains("### RimZ capabilities"));
    assert!(!reminder.contains("### Skills"));
    assert!(!reminder.contains("skill(rimz-"));
    assert!(!reminder.contains("Skill(rimz-"));
    assert!(reminder.ends_with("\n</system_reminder>"));
    assert!(
        provider_argv
            .windows(2)
            .any(|pair| { pair[0] == "--append-system-prompt" && pair[1] == reminder })
    );
    let leader: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args(["agents", "explain", "captain", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .expect("leader explain JSON");
    let leader_reminder = leader["prompt"]["reminder"].as_str().unwrap();
    assert!(
        leader_reminder.contains("- `scout`: Inspect the code"),
        "{leader_reminder}"
    );
    assert!(leader_reminder.contains("### Skills"), "{leader_reminder}");
    assert_eq!(report["env"]["RIMZ_AGENT_PROFILE"], "worker");
    assert_eq!(report["env"]["RIMZ_AGENT_ID"], "");
    assert!(report["env"].get("RIMZ_AGENT_NAME").is_none());

    let mut protocol = serde_json::json!({
        "target": report["target"], "kind": report["kind"], "action": report["action"],
        "name": report["name"], "launch_id": report["launch_id"], "cwd": report["cwd"],
        "profile": report["profile"], "mode": report["mode"], "model": report["model"],
        "effort": report["effort"], "skills": report["skills"], "program": report["program"],
        "shell": report["argv"][0], "prompt": report["prompt"], "sandbox": report["sandbox"],
        "tier": report["tier"]
    });
    assert_eq!(protocol["shell"], "/bin/sh");
    protocol["shell"] = "<shell>".into();
    protocol["prompt"]["artifact"] = "<runtime>/prompt/sys.<digest>.md".into();
    protocol["prompt"]["reminder"] =
        "<system_reminder>\n<model and environment>\n</system_reminder>".into();
    let protocol = serde_json::to_string(&protocol)
        .unwrap()
        .replace(env.home_root.to_str().unwrap(), "<home>");
    insta::assert_json_snapshot!(
        serde_json::from_str::<serde_json::Value>(&protocol).unwrap(),
        @r#"
    {
      "action": "launch",
      "cwd": "<home>/project",
      "effort": "high",
      "kind": "claude",
      "launch_id": null,
      "mode": "ask",
      "model": "fable",
      "name": null,
      "profile": {
        "chain": [
          "worker",
          "claude"
        ],
        "name": "worker",
        "role": null,
        "team": null
      },
      "program": "claude",
      "prompt": {
        "artifact": "<runtime>/prompt/sys.<digest>.md",
        "channel": "--system-prompt-file",
        "composed": "Base instructions.\n\nMore instructions.\n",
        "reminder": "<system_reminder>\n<model and environment>\n</system_reminder>",
        "reminder_channel": "--append-system-prompt",
        "reminder_delivered": true,
        "sources": [
          {
            "bytes": 18,
            "path": "<home>/rimz-home/agents/claude.md"
          },
          {
            "bytes": 18,
            "path": "<home>/rimz-home/agents/writer.md"
          }
        ]
      },
      "sandbox": null,
      "shell": "<shell>",
      "skills": {
        "applied": false,
        "callable": [],
        "hidden": [
          "rimz-lsp",
          "rimz-shell",
          "rimz-watch",
          "rimz-subagents",
          "rimz-agents",
          "rimz-teams",
          "rimz-workflow",
          "rimz-loop",
          "rimz-message",
          "rimz-ask",
          "rimz-control",
          "rimz-notes"
        ],
        "host": {
          "Applied": {
            "effect": "user-only",
            "flag": "--settings skillOverrides",
            "listed": [],
            "unlisted": []
          }
        }
      },
      "target": "worker",
      "tier": null
    }
    "#
    );

    let human = env
        .rimz()
        .args(["agents", "explain", "worker", "--tier", "senior"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human
            .lines()
            .any(|line| line.trim_start().starts_with("harness:") && line.contains("claude")),
        "expected Plan harness row in human explain output:\n{human}"
    );
    assert!(
        !human
            .lines()
            .any(|line| line.trim_start().starts_with("provider:")),
        "human explain Plan must not print legacy provider: row:\n{human}"
    );
    assert!(
        human
            .lines()
            .any(|line| line.trim_start().starts_with("provider argv:")),
        "human explain Command must keep provider argv: row:\n{human}"
    );
    assert!(
        human
            .lines()
            .any(|line| line.trim_start().starts_with("tier:")
                && line.contains("senior")
                && line.contains("opus"))
    );

    let prompt = env
        .rimz()
        .args(["agents", "explain", "worker", "--prompt"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        prompt,
        format!("Base instructions.\n\nMore instructions.\n\n\n{reminder}").as_bytes()
    );

    let overridden = env
        .rimz()
        .args([
            "agents", "explain", "worker", "--json", "--model", "opus", "--yolo", "--", "--foo",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let overridden: serde_json::Value = serde_json::from_slice(&overridden).unwrap();
    assert_eq!(
        overridden["overrides"],
        serde_json::json!(["--model opus", "--yolo", "-- --foo"])
    );
    assert_eq!(overridden["model"], "opus");
    assert!(overridden.get("tier").is_none());
    assert_eq!(overridden["mode"], "yolo");
    let argv = overridden["provider_argv"].as_array().unwrap();
    assert!(
        argv.windows(2)
            .any(|pair| pair[0] == "--model" && pair[1] == "opus")
    );
    assert_eq!(
        argv.iter()
            .filter(|arg| *arg == "--dangerously-skip-permissions")
            .count(),
        1
    );
    assert!(argv.iter().any(|arg| arg == "--foo"));
    assert_eq!(overridden["fast"], serde_json::Value::Null);
    let fast = env
        .rimz()
        .args(["agents", "explain", "worker", "--json", "--fast"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let fast: serde_json::Value = serde_json::from_slice(&fast).unwrap();
    assert_eq!(fast["overrides"], serde_json::json!(["--fast"]));
    assert_eq!(fast["fast"], true);
    let argv = fast["provider_argv"].as_array().unwrap();
    let settings: Vec<_> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| pair[1].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(settings.len(), 1, "{argv:?}");
    let settings: serde_json::Value = serde_json::from_str(&settings[0]).unwrap();
    assert_eq!(settings["fastMode"], true, "{settings}");
    let human = env
        .rimz()
        .args(["agents", "explain", "worker", "--fast"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human
            .lines()
            .any(|line| line.trim_start().starts_with("fast:") && line.trim_end().ends_with(" on")),
        "{human}"
    );
    let codex = env
        .rimz()
        .args(["agents", "explain", "codex", "--json", "--fast"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let codex: serde_json::Value = serde_json::from_slice(&codex).unwrap();
    let argv: Vec<_> = codex["provider_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(
        argv.windows(4)
            .any(|window| window == ["-c", "service_tier=fast", "-c", "features.fast_mode=true"]),
        "{argv:?}"
    );
    let off = env
        .rimz()
        .args(["agents", "explain", "codex", "--json", "--no-fast"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let off: serde_json::Value = serde_json::from_slice(&off).unwrap();
    assert_eq!(off["overrides"], serde_json::json!(["--no-fast"]));
    assert!(
        !off["provider_argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "service_tier=fast")
    );
    let team = env
        .rimz()
        .args(["agents", "explain", "duo.lead"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let team = String::from_utf8(team).unwrap();
    assert!(team.contains("duo.lead ← claude"), "{team}");
    assert!(!team.contains("duo.lead ← duo.lead"), "{team}");
    for (target, harness, model, kind, chain) in [
        (
            "worker",
            " pi ",
            Some("fable"),
            "pi",
            serde_json::json!(["worker", "writer", "built-in harness base pi"]),
        ),
        (
            "worker",
            " codex ",
            Some("astra"),
            "codex",
            serde_json::json!(["worker", "writer", "codex"]),
        ),
        (
            "codex",
            "claude",
            Some("sonnet"),
            "claude",
            serde_json::json!(["codex", "claude"]),
        ),
    ] {
        let mut command = env.rimz();
        command.args(["agents", "explain", target, "--harness", harness]);
        if let Some(model) = model {
            command.args(["--model", model]);
        }
        let output = command
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(report["kind"], kind);
        assert_eq!(report["profile"]["chain"], chain);
        assert!(
            report.get("tier").is_none(),
            "a concrete harness pin does not route"
        );
    }
    env.rimz()
        .args(["agents", "explain", "worker", "--harness", "codex"])
        .assert()
        .failure()
        .stderr(
            contains("Agent profile `worker` runs `fable`, a Claude model")
                .and(contains("`--harness` alone does not change the model")),
        );
    let settings_body = r#"{"env":{"ANTHROPIC_API_KEY":"sk-secret-123"}}"#;
    let settings = env.home_root.join("settings.json");
    std::fs::write(&settings, settings_body).unwrap();
    for value in [settings.to_str().unwrap(), settings_body] {
        for json in [false, true] {
            let mut command = env.rimz();
            command.args(["agents", "explain", "worker"]);
            if json {
                command.arg("--json");
            }
            let output = command
                .args(["--", "--settings", value])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            assert!(!String::from_utf8_lossy(&output).contains("sk-secret-123"));
            if json {
                let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
                let argv = report["provider_argv"].as_array().unwrap();
                let index = argv.iter().position(|arg| arg == "--settings").unwrap();
                let path = std::path::Path::new(argv[index + 1].as_str().unwrap());
                assert_eq!(path.parent(), Some(runtime.prompt_dir().as_path()));
                assert!(!path.exists());
            }
        }
    }
    assert!(
        !state.root.exists(),
        "explain created room state or launch events"
    );
    assert!(!state.tmp_dir.exists(), "explain created room tmp");
    assert!(
        !runtime.prompt_dir().exists(),
        "explain created prompt artifacts"
    );
}

#[test]
fn explain_plans_minimax_on_home_pack_and_built_in_bases() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for base in ["home", "pack", "built-in"] {
        let env = Env::new();
        assert!(init_launch_repo(&env.project_root));
        std::fs::create_dir_all(env.rimz_home()).expect("mkdir config");
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = \"host\"\n",
        )
        .expect("write config");
        let kind_base = "---\ndescription: MiniMax base\n---\nYou are a MiniMax agent.\n";
        let agents = env.agents_home().join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        match base {
            "home" => std::fs::write(agents.join("minimax.md"), kind_base).unwrap(),
            "pack" => {
                let source = env.home_root.join("source");
                std::fs::create_dir_all(source.join("crew/agents")).unwrap();
                std::fs::write(
                    source.join("rimz-packs.toml"),
                    "[[pack]]\nname = 'crew'\ndescription = 'The crew'\npath = 'crew'\n",
                )
                .unwrap();
                std::fs::write(source.join("crew/agents/minimax.md"), kind_base).unwrap();
                rimz::packs::install(&env.agents_home(), &source).unwrap();
            }
            _ => {}
        }
        std::fs::write(
            agents.join("mm.md"),
            "---\ndescription: Careful\nharness: minimax\n---\nDo careful work.\n",
        )
        .unwrap();
        std::fs::write(
            agents.join("mmbare.md"),
            "---\ndescription: Bare\nharness: minimax\n---\n",
        )
        .unwrap();
        for target in ["mm", "mmbare", "minimax"] {
            let output = env
                .rimz()
                .args(["agents", "explain", target, "--json"])
                .output()
                .unwrap();
            let outcome = if output.status.success() {
                let report: serde_json::Value =
                    serde_json::from_slice(&output.stdout).expect("explain JSON");
                let reminder = report["prompt"]["reminder"].as_str().unwrap();
                let argv: Vec<_> = report["provider_argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap())
                    .collect();
                let slots: Vec<_> = argv
                    .iter()
                    .enumerate()
                    .filter(|(_, arg)| arg.starts_with("--append-system-prompt"))
                    .map(|(index, arg)| {
                        let value = argv
                            .get(index + 1)
                            .map(|value| value.replace(reminder, "<reminder>"));
                        (arg.to_string(), value)
                    })
                    .collect();
                Ok(slots)
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            };
            actual.push((base, target, outcome));
            let composed = match (base, target) {
                ("built-in", "mm") => Some("Do careful work.\n"),
                ("built-in", _) => None,
                (_, "mm") => Some("You are a MiniMax agent.\n\nDo careful work.\n"),
                _ => Some("You are a MiniMax agent."),
            };
            let value = composed.map_or("<reminder>".to_owned(), |composed| {
                format!("{composed}\n\n<reminder>")
            });
            expected.push((
                base,
                target,
                Ok(vec![("--append-system-prompt".to_owned(), Some(value))]),
            ));
        }
        assert!(
            !env.runtime_paths().prompt_dir().exists(),
            "{base}: explain created prompt artifacts"
        );
    }
    assert_eq!(actual, expected);
}

#[cfg(unix)]
#[test]
fn explain_redacts_trusted_project_env_in_json_and_human_output() {
    let env = Env::new();
    let secret = "explain-credential-not-for-output";
    env.write_config(
        &env.project_root,
        &format!("[[agents]]\nname = \"claude\"\nenv = {{ RIMZ_TEST_CREDENTIAL = {secret:?} }}\n"),
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    for json in [true, false] {
        let mut command = env.rimz();
        command.args(["agents", "explain", "claude"]);
        if json {
            command.arg("--json");
        }
        let output = command.assert().success().get_output().clone();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains(secret), "credential leaked on stdout");
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains(secret),
            "credential leaked on stderr"
        );
        assert!(stdout.contains("RIMZ_TEST_CREDENTIAL"));
        assert!(stdout.contains("<redacted>"));
        if json {
            let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(report["env"]["RIMZ_TEST_CREDENTIAL"], "<redacted>");
            assert_eq!(
                report["redacted_keys"],
                serde_json::json!(["RIMZ_TEST_CREDENTIAL"])
            );
            assert!(
                report["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg == "RIMZ_TEST_CREDENTIAL=<redacted>")
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn explain_redacts_definition_env_shows_marker_nested_unsets_and_final_kind_base() {
    let env = Env::new();
    let project_secret = "proj-secret-never-shown";
    let base_secret = "base-secret-never-shown";
    let profile_secret = "profile-secret-never-shown";
    let codex_secret = "codex-base-secret-never-shown";
    env.write_config(
        &env.project_root,
        &format!(
            "[[agents]]\nname = \"claude\"\nenv = {{ PROJECT_ONLY = {project_secret:?}, SHARED = \"from-project\" }}\n"
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        &format!(
            "description: Claude base\ntools: [Read, Skill]\nenv:\n  CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG: 1\n  \
             BASE_SECRET: {base_secret:?}\n  SHARED: from-base"
        ),
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "codex",
        &format!(
            "description: Codex base\ntools: [Read, Skill]\nenv:\n  CODEX_BASE_SECRET: {codex_secret:?}"
        ),
        "Codex base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        &format!(
            "description: Worker\nharness: claude\nmodel: opus\nenv:\n  \
             PROFILE_SECRET: {profile_secret:?}\n  SHARED: from-profile"
        ),
        "Worker.",
    );

    for json in [true, false] {
        let mut command = env.rimz();
        command.args(["agents", "explain", "worker"]);
        if json {
            command.arg("--json");
        }
        let output = command.assert().success().get_output().clone();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        for secret in [project_secret, base_secret, profile_secret] {
            assert!(!stdout.contains(secret), "leaked {secret} on stdout");
            assert!(!stderr.contains(secret), "leaked {secret} on stderr");
        }
        assert!(stdout.contains("RIMZ_DEFINITION_ENV_KEYS"));
        assert!(stdout.contains("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"));
        assert!(stdout.contains("PROFILE_SECRET"));
        if json {
            let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
            for key in [
                "PROJECT_ONLY",
                "BASE_SECRET",
                "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG",
                "PROFILE_SECRET",
                "SHARED",
            ] {
                assert_eq!(report["env"][key], "<redacted>", "key {key}: {report}");
            }
            assert_eq!(
                report["env"]["RIMZ_DEFINITION_ENV_KEYS"],
                "BASE_SECRET CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG PROFILE_SECRET SHARED"
            );
            let redacted: Vec<&str> = report["redacted_keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            for key in [
                "PROJECT_ONLY",
                "BASE_SECRET",
                "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG",
                "PROFILE_SECRET",
                "SHARED",
            ] {
                assert!(redacted.contains(&key), "missing {key} in {redacted:?}");
            }
            assert!(!redacted.contains(&"RIMZ_DEFINITION_ENV_KEYS"));
        }
    }

    // Moving `worker` onto codex swaps the base env to codex and drops Claude's base env.
    let cross = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--harness",
            "codex",
            "--model",
            "gpt-5",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let cross_stdout = String::from_utf8(cross.stdout).unwrap();
    assert!(!cross_stdout.contains(codex_secret));
    assert!(!cross_stdout.contains(profile_secret));
    let cross_report: serde_json::Value = serde_json::from_str(&cross_stdout).unwrap();
    assert_eq!(cross_report["env"]["CODEX_BASE_SECRET"], "<redacted>");
    assert_eq!(cross_report["env"]["PROFILE_SECRET"], "<redacted>");
    assert!(
        cross_report["env"]
            .get("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG")
            .is_none()
    );
    assert_eq!(
        cross_report["env"]["RIMZ_DEFINITION_ENV_KEYS"],
        "CODEX_BASE_SECRET PROFILE_SECRET SHARED"
    );

    // Nested explain with parent RIMZ_DEFINITION_ENV_KEYS shows unsets for keys child does not set.
    let nested = env
        .rimz()
        .args(["agents", "explain", "codex", "--json"])
        .env("RIMZ_DEFINITION_ENV_KEYS", "PARENT_ONLY CODEX_BASE_SECRET")
        .env("PARENT_ONLY", "parent-leak")
        .env("CODEX_BASE_SECRET", "parent-leak")
        .assert()
        .success()
        .get_output()
        .clone();
    let nested_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8(nested.stdout).unwrap()).unwrap();
    let unset: Vec<&str> = nested_report["unset"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(unset.contains(&"PARENT_ONLY"), "unset: {unset:?}");
    assert!(!unset.contains(&"CODEX_BASE_SECRET"), "unset: {unset:?}");
}

#[cfg(unix)]
#[test]
fn exec_applies_definition_env_follows_edits_and_drops_parent_keys_in_nested_exec() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"claude\"\nenv = { SHARED = \"from-project\", PROJECT_ONLY = \"from-project\" }\n",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read, Skill]\nenv:\n  CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG: 1\n  SHARED: from-base",
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\nenv:\n  SHARED: from-profile\n  PROFILE_KEY: v1",
        "Worker.",
    );

    let mut request = fresh_exec("claude", None);
    request.identity.params.profile = Some("worker".into());
    request.identity.params.isolation = Some(rimz::config::Isolation::Host);

    let claude_shim = write_env_dump_shim(&env, "claude");
    let dump1 = env.home_root.join("def-env-1.env");
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&claude_shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump1)
        .assert_success_within_timeout("first exec with definition env");
    let dumped1 = std::fs::read_to_string(&dump1).unwrap();
    for expected in [
        "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1",
        "SHARED=from-profile",
        "PROFILE_KEY=v1",
        "PROJECT_ONLY=from-project",
        "RIMZ_DEFINITION_ENV_KEYS=CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG PROFILE_KEY SHARED",
    ] {
        assert!(
            dumped1.lines().any(|line| line == expected),
            "missing {expected} in:\n{dumped1}"
        );
    }

    // Editing the definition updates the env on relaunch with the exact same request JSON.
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\nenv:\n  SHARED: from-profile\n  PROFILE_KEY: v2",
        "Worker.",
    );
    let dump2 = env.home_root.join("def-env-2.env");
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&claude_shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump2)
        .assert_success_within_timeout("relaunch follows edited definition env");
    let dumped2 = std::fs::read_to_string(&dump2).unwrap();
    assert!(
        dumped2.lines().any(|line| line == "PROFILE_KEY=v2"),
        "expected updated PROFILE_KEY=v2 in:\n{dumped2}"
    );

    // Nested exec for codex (no codex base env) inheriting parent's definition env drops both
    // the parent's keys and RIMZ_DEFINITION_ENV_KEYS.
    let mut nested_req = fresh_exec("codex", None);
    nested_req.identity.params.isolation = Some(rimz::config::Isolation::Host);
    let codex_shim = write_env_dump_shim(&env, "codex");
    let dump3 = env.home_root.join("def-env-nested.env");
    env.rimz()
        .args(exec_args(&env, &nested_req))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&codex_shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump3)
        .env(
            "RIMZ_DEFINITION_ENV_KEYS",
            "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG PROFILE_KEY SHARED",
        )
        .env("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1")
        .env("PROFILE_KEY", "v2")
        .env("SHARED", "from-profile")
        .assert_success_within_timeout("nested exec unsets parent definition env");
    let dumped3 = std::fs::read_to_string(&dump3).unwrap();
    for forbidden in [
        "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=",
        "PROFILE_KEY=",
        "SHARED=",
        "RIMZ_DEFINITION_ENV_KEYS=",
    ] {
        assert!(
            !dumped3.lines().any(|line| line.starts_with(forbidden)),
            "nested child leaked {forbidden} in:\n{dumped3}"
        );
    }
}

#[cfg(unix)]
#[test]
fn nested_qwen_exec_drops_parent_definition_blocker_key_before_launch_blocker() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut request = fresh_exec("qwen", None);
    request.identity.params.isolation = Some(rimz::config::Isolation::Host);
    let qwen_shim = write_env_dump_shim(&env, "qwen");

    // Control: a real ambient QWEN_CODE_SIMPLE=1 without the parent marker still triggers
    // Qwen's hook_blocker in `rimz agents exec`.
    let blocked = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&qwen_shim))
        .env("QWEN_CODE_SIMPLE", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let blocked_stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        blocked_stderr.contains("QWEN_CODE_SIMPLE"),
        "expected Qwen hook_blocker refusal for ambient QWEN_CODE_SIMPLE, got:\n{blocked_stderr}"
    );

    // Nested exec: when QWEN_CODE_SIMPLE comes from an inherited parent definition env
    // (`RIMZ_DEFINITION_ENV_KEYS`), `exec` unsets it before `adapter.launch_blocker` runs and
    // before spawning Qwen.
    let dump = env.home_root.join("qwen-nested.env");
    env.rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&qwen_shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .env("RIMZ_DEFINITION_ENV_KEYS", "QWEN_CODE_SIMPLE")
        .env("QWEN_CODE_SIMPLE", "1")
        .assert_success_within_timeout("nested qwen exec drops parent blocker key");
    let dumped = std::fs::read_to_string(&dump).unwrap();
    for forbidden in ["QWEN_CODE_SIMPLE=", "RIMZ_DEFINITION_ENV_KEYS="] {
        assert!(
            !dumped.lines().any(|line| line.starts_with(forbidden)),
            "nested qwen child leaked {forbidden} in:\n{dumped}"
        );
    }
}

#[cfg(unix)]
#[test]
fn explain_seat_replays_current_profile_without_writes_and_refuses_overrides() {
    for stamped in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let provider_home = env.home_root.join(".claude");
        std::fs::create_dir_all(provider_home.join("projects"))
            .expect("empty conversation catalog");
        let config_dir = env.rimz_home();
        std::fs::create_dir_all(&config_dir).expect("mkdir config");
        std::fs::write(
            config_dir.join("config.toml"),
            "[agents]\nisolation = \"host\"\n",
        )
        .expect("write current profile");
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\nmodel: opus\ntools: []",
            "",
        );
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id,
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from("missing-conversation"),
                    launch_id: Some(AgentSessionId::from("launch_explain_worker")),
                    agent_name: "worker".to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".to_owned()),
                        model: Some("fable".to_owned()),
                        tier: stamped.then(|| {
                            Box::new(rimz::agents::TierStamp {
                                tier: rimz::config::tiers::ModelTier::Senior,
                                model: "claude-fable-5-1".to_owned(),
                                used_tier: Some(rimz::config::tiers::ModelTier::Principal),
                                unbuildable: Vec::new(),
                                skipped: vec![rimz::agents::TierSkip {
                                    model: "astra".to_owned(),
                                    reason: rimz::agents::TierSkipReason::LoggedOut,
                                }],
                            })
                        }),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed durable seat");
        let before = serde_json::to_value(store.read_events().unwrap()).unwrap();
        let output = env
            .rimz()
            .env("CLAUDE_CONFIG_DIR", &provider_home)
            .args(["agents", "explain", "@worker", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(report["action"], "launch");
        assert_eq!(report["action_note"], "no recorded conversation");
        assert_eq!(report["name"], "worker");
        assert_eq!(report["launch_id"], "launch_explain_worker");
        let expected_model = if stamped { "claude-fable-5-1" } else { "opus" };
        assert_eq!(report["model"], expected_model);
        if stamped {
            assert_eq!(report["tier"], "senior");
            assert_eq!(report["tier_skipped"][0]["reason"], "logged_out");
        }
        assert_eq!(report["isolation_source"], "recorded --isolation");
        // The seat has no launch record, so its effort comes from the current chain.
        assert_eq!(report["effort_source"], "built-in default", "{report}");
        assert_eq!(report["env"]["RIMZ_AGENT_NAME"], "worker");
        assert!(
            report["provider_argv"]
                .as_array()
                .unwrap()
                .windows(2)
                .any(|pair| pair[0] == "--model" && pair[1] == expected_model)
        );
        for overrides in [
            &["--model", "fable"][..],
            &["--yolo"],
            &["--budget", "1"],
            &["--", "--foo"],
        ] {
            env.rimz()
                .args(["agents", "explain", "@worker"])
                .args(overrides)
                .assert()
                .failure()
                .stderr(contains("overrides apply to profile plans"));
        }
        assert_eq!(
            serde_json::to_value(store.read_events().unwrap()).unwrap(),
            before
        );
        assert!(!env.runtime_paths().prompt_dir().exists());
    }
}

/// A seat still on its provisional launch id has no session to resume yet, which explain says
/// rather than blaming the provider's resume support.
#[cfg(unix)]
#[test]
fn explain_seat_names_an_unrecorded_session_only_for_a_kind_that_resumes() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).expect("mkdir config");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("write machine config");
    // The scaffolded plugin manifest leaves `launch.resume` commented out.
    env.rimz()
        .args(["agents", "register", "plainbot"])
        .assert()
        .success();
    let workspace = env.resolve_workspace(&env.project_root);
    for (name, kind, note) in [
        ("lazy", "claude", "no session recorded yet"),
        ("plain", "plainbot", "no resume support"),
    ] {
        let launch_id = AgentSessionId::from(format!("launch_explain_{name}"));
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: launch_id.clone(),
                    launch_id: Some(launch_id),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed provisional seat");
        let output = env
            .rimz()
            .args(["agents", "explain", &format!("@{name}"), "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(report["action"], "launch", "{report}");
        assert_eq!(report["action_note"], note, "{report}");
    }
}

#[cfg(unix)]
#[test]
fn explain_seat_credits_the_record_only_with_what_it_holds() {
    let env = Env::new();
    env.record(&env.project_root);
    let provider_home = env.home_root.join(".claude");
    std::fs::create_dir_all(provider_home.join("projects")).expect("empty conversation catalog");
    std::fs::create_dir_all(env.rimz_home()).expect("mkdir config");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("write machine config");
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ncode-mode: on\nauto-compact: 300k",
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("missing-conversation"),
                launch_id: Some(AgentSessionId::from("launch_explain_recorded")),
                agent_name: "worker".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("worker".to_owned()),
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        model: Some("opus".to_owned()),
                        effort: Some("low".to_owned()),
                        fast: Some(true),
                        ..Default::default()
                    })),
                    isolation: Some(rimz::config::Isolation::Host),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed durable seat");
    let output = env
        .rimz()
        .env("CLAUDE_CONFIG_DIR", &provider_home)
        .args(["agents", "explain", "@worker", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let source = |key: &str| (report[key].clone(), report[format!("{key}_source")].clone());
    let recorded = serde_json::json!("recorded");
    assert_eq!(
        source("effort"),
        (serde_json::json!("low"), recorded.clone())
    );
    assert_eq!(source("fast"), (serde_json::json!(true), recorded));
    assert_eq!(
        source("code_mode"),
        (
            serde_json::json!(true),
            serde_json::json!("harness base claude")
        ),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn explain_seat_marks_recorded_code_mode_as_recorded() {
    let env = Env::new();
    env.record(&env.project_root);
    let provider_home = env.home_root.join(".claude");
    std::fs::create_dir_all(provider_home.join("projects")).expect("empty conversation catalog");
    std::fs::create_dir_all(env.rimz_home()).expect("mkdir config");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("write machine config");
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ncode-mode: on",
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    for (name, profile, code_mode) in [
        ("worker", "worker", false),
        ("retired", "missing-profile", true),
    ] {
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(format!("session-{name}")),
                    launch_id: Some(AgentSessionId::from(format!("launch-{name}"))),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some(profile.to_owned()),
                        record: Some(Box::new(rimz::agents::LaunchRecord {
                            code_mode: Some(code_mode),
                            ..Default::default()
                        })),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed durable seat");
    }
    let explain = |handle: &str| {
        let output = env
            .rimz()
            .env("CLAUDE_CONFIG_DIR", &provider_home)
            .args(["agents", "explain", handle, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
        (
            report["code_mode"].clone(),
            report["code_mode_source"].clone(),
        )
    };
    assert_eq!(
        (explain("@worker"), explain("@retired")),
        (
            (serde_json::json!(false), serde_json::json!("recorded")),
            (serde_json::json!(true), serde_json::json!("recorded")),
        )
    );
}

#[cfg(unix)]
#[test]
fn explain_seat_replays_the_team_prompt_layer() {
    let env = Env::new();
    env.record(&env.project_root);
    let provider_home = env.home_root.join(".claude");
    std::fs::create_dir_all(provider_home.join("projects")).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Profile instructions.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: lead\nleader: lead\nstages: [Build, Reflect]\nconsensus: [reflect]\n\
         roles:\n  - {role: lead, profile: worker, owns: [Build, Reflect]}",
        "Team instructions.",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "missing-conversation".into(),
                launch_id: Some("launch_explain_team".into()),
                agent_name: "lead".into(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("forge.lead".into()),
                    team: Some("forge".into()),
                    role: Some("lead".into()),
                    isolation: Some(rimz::config::Isolation::Host),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let before = serde_json::to_value(store.read_events().unwrap()).unwrap();
    let output = env
        .rimz()
        .env("CLAUDE_CONFIG_DIR", &provider_home)
        .args(["agents", "explain", "@lead", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let composed = report["prompt"]["composed"].as_str().unwrap();
    assert!(
        composed.starts_with("claude base.\n\nProfile instructions."),
        "{composed}"
    );
    let sources = report["prompt"]["sources"].as_array().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|source| source["builtin"].as_str())
            .collect::<Vec<_>>(),
        [
            None,
            None,
            Some("team consensus"),
            Some("consensus piece reflect"),
            None
        ]
    );
    let role = composed.find("Profile instructions.").unwrap();
    let consensus = composed.find("# Team consensus").unwrap();
    let piece = composed.find("### Reflection").unwrap();
    let team = composed.find("Team instructions.").unwrap();
    assert!(
        role < consensus && consensus < piece && piece < team,
        "{composed}"
    );
    assert_eq!(
        serde_json::to_value(store.read_events().unwrap()).unwrap(),
        before
    );
    assert!(!env.runtime_paths().prompt_dir().exists());
}

#[cfg(unix)]
#[test]
fn explain_child_replays_its_subagent_profile_and_child_treatment() {
    let env = Env::new();
    env.record(&env.project_root);
    let provider_home = env.home_root.join(".claude");
    std::fs::create_dir_all(provider_home.join("projects")).unwrap();
    let skill = provider_home.join("skills/rimz-watch");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: rimz-watch\ndescription: Wait for a command\n---\nWait.\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "subagents",
        "researcher",
        "description: Research\nharness: claude\nskills: [rimz-watch]\ntools: [Read, Skill]",
        "Research the assigned task.",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("missing-conversation"),
                launch_id: Some(AgentSessionId::from("launch_explain_child")),
                agent_name: "child".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("researcher".to_owned()),
                    parent_agent_id: Some("parent".into()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    isolation: Some(rimz::config::Isolation::Host),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let output = env
        .rimz()
        .env("CLAUDE_CONFIG_DIR", &provider_home)
        .args(["agents", "explain", "@child", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let reminder = report["prompt"]["reminder"].as_str().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (
            stderr.contains("showing bare"),
            report["profile"]["chain"].clone(),
            report["skills"]["callable"].clone(),
            report["skills"]["hidden"].clone(),
            report["grant"]["subagents"].clone(),
            reminder.contains("You are a subagent"),
            reminder.contains("- `researcher`: Research"),
            reminder.contains("### Team"),
        ),
        (
            false,
            serde_json::json!(["researcher", "claude"]),
            serde_json::json!([]),
            serde_json::json!([
                "rimz-lsp",
                "rimz-shell",
                "rimz-watch",
                "rimz-workflow",
                "rimz-message",
                "rimz-control",
                "rimz-notes"
            ]),
            serde_json::json!([]),
            true,
            false,
            false,
        ),
        "{stderr}\n{reminder}"
    );
}

#[test]
fn explain_reports_one_chain_for_subagent_flags_model_routing_and_recorded_handles() {
    let env = Env::new();
    env.record(&env.project_root);
    let plugin = env.home_root.join(".gemini/config/plugins/rimz");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"rimz","author":"RimZ"}"#,
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (namespace, name, front, body) in [
        (
            "agents",
            "antigravity",
            "description: Antigravity base\nmodel-reminder: true\ntools: [Read]",
            "Antigravity house.",
        ),
        (
            "agents",
            "codex",
            "description: Codex base\nmodel-reminder: true\ntools: [Read]",
            "Codex house.",
        ),
        (
            "agents",
            "astra",
            "description: Astra\nharness: codex\nmodel: astra\nmodel-reminder: false\nsubagents: [advisor]",
            "Astra craft.",
        ),
        (
            "agents",
            "reviewer",
            "description: Reviewer\nharness: antigravity",
            "Reviewer craft.",
        ),
        (
            "subagents",
            "advisor",
            "description: Advisor\nharness: antigravity\nmodel: neon\neffort: high",
            "Advisor craft.",
        ),
        (
            "subagents",
            "finder",
            "description: Finder\nharness: codex\nmodel: astra\neffort: low",
            "Finder craft.",
        ),
    ] {
        crate::common::write_definition(&env, namespace, name, front, body);
    }

    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("child-under-astra"),
                launch_id: Some(AgentSessionId::from("launch_child_under_astra")),
                agent_name: "child-astra".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("advisor".to_owned()),
                    profile_scope: Some(rimz::config::effective::ProfileScope::Subagents),
                    parent_agent_id: Some("parent".into()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("codex")),
                    launch_depth: Some(1),
                    isolation: Some(rimz::config::Isolation::Host),
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        agent: Some("astra".to_owned()),
                        model: Some("astra".to_owned()),
                        effort: Some("high".to_owned()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("direct-under-astra"),
                launch_id: Some(AgentSessionId::from("launch_direct_under_astra")),
                agent_name: "direct-astra".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("reviewer".to_owned()),
                    isolation: Some(rimz::config::Isolation::Host),
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        agent: Some("astra".to_owned()),
                        model: Some("astra".to_owned()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    let explain = |args: &[&str]| {
        let mut cmd = env.rimz();
        cmd.args(["agents", "explain"]);
        cmd.args(args);
        cmd.arg("--json");
        let output = cmd.assert().success().get_output().clone();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        (report, stderr)
    };

    let (sub_flag, sub_flag_err) = explain(&[
        "advisor",
        "--subagent-profile",
        "--harness",
        "codex",
        "--model",
        "astra",
    ]);
    let (finder_model, _) = explain(&["finder", "--subagent-profile", "--model", "neon"]);
    let (child_handle, child_err) = explain(&["@child-astra"]);
    let (direct_handle, direct_err) = explain(&["@direct-astra"]);

    let has_model_reminder = |report: &serde_json::Value| {
        report["prompt"]["reminder"]
            .as_str()
            .unwrap_or_default()
            .contains("running on")
    };
    assert_eq!(
        serde_json::json!({
            "sub_flag_kind": sub_flag["kind"],
            "sub_flag_chain": sub_flag["profile"]["chain"],
            "sub_flag_subagents": sub_flag["grant"]["subagents"],
            "sub_flag_model_reminder": has_model_reminder(&sub_flag),
            "finder_kind": finder_model["kind"],
            "finder_chain": finder_model["profile"]["chain"],
            "child_degraded": child_err.contains("showing bare"),
            "child_kind": child_handle["kind"],
            "child_chain": child_handle["profile"]["chain"],
            "direct_degraded": direct_err.contains("showing bare"),
            "direct_kind": direct_handle["kind"],
            "direct_chain": direct_handle["profile"]["chain"],
            "direct_subagents": direct_handle["grant"]["subagents"],
            "direct_model_reminder": has_model_reminder(&direct_handle),
        }),
        serde_json::json!({
            "sub_flag_kind": "codex",
            "sub_flag_chain": ["advisor", "codex"],
            "sub_flag_subagents": null,
            "sub_flag_model_reminder": true,
            "finder_kind": "antigravity",
            "finder_chain": ["finder", "antigravity"],
            "child_degraded": false,
            "child_kind": "codex",
            "child_chain": ["advisor", "codex"],
            "direct_degraded": false,
            "direct_kind": "codex",
            "direct_chain": ["reviewer", "codex"],
            "direct_subagents": null,
            "direct_model_reminder": true,
        }),
        "sub_flag_err={sub_flag_err}\nchild_err={child_err}\ndirect_err={direct_err}"
    );
}

#[cfg(unix)]
#[test]
fn subagents_prepare_checks_only_the_launched_spec_and_follows_caller_kind_base() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (namespace, name, front, body) in [
        (
            "agents",
            "antigravity",
            "description: Antigravity base\ntools: [Read]",
            "Antigravity.",
        ),
        (
            "agents",
            "codex",
            "description: Codex base\ntools: [Read]\nsubagents: [advisor]",
            "Codex.",
        ),
        (
            "agents",
            "astra",
            "description: Astra\nharness: codex\nsubagents: [other]",
            "Astra.",
        ),
        (
            "agents",
            "reviewer",
            "description: Reviewer\nharness: antigravity",
            "Reviewer.",
        ),
        (
            "subagents",
            "advisor",
            "description: Advisor\nharness: antigravity",
            "Advisor.",
        ),
        (
            "subagents",
            "other",
            "description: Other\nharness: codex",
            "Other.",
        ),
    ] {
        crate::common::write_definition(&env, namespace, name, front, body);
    }
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("caller-under-astra"),
                launch_id: Some(AgentSessionId::from("launch_caller_under_astra")),
                agent_name: "caller".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("reviewer".to_owned()),
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        agent: Some("astra".to_owned()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    let caller_env = [
        (rimz::harness::launch::ENV_AGENT_KIND, "codex"),
        (
            rimz::harness::launch::ENV_AGENT_ID,
            "launch_caller_under_astra",
        ),
    ];

    // `rimz subagents profiles --json` follows the caller's `[profile, actual harness base]`
    // (`[reviewer, codex]`), ignoring any legacy recorded `agent: astra`.
    let mut profiles_cmd = live_rimz(&env);
    profiles_cmd.args(["subagents", "profiles", "--json"]);
    for (k, v) in caller_env {
        profiles_cmd.env(k, v);
    }
    let profiles_out = profiles_cmd.assert().success().get_output().stdout.clone();
    let listed: serde_json::Value = serde_json::from_slice(&profiles_out).unwrap();
    let names: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!(names, vec!["advisor"], "listed={listed}");

    // Through `supervised::prepare`: L listed (`advisor`) with `--harness codex` passes the
    // allowlist.
    let mut allowed_cmd = live_rimz(&env);
    allowed_cmd.args(["subagents", "advisor", "--harness", "codex", "Check."]);
    for (k, v) in caller_env {
        allowed_cmd.env(k, v);
    }
    let allowed_out = allowed_cmd.output().unwrap();
    let allowed_stderr = String::from_utf8_lossy(&allowed_out.stderr);
    assert!(
        !allowed_stderr.contains("may only launch subagent profiles"),
        "listed spec with --harness must not be refused by allowlist: {allowed_stderr}"
    );

    // Through `supervised::prepare`: L unlisted (`other`) is refused even with `--harness claude`.
    let mut refused_cmd = live_rimz(&env);
    refused_cmd.args(["subagents", "other", "--harness", "claude", "Check."]);
    for (k, v) in caller_env {
        refused_cmd.env(k, v);
    }
    let refused_out = refused_cmd.output().unwrap();
    let refused_stderr = String::from_utf8_lossy(&refused_out.stderr);
    assert!(
        !refused_out.status.success()
            && refused_stderr.contains("may only launch subagent profiles [advisor]"),
        "unlisted spec must be refused by allowlist: status={} stderr={refused_stderr}",
        refused_out.status
    );
}

#[cfg(unix)]
#[test]
fn bare_harness_parent_explain_and_supervised_prepare_share_harness_base_subagent_allowlist() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (namespace, name, front, body) in [
        (
            "agents",
            "claude",
            "description: Claude base\ntools: [Read]\nsubagents: [scout]",
            "Claude base.",
        ),
        (
            "subagents",
            "scout",
            "description: Scout\nharness: claude\ntools: [Read]",
            "Scout.",
        ),
        (
            "subagents",
            "other",
            "description: Other\nharness: claude\ntools: [Read]",
            "Other.",
        ),
    ] {
        crate::common::write_definition(&env, namespace, name, front, body);
    }

    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let parent_launch_id = AgentSessionId::from("launch_bare_parent");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("bare-parent-session"),
                launch_id: Some(parent_launch_id.clone()),
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_2",
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    // Explain preview for the recorded bare-harness parent (`profile: None`) reads the
    // harness base's `subagents: [scout]` allowlist in both JSON and text output.
    let json_out = env
        .rimz()
        .args(["agents", "explain", "@parent", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    assert!(
        report["profile"].is_null(),
        "bare harness parent must have null profile: {report}"
    );
    assert_eq!(report["kind"], "claude");
    assert_eq!(report["grant"]["subagents"], serde_json::json!(["scout"]));

    let human_out = env
        .rimz()
        .args(["agents", "explain", "@parent"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human_out).unwrap();
    assert!(
        human
            .lines()
            .any(|line| line.trim_start().starts_with("harness:") && line.contains("claude")),
        "expected harness row in bare parent explain:\n{human}"
    );
    assert!(
        !human
            .lines()
            .any(|line| line.trim_start().starts_with("profile:")),
        "bare parent explain must omit profile row:\n{human}"
    );
    let grant_rows: Vec<String> = human
        .lines()
        .skip_while(|line| *line != "Grant")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(
        grant_rows.iter().any(|row| row == "subagents: scout"),
        "expected Grant subagents row naming scout: {grant_rows:?}\n{human}"
    );

    // Real `supervised::prepare` for the same bare-harness parent refuses unlisted `other`
    // before writing runs or invoking the mux, and admits and launches listed `scout`.
    let agent_bin = crate::common::write_failing_agent_shim(&env, "claude", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let trace = env.home_root.join("bare-parent-subagent.log");
    let presence = env.home_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").unwrap();
    crate::common::room::seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let make_subagent_cmd = |spec: &str| {
        let mut cmd = env.rimz();
        cmd.args(["--mux", "zellij", "subagents", spec, "Check."])
            .envs(rimz::workspace::pin_env(
                &env.workspace_id,
                &env.project_root,
            ))
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(
                rimz::harness::launch::ENV_AGENT_ID,
                parent_launch_id.as_str(),
            )
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env("ZELLIJ_PANE_ID", "2")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            );
        cmd
    };

    let refused = make_subagent_cmd("other").bounded_output().unwrap();
    let refused_stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success()
            && refused_stderr.contains(
                "launch refused: profile `claude` may only launch subagent profiles [scout]; \
                 `other` is not one of them. Pick an allowed profile or ask the user to widen \
                 the `subagents` list of profile `claude`."
            ),
        "unlisted spec must be refused by allowlist: status={} stderr={refused_stderr}",
        refused.status
    );
    assert!(
        rimz::harness::run::list(store.paths()).unwrap().is_empty(),
        "refused subagent must not write a run record"
    );
    assert!(!trace.exists(), "refused subagent must not invoke the mux");

    let binder = crate::common::room::bind_child_panes(&store, &trace, &workspace.session_name);
    let allowed = make_subagent_cmd("scout")
        .bounded_output()
        .expect("launch listed scout");
    assert!(
        allowed.status.success(),
        "listed scout must launch cleanly: status={} stderr={}",
        allowed.status,
        String::from_utf8_lossy(&allowed.stderr)
    );
    drop(binder);
    let petname = String::from_utf8_lossy(&allowed.stdout).trim().to_owned();
    assert!(
        !petname.is_empty(),
        "expected launched child petname on stdout"
    );
    assert_eq!(rimz::harness::run::list(store.paths()).unwrap().len(), 1);
    let trace_text = std::fs::read_to_string(&trace).unwrap();
    assert!(
        trace_text.contains("\tnew-pane\t"),
        "expected child pane launch in mux trace:\n{trace_text}"
    );
}

#[cfg(unix)]
#[test]
fn explain_from_a_subagent_reports_the_refusal_and_prints_the_plan() {
    let env = Env::new();
    env.record(&env.project_root);
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("write host isolation");
    let launch_id = seed_subagent_caller(&env);

    let output = env
        .rimz()
        .args(["agents", "explain", "claude", "--prompt"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "codex")
        .env(rimz::harness::launch::ENV_AGENT_ID, launch_id.as_str())
        .output()
        .expect("run explain from subagent");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "explain failed: {stderr}");
    assert!(
        stderr.contains("a real launch from here would be refused")
            && stderr.contains("subagents cannot launch"),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("<system_reminder>"),
        "explain printed no reminder"
    );
    assert_eq!(
        env.store().read_events().expect("read events").len(),
        1,
        "explain must not append events"
    );
}

#[cfg(unix)]
#[test]
fn explain_refuses_missing_seats_and_multi_agent_layouts_without_writes() {
    let env = Env::new();
    env.record(&env.project_root);
    let state = env.state_path_for(&env.project_root);
    let record = std::fs::read(&state.workspace_record).unwrap();
    env.rimz()
        .args(["agents", "explain", "@missing"])
        .assert()
        .failure()
        .stderr(contains("no agent matches target `@missing`"));
    env.rimz()
        .args(["agents", "explain", "claude,codex"])
        .assert()
        .failure()
        .stderr(contains("explain describes one agent"));
    assert!(
        !state.events_log.exists(),
        "explain refusal appended events"
    );
    assert_eq!(std::fs::read(&state.workspace_record).unwrap(), record);
}

#[cfg(unix)]
#[test]
fn unresolved_subagent_list_caller_falls_back_to_channel_scope() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = live_rimz(&env)
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .args(["subagents", "list", "--json"])
        .output()
        .expect("list with stale caller identity");

    assert!(
        output.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"[]\n");
}

#[cfg(unix)]
#[test]
fn empty_subagent_list_explains_itself_on_stderr_only() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("planner"),
                launch_id: None,
                agent_name: "planner".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: None,
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed parent row");
    let list = |json: bool, env_pairs: &[(&str, &str)]| {
        let mut command = live_rimz(&env);
        command.args(["subagents", "list"]);
        if json {
            command.arg("--json");
        }
        for (key, value) in env_pairs {
            command.env(key, value);
        }
        let output = command.output().expect("list subagents");
        assert!(
            output.status.success(),
            "list failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).expect("utf-8 stdout"),
            String::from_utf8(output.stderr).expect("utf-8 stderr"),
        )
    };
    let agent = [
        (rimz::harness::launch::ENV_AGENT_KIND, "claude"),
        (rimz::harness::launch::ENV_AGENT_ID, "planner"),
    ];

    let (stdout, stderr) = list(false, &[]);
    assert_eq!(stdout, "");
    assert_eq!(stderr, "No subagents in this room\n");
    let (stdout, stderr) = list(false, &[(rimz::workspace::ENV_CHANNEL, "feat-x")]);
    assert_eq!(stdout, "");
    assert_eq!(stderr, "No subagents in #feat-x\n");
    let (stdout, stderr) = list(false, &agent);
    assert_eq!(stdout, "");
    assert!(
        stderr.starts_with("@planner has launched no subagents"),
        "{stderr}"
    );
    assert!(stderr.contains("rimz subagents profiles"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    for env_pairs in [&[][..], &agent] {
        let (stdout, stderr) = list(true, env_pairs);
        assert_eq!(stdout, "[]\n");
        assert_eq!(stderr, "");
    }
}

#[cfg(unix)]
#[test]
fn launch_identity_and_parentage_survive_event_log_rotation() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let agent_id = AgentSessionId::from("provider-rotated-child");
    let launch_id = AgentSessionId::from("launch-rotated-child");
    let parent_id = AgentSessionId::from("provider-parent");
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: agent_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: "rotated-child".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(parent_id.clone()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("main".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed launched child");

    let outcome = env
        .store()
        .rotate_event_log(1, None)
        .expect("rotate event log");
    assert!(outcome.rotation.is_rotated());
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            &workspace.session_name,
            kind.as_str(),
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(agent_id.clone()),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ))
        .expect("append first post-rotation lifecycle event");

    let output = live_rimz(&env)
        .args(["subagents", "list", "--json"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, kind.as_str())
        .env(rimz::harness::launch::ENV_AGENT_ID, launch_id.as_str())
        .output()
        .expect("resolve rotated launch identity through subagents list");
    assert!(
        output.status.success(),
        "rotated launch identity did not reach the caller resolver: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let projection = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read audit projection");
    let child = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == agent_id)
        .expect("rotated child remains in the audit projection");
    assert_eq!(child.launch_id.as_ref(), Some(&launch_id));
    assert_eq!(child.parent_agent_id.as_ref(), Some(&parent_id));
    assert_eq!(
        child.parent_agent_kind.as_ref(),
        Some(&AgentKind::new_unchecked("claude"))
    );
    assert_eq!(child.launch_depth, Some(1));
}

#[cfg(unix)]
#[test]
fn profile_default_exec_stamps_effective_isolation_not_an_override() {
    use rimz::config::Isolation;
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"scoped\"\n",
    )
    .unwrap();
    let shim_dir = write_env_dump_shim(&env, "codex");
    let launch_id = "launch_profile_default";
    seed_provisional_agent_launch(&env, launch_id, "pruner");
    let mut request = fresh_exec("codex", None);
    request.isolation_default = Some(Isolation::Host);
    request.identity.name = Some("pruner".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    let dump = env.home_root.join("profile.env");
    env.rimz()
        .args(exec_args(&env, &request))
        .arg("--root")
        .arg(&env.project_root)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .env("TMUX_PANE", "%4")
        .assert_success_within_timeout("profile-default host exec");
    assert!(
        std::fs::read_to_string(dump)
            .unwrap()
            .contains("RIMZ_ISOLATION=host")
    );
    let events = env.store().read_events().unwrap();
    let mut attached = false;
    for event in events {
        match event.kind() {
            EventKind::AgentLaunch(payload) => assert_eq!(payload.launch.isolation, None),
            EventKind::AgentAttach(payload) => {
                attached = true;
                assert_eq!(payload.isolation, None);
                assert_eq!(payload.effective_isolation, Some(Isolation::Host));
            }
            _ => {}
        }
    }
    assert!(attached);
}

#[cfg(unix)]
#[test]
fn agent_fork_hook_trust_depends_on_the_starter() {
    for agent in [true, false] {
        let env = Env::new();
        env.install_agent_hooks("codex");
        std::fs::create_dir_all(env.rimz_home()).unwrap();
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let (lsp_row, lost) = crate::lsp::lost_row_for_relaunch(&env);
        let shim = write_env_dump_shim(&env, "codex");
        let workspace = env.resolve_workspace(&env.project_root);
        let transcript = env.project_root.join("source.jsonl");
        env.store().record_workspace(&workspace).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some("sess-source".into()), LifecycleSignal::Registered);
        observation.agent_name = Some("source".to_owned());
        observation.worktree_path = Some(env.project_root.display().to_string());
        observation.transcript_path = Some(transcript.display().to_string());
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "codex",
                "SessionStart",
                &observation,
            ))
            .unwrap();
        let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
        let log = env.home_root.join("mux.log");
        let original = std::fs::read_to_string(env.agent_config_path("codex")).unwrap();

        let mut command = env.rimz();
        if agent {
            command
                .env("RIMZ_AGENT_KIND", "codex")
                .env("RIMZ_AGENT_ID", "sess-source");
        }
        let output = command
            .args(["--mux", "zellij", "agents", "fork", "@source"])
            .env("PATH", path_with_front(&shim))
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), !agent, "{stderr}");
        if agent {
            for expected in [
                "agent-started launch refused",
                "only the user can trust them",
                "ask the user to run `rimz agents fork @source` once",
                "choose \"Trust all and continue\"",
            ] {
                assert!(stderr.contains(expected), "{stderr}");
            }
            for excluded in [
                "SessionStart",
                "CODEX_HOME",
                env.home_root.to_str().unwrap(),
            ] {
                assert!(!stderr.contains(excluded), "{stderr}");
            }
            assert_eq!(
                serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
                before
            );
            assert!(!log.exists(), "a refused fork must not reach the mux");
            let kept: serde_json::Value =
                serde_json::from_slice(&std::fs::read(lsp_row.join("entry.json")).unwrap())
                    .unwrap();
            assert_eq!(
                kept["broker_pid"], lost["broker_pid"],
                "a refused fork starts no language server"
            );
        } else {
            crate::lsp::assert_relaunch_revived(&env, &lsp_row, &lost);
            assert!(
                stderr.contains("Codex will ask you to trust them in the new pane"),
                "{stderr}"
            );
            assert!(
                stderr.contains("choose \"Trust all and continue\""),
                "{stderr}"
            );
            assert!(std::fs::read_to_string(log).unwrap().contains("new-tab"));
        }
        assert_eq!(
            std::fs::read_to_string(env.agent_config_path("codex")).unwrap(),
            original
        );
    }
}

#[cfg(unix)]
#[test]
fn fresh_launch_hook_trust_depends_on_the_starter() {
    for (team, agent, spec) in [
        (false, false, "codex"),
        (false, false, "sol"),
        (false, true, "codex"),
        (true, false, "solo"),
    ] {
        let env = Env::new();
        env.install_agent_hooks("codex");
        crate::common::trust_codex_project(&env, &env.project_root);
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        crate::common::write_definition(
            &env,
            "agents",
            "sol",
            "description: Worker\nharness: codex\ntools: []",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "solo",
            "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: sol, owns: [Build]}",
            "Complete the work.",
        );
        let shim = write_env_dump_shim(&env, "codex");
        let workspace = env.resolve_workspace(&env.project_root);
        env.store().record_workspace(&workspace).unwrap();
        if agent {
            crate::common::wait::register_calling_agent(&env);
        }
        let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
        let original = std::fs::read_to_string(env.agent_config_path("codex")).unwrap();
        let log = env.home_root.join("mux.log");
        let mut command = env.rimz();
        if agent {
            command
                .env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "launch-session");
        }
        command.args(["--mux", "zellij"]);
        if team {
            command.args(["teams", spec, "--bg"]);
        } else {
            command.args(["agents", spec, "--bg", "--new-pane"]);
        }
        let output = command
            .env("PATH", path_with_front(&shim))
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), !team && !agent, "{stderr}");
        if team || agent {
            assert!(
                stderr.contains(if team {
                    "team launch refused"
                } else {
                    "agent-started launch refused"
                }),
                "{stderr}"
            );
            assert!(stderr.contains("only the user can trust them"), "{stderr}");
            assert!(
                stderr.contains("ask the user to run `rimz agents codex` once"),
                "{stderr}"
            );
            assert_eq!(
                serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
                before
            );
            assert!(!log.exists(), "a refused launch must not reach the mux");
        } else {
            assert!(
                stderr.contains("Codex will ask you to trust them in the new pane"),
                "{stderr}"
            );
            assert!(std::fs::read_to_string(log).unwrap().contains("new-pane"));
        }
        assert!(
            stderr.contains("choose \"Trust all and continue\""),
            "{stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(env.agent_config_path("codex")).unwrap(),
            original
        );
    }
}

#[cfg(unix)]
#[test]
fn rerouted_team_hook_trust_fix_advises_refused_kind_and_account() {
    for (spec, account, expected_fix, excluded_fix) in [
        ("peer", None, "rimz agents codex", "rimz agents claude"),
        ("forge", None, "rimz agents codex", "rimz agents worker"),
        (
            "peer",
            Some("work"),
            "rimz agents codex --account work",
            "rimz agents claude",
        ),
    ] {
        let env = Env::new();
        let mut config = "[agents]\nisolation = 'host'\n".to_owned();
        if let Some(name) = account {
            let work_home = env.home_root.join(format!("codex-{name}"));
            std::fs::create_dir_all(&work_home).unwrap();
            let install = env
                .rimz()
                .args(["hooks", "install", "codex"])
                .env("CODEX_HOME", &work_home)
                .bounded_output()
                .unwrap();
            assert!(
                install.status.success(),
                "{}",
                String::from_utf8_lossy(&install.stderr)
            );
            config.push_str(&format!(
                "\n[accounts.codex.{name}]\nhome = '{}'\n",
                work_home.display()
            ));
        } else {
            env.install_agent_hooks("codex");
            crate::common::trust_codex_project(&env, &env.project_root);
        }
        std::fs::write(env.rimz_home().join("config.toml"), config).unwrap();
        crate::common::write_definition(
            &env,
            "agents",
            "claude",
            "description: Claude base\nharness: claude",
            "Base instructions for claude.",
        );
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\ntools: []",
            "",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "forge",
            "layout: coder\nleader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
        let shim = write_env_dump_shim(&env, "codex");
        let workspace = env.resolve_workspace(&env.project_root);
        env.store().record_workspace(&workspace).unwrap();
        let log = env.home_root.join("mux.log");
        let mut command = env.rimz();
        command.args([
            "--mux",
            "zellij",
            "agents",
            spec,
            "--harness",
            "codex",
            "--model",
            "gpt-5.4",
            "--bg",
        ]);
        if let Some(name) = account {
            command.args(["--account", name]);
        }
        let output = command
            .env("PATH", path_with_front(&shim))
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{spec} ({account:?}): {stderr}");
        for expected in [
            "team launch refused",
            &format!(
                "codex account `{}` has untrusted RimZ hooks",
                account.unwrap_or("default")
            ),
            &format!("ask the user to run `{expected_fix}` once"),
            "choose \"Trust all and continue\"",
        ] {
            assert!(
                stderr.contains(expected),
                "spec={spec} account={account:?} missing {expected:?} in:\n{stderr}"
            );
        }
        assert!(
            !stderr.contains(excluded_fix),
            "spec={spec} account={account:?} unexpectedly contained {excluded_fix:?} in:\n{stderr}"
        );
        assert!(!log.exists(), "a refused launch must not reach the mux");
    }
}

#[cfg(unix)]
#[test]
fn fresh_team_hook_trust_fix_works_from_live_team_lane_and_room_root() {
    if crate::common::git::git_missing() {
        return;
    }
    #[derive(Clone, Copy)]
    enum TeamDef {
        Markdown,
        RepoMarkdown,
    }
    for (label, def, spec, account, expected_fix) in [
        (
            "markdown single seat default",
            TeamDef::Markdown,
            "forge.worker",
            None,
            "rimz agents codex",
        ),
        (
            "markdown single seat named account",
            TeamDef::Markdown,
            "forge.worker",
            Some("work"),
            "rimz agents codex --account work",
        ),
        (
            "markdown whole team default",
            TeamDef::Markdown,
            "forge",
            None,
            "rimz agents codex",
        ),
        (
            "repo markdown single seat default",
            TeamDef::RepoMarkdown,
            "forge.worker",
            None,
            "rimz agents codex",
        ),
    ] {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        let cwd = env.home_root.join("worktree-forge");
        crate::common::git::git(
            &env.project_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "forge",
                cwd.to_str().unwrap(),
            ],
        );
        let lane = rimz::harness::lanes::directory_channel(&env.project_root, &cwd)
            .expect("linked worktree resolves a non-trunk lane");
        env.install_agent_hooks("claude");
        crate::common::trust_claude_project(&env, &env.project_root);
        crate::common::trust_claude_project(&env, &cwd);
        env.install_agent_hooks("codex");
        let default_config = env.agent_config_path("codex");
        crate::common::trust_codex_projects_at(&default_config, &[&env.project_root, &cwd]);

        let mut config = "[agents]\nisolation = 'host'\n".to_owned();
        let target_config = if let Some(name) = account {
            // Trust `default` so reaching the watched notice proves the printed fix opened
            // the named account's trust review rather than the room default.
            crate::common::trust_codex_hooks(&env);
            let work_home = env.home_root.join(format!("codex-{name}"));
            std::fs::create_dir_all(&work_home).unwrap();
            let install = env
                .rimz()
                .args(["hooks", "install", "codex"])
                .env("CODEX_HOME", &work_home)
                .bounded_output()
                .unwrap();
            assert!(
                install.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&install.stderr)
            );
            let work_config = work_home.join("config.toml");
            crate::common::trust_codex_projects_at(&work_config, &[&env.project_root, &cwd]);
            config.push_str(&format!(
                "\n[accounts.codex.{name}]\nhome = '{}'\n",
                work_home.display()
            ));
            work_config
        } else {
            default_config
        };
        std::fs::write(env.rimz_home().join("config.toml"), config).unwrap();

        match def {
            TeamDef::Markdown => {
                crate::common::write_definition(
                    &env,
                    "agents",
                    "scout",
                    "description: Scout\nharness: claude\nmode: ask\ntools: []",
                    "Scout.",
                );
                crate::common::write_definition(
                    &env,
                    "agents",
                    "worker",
                    "description: Worker\nharness: codex\nmode: ask\ntools: []",
                    "Work.",
                );
                crate::common::write_definition(
                    &env,
                    "teams",
                    "forge",
                    "description: Forge\nleader: scout\nlayout: scout,worker\nstages: [Plan, Build]\nroles:\n  - {profile: scout, owns: [Plan]}\n  - {profile: worker, owns: [Build]}",
                    "Work.",
                );
            }
            TeamDef::RepoMarkdown => {
                crate::common::write_repo_definition(
                    &env,
                    "agents",
                    "scout",
                    "description: Scout.\nharness: claude\nmode: ask\ntools: []",
                    "Scout.",
                );
                crate::common::write_repo_definition(
                    &env,
                    "agents",
                    "worker",
                    "description: Worker.\nharness: codex\nmode: ask\ntools: []",
                    "Work.",
                );
                crate::common::write_repo_definition(
                    &env,
                    "teams",
                    "forge",
                    "description: Forge\nleader: scout\nlayout: scout,worker\nstages: [Plan, Build]\nroles:\n  - {profile: scout, owns: [Plan]}\n  - {profile: worker, owns: [Build]}",
                    "Work.",
                );
                env.rimz().args(["trust", "grant"]).assert().success();
            }
        }

        let shim = write_env_dump_shim(&env, "codex");
        write_env_dump_shim(&env, "claude");
        let shell = write_fake_login_shell(&env, "fresh-team-shell", &[]);
        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store.record_workspace(&workspace).unwrap();

        // Seed a live teammate in the team's linked worktree lane so running a bare role or
        // profile name there hits lane qualification. Leave `runtime_owner` unset so ancestry
        // checks never treat the test runner as the caller.
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "live-scout".into(),
                    launch_id: Some("live-scout-launch".into()),
                    agent_name: "scout".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        team: Some("forge".into()),
                        role: Some("scout".into()),
                        profile: Some(match def {
                            TeamDef::Markdown => "forge.scout".into(),
                            TeamDef::RepoMarkdown => "~forge.scout".into(),
                        }),
                        lane: Some(crate::common::wait::stamped_lane(&env, &cwd, lane.as_str())),
                        mode: Some(rimz::agents::PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(rimz::ids::PaneId::from_parts(
                        rimz::ids::MuxName::Zellij,
                        "terminal_9",
                    )),
                    runtime_owner: None,
                    worktree_path: Some(cwd.display().to_string()),
                    worktree_branch: Some("forge".into()),
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let scout_obs =
            AgentLifecycleObservation::new(Some("live-scout".into()), LifecycleSignal::Registered);
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionStart",
                &scout_obs,
            ))
            .unwrap();
        assert_eq!(
            rimz::address::channel_team(&store.snapshot_cached().unwrap().agents, &lane),
            Some("forge"),
            "{label}: live teammate must pin the worktree lane to team `forge`"
        );

        let log = env.home_root.join("mux.log");
        let run_agents = |dir: &std::path::Path, extra_args: &[&str]| {
            let mut command = env.rimz();
            command
                .args(["--mux", "zellij", "agents"])
                .args(extra_args)
                .current_dir(dir)
                .env("PATH", path_with_front(&shim))
                .env("SHELL", &shell)
                .env("ZELLIJ_PANE_ID", "1")
                .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
                .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
                .env("RIMZ_TEST_ZELLIJ_LOG", &log)
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{} [Created 1s ago]\n", workspace.session_name),
                );
            command.bounded_output().unwrap()
        };

        let account_label = account.unwrap_or("default");
        let mut launch_args = vec![spec, "--bg"];
        if let Some(name) = account {
            launch_args.extend(["--account", name]);
        }

        // 1. Fresh team launch from the live team worktree lane refuses under the Team class with a
        //    bare-kind fix rather than a role or profile name.
        let refused = run_agents(&cwd, &launch_args);
        let refused_stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success(),
            "{label}: refused launch unexpectedly succeeded:\n{refused_stderr}"
        );
        assert!(
            refused_stderr.contains(&format!(
                "team launch refused: codex account `{account_label}` has untrusted RimZ hooks, and only the user can trust them."
            )),
            "{label} stderr:\n{refused_stderr}"
        );
        assert!(
            !log.exists(),
            "{label}: refused fresh launch must not reach the mux"
        );

        // 2. Running the printed fix from the live team worktree lane while `@scout` is live
        //    reaches Codex's watched trust review instead of hitting lane qualification.
        let printed = crate::common::extract_hook_trust_fix(&refused_stderr);
        let mut fix_args: Vec<&str> = printed
            .strip_prefix("rimz agents ")
            .unwrap_or_else(|| panic!("{label}: expected `rimz agents ...` fix, got `{printed}`"))
            .split_whitespace()
            .collect();
        fix_args.extend(["--bg", "--new-pane"]);
        let watched = run_agents(&cwd, &fix_args);
        let watched_stderr = String::from_utf8_lossy(&watched.stderr);
        assert!(
            watched.status.success(),
            "{label}: printed fix `{printed}` failed in live team lane:\n{watched_stderr}"
        );
        assert_eq!(printed, expected_fix, "{label}");
        assert!(
            !refused_stderr.contains("rimz agents worker"),
            "{label} must not advise the seat profile:\n{refused_stderr}"
        );
        assert!(
            refused_stderr.contains(&format!(
                "ask the user to run `{expected_fix}` once and choose \"Trust all and continue\"."
            )),
            "{label} stderr:\n{refused_stderr}"
        );
        let watched_notice = format!(
            "rimz: codex account `{account_label}` has untrusted RimZ hooks. Codex will ask you to trust them in the new pane: choose \"Trust all and continue\", or RimZ cannot track this agent."
        );
        assert!(
            watched_stderr.contains(&watched_notice),
            "{label} watched lane stderr:\n{watched_stderr}"
        );
        assert!(
            !watched_stderr.contains("launch refused"),
            "{label} watched lane stderr:\n{watched_stderr}"
        );
        let lane_log = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            lane_log.contains("new-pane"),
            "{label}: watched lane fix must open a pane:\n{lane_log}"
        );

        // 3. Running the same printed fix from the room root reaches the same trust review.
        std::fs::remove_file(&log).unwrap();
        let root_watched = run_agents(&env.project_root, &fix_args);
        let root_stderr = String::from_utf8_lossy(&root_watched.stderr);
        assert!(
            root_watched.status.success(),
            "{label}: printed fix `{printed}` failed from room root:\n{root_stderr}"
        );
        assert!(
            root_stderr.contains(&watched_notice),
            "{label} watched root stderr:\n{root_stderr}"
        );
        assert!(
            !root_stderr.contains("launch refused"),
            "{label} watched root stderr:\n{root_stderr}"
        );
        let root_log = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            root_log.contains("new-pane"),
            "{label}: watched root fix must open a pane:\n{root_log}"
        );

        // 4. Once that account's hooks are trusted, the fresh team launch succeeds.
        std::fs::remove_file(&log).unwrap();
        rimz::agents::trust_hook_config_for_test(&target_config, &[]).unwrap();
        let launched = run_agents(&cwd, &launch_args);
        let launched_stderr = String::from_utf8_lossy(&launched.stderr);
        assert!(
            launched.status.success(),
            "{label}: fresh launch after trust failed:\n{launched_stderr}"
        );
        assert!(
            !launched_stderr.contains("untrusted RimZ hooks"),
            "{label} launched stderr:\n{launched_stderr}"
        );
        let launched_log = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            launched_log.contains("new-pane") || launched_log.contains("new-tab"),
            "{label}: trusted fresh launch must open mux pane/tab:\n{launched_log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn agent_started_non_team_hook_trust_fix_keeps_standalone_profile() {
    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "sol",
        "description: Sol\nharness: codex\ntools: []",
        "Solo agent.",
    );
    let shim = write_env_dump_shim(&env, "codex");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::wait::register_calling_agent(&env);
    let log = env.home_root.join("mux.log");
    let output = env
        .rimz()
        .args(["--mux", "zellij", "agents", "sol", "--bg"])
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "agent-started launch refused: codex account `default` has untrusted RimZ hooks, and only the user can trust them."
        ),
        "{stderr}"
    );
    assert_eq!(
        crate::common::extract_hook_trust_fix(&stderr),
        "rimz agents sol",
        "{stderr}"
    );
    assert!(!log.exists(), "a refused launch must not reach the mux");
}

#[cfg(unix)]
#[test]
fn resume_exec_attaches_only_the_resumed_session_to_its_pane() {
    let kind = AgentKind::new_unchecked("codex");
    // An in-place root, a shell-dropping root, and a supervised child.
    for (drop_to_shell, subagent) in [(false, false), (true, false), (true, true)] {
        let env = Env::new();
        env.record(&env.project_root);
        let shim_dir = write_env_dump_shim(&env, "codex");
        let session_id = AgentSessionId::from("sess-resumed");
        let workspace = env.resolve_workspace(&env.project_root);
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                kind.as_str(),
                "SessionStart",
                &AgentLifecycleObservation::new(
                    Some(session_id.clone()),
                    LifecycleSignal::Registered,
                ),
            ))
            .expect("seed resumed session");
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                kind.as_str(),
                "SessionEnd",
                &AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Ended),
            ))
            .unwrap();

        let dump = env.home_root.join("codex-resume.env");
        let mut resume = ExecRequest {
            result_file: None,
            isolation_default: None,
            kind: kind.clone(),
            action: ExecAction::Resume {
                session_id: session_id.to_string(),
                extra_args: Vec::new(),
            },
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            machine_teams: false,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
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
            rimz_capabilities: None,
            hibernate_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
        };
        resume.identity.params.isolation = Some(rimz::config::Isolation::Host);
        resume.identity.params.record = Some(Box::new(rimz::agents::LaunchRecord {
            model: Some("gpt-6-sol".into()),
            effort: Some("high".into()),
            fast: None,
            agent: Some("reviewer".into()),
            auto_compact: None,
            ..Default::default()
        }));
        resume.identity.params.tier = Some(Box::new(rimz::agents::TierStamp {
            tier: rimz::config::tiers::ModelTier::Junior,
            model: "gpt-6-sol".into(),
            used_tier: None,
            unbuildable: Vec::new(),
            skipped: Vec::new(),
        }));
        resume.identity.params.mode = Some(rimz::agents::PermissionMode::Yolo);
        resume.close_pane_on_exit = drop_to_shell && !subagent;
        if subagent {
            let mut run = rimz::store::run::RunRecord::new(
                env.workspace_id.clone(),
                kind.clone(),
                rimz::agents::PermissionMode::Auto,
                "finished task".into(),
                env.project_root.clone(),
            );
            run.agent_id = Some(session_id.clone());
            run.subagent = true;
            run.status = rimz::store::run::RunStatus::Completed;
            run.joined_at = Some(jiff::Timestamp::now());
            rimz::harness::run::create(env.store().paths(), &run).unwrap();
            resume.run_id = Some(run.run_id);
            resume.subagent = true;
        }
        env.rimz()
            .args(exec_args(&env, &resume))
            .arg("--root")
            .arg(&env.project_root)
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim_dir))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
            .env("TMUX_PANE", "%4")
            .assert_success_within_timeout("codex resume attach");

        let store = env.store();
        let events = store.read_events().unwrap();
        let lifecycle = events
            .iter()
            .skip(2)
            .filter_map(|event| match event.kind() {
                EventKind::AgentAttach(_) => Some("attach".to_owned()),
                EventKind::AgentLifecycle(payload) => {
                    let observation = payload.observation;
                    assert_eq!(observation.agent_id.as_ref(), Some(&session_id));
                    match payload.event_name.as_deref() {
                        Some("rimz.agent-resumed") => {
                            assert_eq!(observation.signal, LifecycleSignal::Registered)
                        }
                        Some("rimz.agent-ended") => {
                            assert_eq!(observation.signal, LifecycleSignal::Ended)
                        }
                        _ => panic!("unexpected lifecycle event"),
                    }
                    payload.event_name
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        // Every resume revives its card, root or child, before its provider
        // starts, so the stamp precedes the attach to the spawned provider.
        assert_eq!(
            lifecycle,
            ["attach", "rimz.agent-resumed", "attach", "rimz.agent-ended"]
        );
        let attaches = store
            .read_events()
            .expect("read events")
            .into_iter()
            .filter_map(|event| match event.kind() {
                EventKind::AgentAttach(payload) => Some(payload),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(attaches.len(), 2);
        let ended = store.runtime_projection(rimz::RuntimeScope::Audit).unwrap();
        let ended = ended
            .agents
            .iter()
            .find(|agent| agent.agent_id == session_id)
            .unwrap();
        assert!(
            !matches!(
                rimz::store::runtime::agent_liveness(ended),
                rimz::store::runtime::AgentLiveness::Live { .. }
            ),
            "an exited provider's stamped row is not live"
        );
        for attach in &attaches {
            assert_eq!(
                attach.record.as_ref(),
                resume.identity.params.record.as_deref()
            );
            assert_eq!(attach.tier.as_ref(), resume.identity.params.tier.as_deref());
            assert_eq!(attach.mode, resume.identity.params.mode);
        }
        let attach = &attaches[0];
        assert_eq!(attach.agent_id, session_id);
        assert_eq!(attach.isolation, Some(rimz::config::Isolation::Host));
        assert_eq!(
            attach.effective_isolation,
            Some(rimz::config::Isolation::Host)
        );
        assert_eq!(attach.pane_id.as_str(), "tmux:%4");
        assert_eq!(attach.pane_pid, Some(attach.runtime_owner.pid));
        assert_ne!(attach.runtime_owner.pid, 0);
        assert_eq!(
            attach.runtime_owner.kind,
            rimz::pane::RuntimeOwnerKind::Agent
        );
        assert_eq!(attach.runtime_owner.subject_id, "sess-resumed");
    }

    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        ExecAction::Fork {
            session_id: "sess-source".to_owned(),
            extra_args: Vec::new(),
        },
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let shim_dir = write_env_dump_shim(&env, "codex");
        let dump = env.home_root.join("codex-no-attach.env");
        let request = ExecRequest {
            result_file: None,
            isolation_default: None,
            kind: kind.clone(),
            action,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            machine_teams: false,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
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
            rimz_capabilities: None,
            hibernate_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
        };
        env.rimz()
            .args(exec_args(&env, &request))
            .arg("--root")
            .arg(&env.project_root)
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim_dir))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
            .env("TMUX_PANE", "%4")
            .assert_success_within_timeout("codex non-resume exec");
        assert!(
            env.store()
                .read_events()
                .expect("read non-resume events")
                .iter()
                .all(|event| !matches!(event.kind(), EventKind::AgentAttach(_)))
        );
        let is_resume_stamp = |event: &EventEnvelope| {
            matches!(event.kind(), EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("rimz.agent-resumed"))
        };
        assert!(
            !env.store()
                .read_events()
                .unwrap()
                .iter()
                .any(is_resume_stamp)
        );
    }
}

#[cfg(unix)]
#[test]
fn resume_exec_lingers_after_reopened_turn_completes() {
    resume_exec_cleanup_case(ResumeExecCleanupCase::Reopened);
}

#[cfg(unix)]
#[test]
fn resume_exec_archives_queued_messages_after_provider_exit() {
    resume_exec_cleanup_case(ResumeExecCleanupCase::QueuedOnExit);
}

#[cfg(unix)]
#[test]
fn resume_exec_exits_when_its_follow_up_expired() {
    resume_exec_cleanup_case(ResumeExecCleanupCase::FailedFollowUp);
}

#[cfg(unix)]
#[test]
fn resume_exec_triggers_queued_head_without_provider_registration() {
    resume_exec_cleanup_case(ResumeExecCleanupCase::QueuedHeadTrigger);
}

/// A restarted resume of a kind whose resume takes no prompt queues exactly one continue, which
/// the queued-head deliverer the wrapper spawns then types.
#[cfg(unix)]
#[test]
fn restarted_resume_wrapper_queues_exactly_one_continue() {
    use std::time::{Duration, Instant};

    let mut restart = RestartedResume::spawn("claude");
    // The wrapper spawns the queued head's deliverer after it queues the continue.
    let deadline = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(&restart.delivery_trace)
        .unwrap_or_default()
        .is_empty()
    {
        restart.assert_running("queued the continue");
        assert!(Instant::now() < deadline, "no continue was delivered");
        std::thread::sleep(Duration::from_millis(10));
    }
    let continues = restart.continues();
    assert_eq!(continues.len(), 1, "{continues:?}");
    assert_eq!(continues[0].text, "continue");
    assert_eq!(continues[0].agent_id, restart.session_id);
    assert_eq!(
        continues[0].status,
        rimz::store::message::MessageStatus::Queued
    );
    assert!(!continues[0].on_argv);
    let argv = restart.provider_argv();
    assert!(!argv.iter().any(|arg| arg == "continue"), "{argv:?}");
}

/// A restarted Codex resume hands its continue to Codex on the resume command line, recorded as
/// a system message already in flight; Codex's submit of that text confirms it, and the
/// transcript renders it from RimZ with its message id.
#[cfg(unix)]
#[test]
fn restarted_codex_resume_takes_its_continue_on_the_command_line() {
    let restart = RestartedResume::spawn("codex");
    let argv = restart.provider_argv();
    assert_eq!(argv[..2], ["resume", "sess-restarted"], "{argv:?}");
    assert_eq!(argv[argv.len() - 2..], ["--", "continue"], "{argv:?}");
    let continues = restart.continues();
    assert_eq!(continues.len(), 1, "{continues:?}");
    let record = &continues[0];
    assert_eq!(
        (record.status, record.on_argv, record.text.as_str()),
        (rimz::store::message::MessageStatus::Sent, true, "continue")
    );

    let env = &restart.env;
    let mut hook = env.hook_command("codex");
    hook.env("ZELLIJ_PANE_ID", "4");
    let payload = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-restarted",
        "cwd": env.project_root,
        "prompt": "continue",
    })
    .to_string();
    let output = env
        .spawn_payload(hook, &payload)
        .wait_with_output()
        .unwrap();
    env.drain_hooks();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let delivered = env
        .store()
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == record.message_id)
        .map(|message| message.status);
    assert_eq!(
        delivered,
        Some(rimz::store::message::MessageStatus::Delivered)
    );
    let entries = rimz::transcript::read_all(env.store().paths()).unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.message_id.as_ref() == Some(&record.message_id))
        .unwrap_or_else(|| panic!("no transcript entry for the continue: {entries:#?}"));
    assert_eq!(entry.from.as_deref(), Some("rimz"), "{entry:#?}");
}

/// A restarted Codex resume keeps its continue off the command line and queues it, as on a kind
/// whose resume takes no prompt, when the text opens a slash command (typed with the command
/// keys) or a model hold stands on the card (held as the ordered check holds it).
#[cfg(unix)]
#[test]
fn restarted_codex_resume_queues_a_slash_led_or_held_continue() {
    let slash = RestartedResume::spawn_with("codex", |env, _| {
        let config = env.rimz_home().join("config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap_or_default();
        text.push_str("\n[resume]\nauto_continue_text = '/prompts:go'\n");
        std::fs::write(&config, text).unwrap();
    });
    let held = RestartedResume::spawn_with("codex", |env, observation| {
        observation.launch.model = Some("gpt-5.5".to_owned());
        let refusals = rimz::agents::RateLimitsCache::shared_path(&env.runtime_paths())
            .with_file_name("model_refusals.v1.json");
        std::fs::create_dir_all(refusals.parent().unwrap()).unwrap();
        let refused_at = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(1);
        std::fs::write(
            &refusals,
            serde_json::json!({"logins": {"codex@default": {"gpt-5.5": {"refused_at": refused_at}}}})
                .to_string(),
        )
        .unwrap();
    });
    for (restart, text) in [(&slash, "/prompts:go"), (&held, "continue")] {
        let argv = restart.provider_argv();
        assert!(
            argv.last().is_some_and(|arg| arg != text) && !argv.iter().any(|arg| arg == "--"),
            "{argv:?}"
        );
        let continues = restart.continues();
        assert_eq!(continues.len(), 1, "{continues:?}");
        assert_eq!(
            (
                continues[0].status,
                continues[0].on_argv,
                continues[0].text.as_str()
            ),
            (rimz::store::message::MessageStatus::Queued, false, text),
            "{continues:?}"
        );
        assert!(!continues[0].premises.is_empty(), "{continues:?}");
    }
}

/// A restarted resume wrapper of one kind, its provider stand-in writing its NUL-separated argv,
/// and its queued-head deliverer only tracing its argv.
#[cfg(unix)]
struct RestartedResume {
    env: Env,
    session_id: AgentSessionId,
    provider_argv_log: std::path::PathBuf,
    delivery_trace: std::path::PathBuf,
    wrapper: std::process::Child,
}

#[cfg(unix)]
impl RestartedResume {
    /// Seed a registered card of `kind`, then start its wrapper as `rimz agents restart` asks
    /// (`continue_session`), and wait for its provider to start.
    fn spawn(kind: &str) -> Self {
        Self::spawn_with(kind, |_, _| {})
    }

    /// [`Self::spawn`], with `setup` run on the room and the card's registration first.
    fn spawn_with(kind: &str, setup: impl FnOnce(&Env, &mut AgentLifecycleObservation)) -> Self {
        use std::time::{Duration, Instant};

        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks(kind);
        if kind == "codex" {
            crate::common::trust_codex_hooks(&env);
        }
        let store = env.store();
        let workspace = env.resolve_workspace(&env.project_root);
        let kind = AgentKind::new_unchecked(kind);
        let session_id = AgentSessionId::from("sess-restarted");
        let mut observation =
            AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
        observation.agent_name = Some("otter".into());
        setup(&env, &mut observation);
        store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: kind.clone(),
                event_name: "SessionStart",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
        let shim_dir = env.home_root.join("agent-bin");
        crate::common::write_path_shim(
            &shim_dir,
            kind.as_str(),
            "[ \"$1\" = --version ] && exit 1\nprintf '%s\\0' \"$@\" > \"$RIMZ_TEST_PROVIDER_ARGV.tmp\"\nmv \"$RIMZ_TEST_PROVIDER_ARGV.tmp\" \"$RIMZ_TEST_PROVIDER_ARGV\"\nexec sleep 300",
        );
        std::os::unix::fs::symlink(crate::common::zellij_trace_shim(), shim_dir.join("zellij"))
            .unwrap();
        let delivery_trace = env.home_root.join("continue-delivery.log");
        let provider_argv_log = env.home_root.join("provider-argv.log");
        let rimz_shim = crate::common::write_path_shim(
            &shim_dir,
            "continue-delivery",
            r#"case " $* " in
  *' message deliver --message-id '*) printf '%s\n' "$@" >> "$RIMZ_TEST_DELIVERY_TRACE" ;;
  *) exec "$RIMZ_TEST_REAL_BIN" "$@" ;;
esac"#,
        );
        let mut request = ExecRequest {
            result_file: None,
            isolation_default: None,
            kind: kind.clone(),
            action: ExecAction::Resume {
                session_id: session_id.to_string(),
                extra_args: Vec::new(),
            },
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            machine_teams: false,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
            allowed_tools: None,
            tools: None,
            provider_account: ProviderAccountState::Unbound,
            run_id: None,
            worktree_path: None,
            close_pane_on_exit: false,
            exit_on_run_completion: false,
            subagent: false,
            continue_session: true,
            no_continue: false,
            follow_up_message: None,
            reminder_section: None,
            identity: ExecIdentity::default(),
            rimz_capabilities: None,
            hibernate_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
        };
        request.identity.params.isolation = Some(rimz::config::Isolation::Host);
        let wrapper = env
            .rimz()
            .args(exec_args(&env, &request))
            .args([
                "--root",
                env.project_root.to_str().unwrap(),
                "--mux",
                "zellij",
            ])
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim_dir))
            .env("ZELLIJ_PANE_ID", "4")
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("zellij.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
            .env("RIMZ_BIN", rimz_shim)
            .env("RIMZ_TEST_DELIVERY_TRACE", &delivery_trace)
            .env("RIMZ_TEST_REAL_BIN", env.rimz_bin())
            .env("RIMZ_TEST_PROVIDER_ARGV", &provider_argv_log)
            .spawn()
            .unwrap();
        let mut restart = Self {
            env,
            session_id,
            provider_argv_log,
            delivery_trace,
            wrapper,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !restart.provider_argv_log.exists() {
            restart.assert_running("started its provider");
            assert!(Instant::now() < deadline, "the provider never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        restart
    }

    #[track_caller]
    fn assert_running(&mut self, step: &str) {
        let exit = self.wrapper.try_wait().unwrap();
        assert!(
            exit.is_none(),
            "the wrapper exited ({exit:?}) before it {step}"
        );
    }

    /// The provider's argv after its program name.
    fn provider_argv(&self) -> Vec<String> {
        std::fs::read_to_string(&self.provider_argv_log)
            .unwrap()
            .split_terminator('\0')
            .map(ToOwned::to_owned)
            .collect()
    }

    /// Every system message for the card, live or settled.
    fn continues(&self) -> Vec<rimz::store::message::MessageRecord> {
        let (live, history) = self.env.store().list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .filter(|message| message.sender == rimz::store::message::MessageSender::System)
            .collect()
    }
}

#[cfg(unix)]
impl Drop for RestartedResume {
    fn drop(&mut self) {
        let _ = self.wrapper.kill();
        let _ = self.wrapper.wait();
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResumeExecCleanupCase {
    Reopened,
    QueuedOnExit,
    FailedFollowUp,
    QueuedHeadTrigger,
}

#[cfg(unix)]
fn resume_exec_cleanup_case(case: ResumeExecCleanupCase) {
    use notify::Watcher as _;
    use std::time::{Duration, Instant};

    // Like run::WaitResolutionWatch, this needs open notifications, which kqueue lacks.
    if !cfg!(target_os = "linux") {
        crate::common::skip("observing the wrapper's run reads requires Linux inotify");
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let session_id = AgentSessionId::from("sess-resumed");
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionStart",
            &AgentLifecycleObservation::new(Some("parent".into()), LifecycleSignal::Registered),
        ))
        .unwrap();
    let observe = |name, signal| {
        let mut observation = AgentLifecycleObservation::new(Some(session_id.clone()), signal);
        observation.agent_name = Some("otter".into());
        observation.launch.parent_agent_id = Some("parent".into());
        observation.launch.parent_agent_kind = Some(kind.clone());
        observation.launch.launch_depth = Some(1);
        store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: kind.clone(),
                event_name: name,
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
        observation
    };
    observe("SessionStart", LifecycleSignal::Registered);
    observe("SessionEnd", LifecycleSignal::Ended);
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "finished task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some(session_id.clone());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Completed;
    run.joined_at = Some(jiff::Timestamp::now());
    rimz::harness::run::create(store.paths(), &run).unwrap();
    assert!(
        !run.owes_report(),
        "the historical answer is already joined"
    );
    let failed_follow_up = (case == ResumeExecCleanupCase::FailedFollowUp).then(|| {
        let receiver = store
            .snapshot()
            .unwrap()
            .agents
            .iter()
            .find(|agent| agent.agent_id == session_id)
            .unwrap()
            .clone();
        let mut message = rimz::store::message::MessageRecord::new(
            env.workspace_id.clone(),
            &receiver,
            "undelivered follow up".into(),
            rimz::store::message::DeliveryGate::Done,
        );
        message.register_by = Some(jiff::Timestamp::now());
        store
            .queue_message(&message, &workspace.session_name)
            .unwrap();
        store
            .reconcile_stale_messages(&workspace.session_name, jiff::Timestamp::now(), 3)
            .unwrap();
        assert_eq!(
            store.list_message_history().unwrap()[0].status,
            rimz::store::message::MessageStatus::Expired
        );
        message.message_id
    });

    // No natural provider exit may masquerade as the wrapper's self-cleanup.
    let shim_dir = crate::common::write_long_lived_agent_shim(&env, "codex");
    std::os::unix::fs::symlink(crate::common::zellij_trace_shim(), shim_dir.join("zellij"))
        .unwrap();
    let queued_head = (case == ResumeExecCleanupCase::QueuedHeadTrigger).then(|| {
        let receiver = store
            .snapshot()
            .unwrap()
            .agents
            .iter()
            .find(|agent| agent.agent_id == session_id)
            .unwrap()
            .clone();
        let mut records = Vec::new();
        for text in ["queued before registration", "second follow up"] {
            let record = rimz::store::message::MessageRecord::new(
                env.workspace_id.clone(),
                &receiver,
                text.into(),
                rimz::store::message::DeliveryGate::Done,
            );
            store
                .queue_message(&record, &workspace.session_name)
                .unwrap();
            records.push(record);
        }
        records
    });
    let delivery_trace = env.home_root.join("resume-delivery.log");
    let rimz_shim = crate::common::write_path_shim(
        &shim_dir,
        "resume-delivery",
        r#"case " $* " in
  *' message deliver --message-id '*) printf '%s\n' "$@" >> "$RIMZ_TEST_DELIVERY_TRACE" ;;
  *) exec "$RIMZ_TEST_REAL_BIN" "$@" ;;
esac"#,
    );
    let mut resume = ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: kind.clone(),
        action: ExecAction::Resume {
            session_id: session_id.to_string(),
            extra_args: Vec::new(),
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: Some(run.run_id.clone()),
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: true,
        subagent: true,
        continue_session: false,
        no_continue: false,
        follow_up_message: failed_follow_up,
        reminder_section: None,
        identity: ExecIdentity::default(),
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    };
    resume.identity.params.isolation = Some(rimz::config::Isolation::Host);
    let duty_marker = env.home_root.join("supervise-duty.log");
    let mut wrapper_command = env.rimz();
    wrapper_command
        .args(exec_args(&env, &resume))
        .args([
            "--root",
            env.project_root.to_str().unwrap(),
            "--mux",
            "zellij",
        ])
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("ZELLIJ_PANE_ID", "4")
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("zellij.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_SUPERVISE_DUTY_MARKER", &duty_marker);
    if queued_head.is_some() {
        wrapper_command
            .env("RIMZ_BIN", rimz_shim)
            .env("RIMZ_TEST_DELIVERY_TRACE", &delivery_trace)
            .env("RIMZ_TEST_REAL_BIN", env.rimz_bin());
    }
    let mut wrapper = wrapper_command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    if case == ResumeExecCleanupCase::FailedFollowUp {
        while wrapper.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "an expired follow-up must release the reopened supervisor"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let settled = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert!(settled.provider_pid.is_some());
        assert_eq!(settled.status, run.status);
        assert_eq!(settled.follow_ups, run.follow_ups);
        assert_eq!(settled.joined_at, run.joined_at);
        assert!(!settled.owes_report());
        return;
    }
    while rimz::harness::run::load(store.paths(), &run.run_id)
        .unwrap()
        .provider_pid
        .is_none()
    {
        assert!(Instant::now() < deadline, "provider was not recorded");
        std::thread::sleep(Duration::from_millis(10));
    }

    let (tx, reads) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(tx).unwrap();
    watcher
        .watch(&store.paths().runs_dir, notify::RecursiveMode::NonRecursive)
        .unwrap();
    let run_file = store.paths().runs_dir.join(format!("{}.json", run.run_id));
    // After provider registration there is at most one setup read. Without the hold, the first poll
    // and exit settlement add only four reads (no parent/report fleet). Six opens therefore
    // prove repeated live monitor polls, not just spawn or teardown.
    let mut opens = 0;
    while opens < 6 && wrapper.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "wrapper did not poll the terminal run"
        );
        match reads.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => {
                let event = event.unwrap();
                if matches!(
                    event.kind,
                    notify::EventKind::Access(notify::event::AccessKind::Open(_))
                ) && event.paths.contains(&run_file)
                {
                    opens += 1;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => panic!("run watcher disconnected: {error}"),
        }
    }
    drop(watcher);

    if let Some(records) = queued_head {
        let trace = std::fs::read_to_string(&delivery_trace).unwrap_or_default();
        assert_eq!(
            trace.lines().collect::<Vec<_>>(),
            [
                "--root",
                env.project_root.to_str().unwrap(),
                "message",
                "deliver",
                "--message-id",
                records[0].message_id.as_str(),
            ],
            "a resumed lazy wrapper must spawn exactly its queued head after binding"
        );
        for record in records {
            store
                .cancel_message(
                    &record.message_id,
                    &workspace.session_name,
                    "test trigger observed",
                )
                .unwrap();
        }
    }

    let started = observe(
        "TurnStarted",
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    rimz::harness::run::record_lifecycle(
        store.paths(),
        &run.run_id,
        kind.as_str(),
        &started,
        None,
        || None,
    )
    .unwrap();
    let reopened = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(reopened.status, rimz::store::run::RunStatus::Running);
    assert_eq!(reopened.follow_ups, run.follow_ups + 1);
    let child = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.agent_id == session_id)
        .unwrap();
    let queued = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &child,
        "follow up after this turn".into(),
        rimz::store::message::DeliveryGate::Done,
    );
    let later = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &child,
        "later follow up".into(),
        rimz::store::message::DeliveryGate::Done,
    )
    .with_not_before(Some(jiff::Timestamp::now() + Duration::from_secs(3600)));
    if case == ResumeExecCleanupCase::QueuedOnExit {
        for record in [&queued, &later] {
            store
                .queue_message(record, &workspace.session_name)
                .unwrap();
        }
    }
    let duty_count = || {
        std::fs::read_to_string(&duty_marker)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };
    let duties_before = duty_count();
    let ended = observe(
        "TurnEnded",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    rimz::harness::run::record_lifecycle(
        store.paths(),
        &run.run_id,
        kind.as_str(),
        &ended,
        None,
        || None,
    )
    .unwrap();
    rimz::harness::run::report::join_and_settle_digest(
        &store,
        &workspace.session_name,
        &run.run_id,
        None,
        "test parent received answer",
    )
    .unwrap();
    if matches!(
        case,
        ResumeExecCleanupCase::Reopened | ResumeExecCleanupCase::QueuedHeadTrigger
    ) {
        let (tx, reads) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(tx).unwrap();
        watcher
            .watch(&store.paths().runs_dir, notify::RecursiveMode::NonRecursive)
            .unwrap();
        let mut last_duty_count = duties_before;
        let mut duty_seen = false;
        let mut post_duty_opens = 0;
        let duty_running = |wrapper_pid: u32| {
            rimz::proc::children(wrapper_pid).into_iter().any(|pid| {
                rimz::proc::argv(pid).is_some_and(|argv| {
                    argv.windows(2)
                        .any(|pair| pair == ["agents", "supervise-duty"])
                })
            })
        };
        while !(duty_seen && !duty_running(wrapper.id()) && post_duty_opens >= 5) {
            assert!(
                wrapper.try_wait().unwrap().is_none(),
                "wrapper must linger after completion and join rather than self-cleaning up early"
            );
            assert!(
                Instant::now() < deadline,
                "receipt duty did not run after completion (duty_seen={duty_seen}, post_duty_opens={post_duty_opens})"
            );
            let current_duties = duty_count();
            if current_duties > last_duty_count {
                last_duty_count = current_duties;
                duty_seen = true;
                post_duty_opens = 0;
            }
            match reads.recv_timeout(Duration::from_millis(50)) {
                Ok(event) => {
                    let event = event.unwrap();
                    if duty_seen
                        && !duty_running(wrapper.id())
                        && matches!(
                            event.kind,
                            notify::EventKind::Access(notify::event::AccessKind::Open(_))
                        )
                        && event.paths.contains(&run_file)
                    {
                        post_duty_opens += 1;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => panic!("run watcher disconnected: {error}"),
            }
        }
        drop(watcher);
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "wrapper must remain alive lingering after the receipt duty finished"
        );
    }
    let provider_pid = rimz::harness::run::load(store.paths(), &run.run_id)
        .unwrap()
        .provider_pid
        .unwrap();
    assert!(rimz::child_process::signal_process_term(provider_pid, None));
    while wrapper.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "wrapper did not exit after provider terminated"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let lifecycle = store
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload)
                if payload.observation.agent_id.as_ref() == Some(&session_id) =>
            {
                payload.event_name
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let resumed = lifecycle
        .iter()
        .position(|name| name == "rimz.agent-resumed")
        .unwrap();
    assert_eq!(
        &lifecycle[resumed..],
        [
            "rimz.agent-resumed",
            "TurnStarted",
            "TurnEnded",
            "rimz.agent-ended"
        ],
        "resumed child must stay live through its reopened turn before ending"
    );
    if case != ResumeExecCleanupCase::QueuedOnExit {
        return;
    }
    let panes = env.write_pane_fixture(&[]);
    env.rimz()
        .args(["message", "sweep"])
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .assert()
        .success();
    let history = store.list_message_history().unwrap();
    for record in [&queued, &later] {
        let archived = history
            .iter()
            .find(|row| row.message_id == record.message_id)
            .expect("ended receiver message archived");
        assert_eq!(
            archived.status,
            rimz::store::message::MessageStatus::Archived
        );
        assert_eq!(
            archived.last_error.as_deref(),
            Some("receiver ended; rimz message @otter resumes it")
        );
    }
    env.rimz()
        .args(["message", "show", queued.message_id.as_str()])
        .assert()
        .success()
        .stdout(contains("receiver ended; rimz message @otter resumes it"));
}

#[cfg(unix)]
#[test]
fn shell_rc_env_reaches_the_spawned_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(
        &env,
        "rimz-test-sh",
        &[("RIMZ_TEST_RC_MARKER", "from-shell")],
    );
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-shell.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex shell rc launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == "RIMZ_TEST_RC_MARKER=from-shell"),
        "agent process env misses the shell rc marker:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn bashrc_path_reaches_the_spawned_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_bash_shell(&env);
    let shim_dir = write_env_dump_shim(&env, "codex");
    std::fs::write(
        env.home_root.join(".bashrc"),
        format!(
            "export PATH='{}':\"$PATH\"\nexport RIMZ_TEST_BASHRC_MARKER=from-bashrc\n",
            shim_dir.display()
        ),
    )
    .expect("write bashrc");
    let dump = env.home_root.join("codex-bashrc.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("SHELL", &shell)
        .env("PATH", "/usr/bin:/bin")
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex bashrc launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == "RIMZ_TEST_BASHRC_MARKER=from-bashrc"),
        "agent process env misses the bashrc marker:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn adapter_preserves_agent_view_shell_env() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(
        &env,
        "rimz-test-sh",
        &[("CLAUDE_CODE_DISABLE_AGENT_VIEW", "0")],
    );
    let shim_dir = write_env_dump_shim(&env, "claude");
    let dump = env.home_root.join("claude-shell.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("claude", None)))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("claude agent-view env launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == "CLAUDE_CODE_DISABLE_AGENT_VIEW=0"),
        "claude launch env did not preserve the shell value:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn trusted_agent_env_overrides_shell_rc_env() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"codex\"\nenv = { RIMZ_TEST_CONFIGURED = \"trusted\" }\n",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[("RIMZ_TEST_CONFIGURED", "rc")]);
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-trusted-shell.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex trusted env launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == "RIMZ_TEST_CONFIGURED=trusted"),
        "trusted launch env did not override the shell rc value:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn real_login_shell_hides_inherited_provider_path_unless_trusted() {
    let env = Env::new();
    env.record(&env.project_root);
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-real-login.env");
    let inherited_path = path_with_front(&shim_dir);

    let refused = env
        .rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("PATH", &inherited_path)
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .bounded_output()
        .expect("run codex through the scrubbed /bin/sh login shell");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(rimz::agents::capabilities::SESSION_STEP_REFUSED),
        "real login shell must refuse a stand-in only on inherited PATH; status={} stderr:\n{stderr}",
        refused.status,
    );
    assert!(
        stderr
            .lines()
            .any(|line| line == "rimz: cannot find `codex` on PATH"),
        "expected missing-provider refusal on stderr:\n{stderr}",
    );
    assert!(
        !dump.exists(),
        "stand-in must not run when hidden by the login profile",
    );

    let config = toml::to_string(&serde_json::json!({
        "agents": [{
            "name": "codex",
            "env": { "PATH": inherited_path.to_str().expect("UTF-8 PATH") },
        }],
    }))
    .expect("serialize trusted provider PATH");
    env.write_config(&env.project_root, &config);
    env.rimz().args(["trust", "grant"]).assert().success();

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("PATH", &inherited_path)
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex with trusted PATH through real login shell");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == format!("PATH={}", inherited_path.to_string_lossy())),
        "trusted PATH did not reach the stand-in through the real login shell:\n{dumped}",
    );
}

#[cfg(unix)]
#[test]
fn missing_shell_path_falls_back_to_direct_exec() {
    let env = Env::new();
    env.record(&env.project_root);
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-direct.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex direct launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped.lines().any(|line| line == "ARGC=17") && dumped.contains("<system_reminder>"),
        "direct fallback did not run the agent shim:\n{dumped}"
    );
    assert!(dumped.lines().any(|line| line == "ARGV_2=-c"), "{dumped}");
    assert!(
        dumped
            .lines()
            .any(|line| line == "ARGV_3=tui.question_esc_back=false"),
        "{dumped}"
    );
}

fn write_agent_shell_config(env: &Env, shell: &std::path::Path) {
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    std::fs::write(
        config_dir.join("config.toml"),
        format!("[agents]\nshell = \"{}\"\n", shell.display()),
    )
    .expect("write agent shell config");
}

/// The configured shell, not the user's `$SHELL`, runs the agent: its rc file
/// reaches the provider, which sees the shell under both names, and the
/// user's own shell survives for shell panes a nested `rimz` opens.
#[cfg(unix)]
#[test]
fn configured_agent_shell_runs_the_spawned_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    let user_shell = write_fake_login_shell(
        &env,
        "rimz-test-sh",
        &[("RIMZ_TEST_USER_RC_MARKER", "from-user-shell")],
    );
    let agent_shell = write_fake_bash_shell(&env);
    std::fs::write(
        env.home_root.join(".bashrc"),
        "export RIMZ_TEST_BASHRC_MARKER=from-bashrc\n",
    )
    .expect("write bashrc");
    write_agent_shell_config(&env, &agent_shell);
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-agent-shell.env");

    env.rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("SHELL", &user_shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex configured shell launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    for line in [
        format!("SHELL={}", agent_shell.display()),
        format!("CLAUDE_CODE_SHELL={}", agent_shell.display()),
        format!("RIMZ_USER_SHELL={}", user_shell.display()),
        "RIMZ_TEST_BASHRC_MARKER=from-bashrc".to_owned(),
    ] {
        assert!(
            dumped.lines().any(|dumped| dumped == line),
            "agent process env misses {line}:\n{dumped}"
        );
    }
    assert!(
        !dumped.contains("RIMZ_TEST_USER_RC_MARKER"),
        "the user's shell rc ran instead:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn bare_agent_shell_uses_the_saved_path_or_the_exec_path_fallback() {
    for saved in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let shell = write_fake_bash_shell(&env);
        write_agent_shell_config(&env, std::path::Path::new("bash"));
        if saved {
            let record_path = env.state_path_for(&env.project_root).workspace_record;
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
            record["agent_shell"] = serde_json::json!({"name": "bash", "path": shell});
            std::fs::write(record_path, record.to_string()).unwrap();
        }
        let shim = write_env_dump_shim(&env, "codex");
        let dump = env.home_root.join("bare-agent-shell.env");
        let mut command = env.rimz();
        command
            .args(exec_args(&env, &fresh_exec("codex", None)))
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump);
        if !saved {
            command.env(
                "PATH",
                std::env::join_paths(
                    [shell.parent().unwrap().to_path_buf(), shim]
                        .into_iter()
                        .chain(std::env::split_paths(
                            &std::env::var_os("PATH").unwrap_or_default(),
                        )),
                )
                .unwrap(),
            );
        }
        let output = command.bounded_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let dumped = std::fs::read_to_string(dump).unwrap();
        for key in ["SHELL", "CLAUDE_CODE_SHELL"] {
            assert!(
                dumped
                    .lines()
                    .any(|line| line == format!("{key}={}", shell.display())),
                "saved={saved}: {dumped}"
            );
        }
    }
}

/// Unlike an unlaunchable `$SHELL`, which falls back to direct exec, a
/// configured shell is a precondition: the provider never starts.
#[cfg(unix)]
#[test]
fn missing_configured_agent_shell_refuses_the_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    write_agent_shell_config(&env, &env.home_root.join("missing").join("bash"));
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-missing-agent-shell.env");

    let output = env
        .rimz()
        .args(exec_args(&env, &fresh_exec("codex", None)))
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .output()
        .expect("run exec");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[agents] shell") && stderr.contains("does not exist"),
        "{stderr}"
    );
    assert!(!dump.exists(), "the provider started");
}

/// An invalid explicit `--new-pane` (here a multi-cell layout) refuses the
/// whole launch before any side effect, so it leaves no provisional store rows
/// and never creates the requested worktree. Resolution runs ahead of the
/// live-session probe, so the rejection needs neither a running room nor a mux.
#[cfg(unix)]
#[test]
fn invalid_new_pane_refuses_an_agents_launch_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);

    env.rimz()
        .args(["agents", "claude,codex", "--worktree=wt-a", "--new-pane"])
        .assert()
        .failure()
        .stderr(contains("single agent cell"));

    assert!(
        !env.home_root
            .join("project-worktrees")
            .join("wt-a")
            .exists(),
        "a rejected --new-pane must not create the worktree",
    );
    assert!(
        !env.state_path_for(&env.project_root).events_log.exists(),
        "a rejected --new-pane must not append launch events",
    );
}

#[cfg(unix)]
#[test]
fn supervised_worktree_launch_refuses_a_live_lane_name() {
    assert_worktree_launch_lane_admission(
        &["agents", "claude", "-p", "hi", "-w", "demo"],
        "demo",
        false,
    );
}

#[cfg(unix)]
#[test]
fn interactive_worktree_launch_refuses_a_live_lane_name() {
    assert_worktree_launch_lane_admission(&["agents", "claude", "-w", "demo"], "demo", false);
}

#[cfg(unix)]
#[test]
fn worktree_launch_checks_the_dashed_lane_name() {
    assert_worktree_launch_lane_admission(
        &["agents", "claude", "-p", "hi", "-w", "feat/demo"],
        "feat-demo",
        false,
    );
}

#[cfg(unix)]
#[test]
fn worktree_launch_reuses_an_existing_tree_despite_a_live_lane() {
    assert_worktree_launch_lane_admission(
        &["agents", "claude", "-p", "hi", "-w", "demo", "--existing"],
        "demo",
        true,
    );
}

#[cfg(unix)]
#[test]
fn team_worktree_launch_refuses_a_live_lane_name() {
    assert_worktree_launch_lane_admission(&["teams", "solo", "-w", "demo"], "demo", false);
}

#[cfg(unix)]
#[test]
fn team_worktree_launch_warns_and_continues_when_origin_is_offline() {
    use crate::common::git::git;

    let env = team_worktree_launch_env();
    git(
        &env.project_root,
        &[
            "remote",
            "add",
            "origin",
            env.home_root.join("missing.git").to_str().unwrap(),
        ],
    );
    let output = launch_team_worktree(&env, &["teams", "solo", "-w", "demo"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: could not fetch origin/main for the worktree"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("warning: could not fetch").count(), 1);
    assert!(output.status.success(), "{stderr}");
    assert!(env.home_root.join("project-worktrees/demo").exists());
}

#[cfg(unix)]
#[test]
fn team_worktree_launch_doorways_cut_from_the_remote_tip() {
    use crate::common::git::{git, git_stdout};

    for args in [
        vec!["teams", "solo", "-w", "demo"],
        vec!["teams", "launch", "solo", "-w", "demo"],
        vec!["agents", "solo", "-w", "demo"],
        vec!["agents", "solo.lead", "-w", "demo"],
        vec![
            "agents",
            "solo.lead",
            "complete the work",
            "--stay",
            "false",
            "--report=false",
            "-w",
            "demo",
        ],
    ] {
        let env = team_worktree_launch_env();
        let origin = env.home_root.join("origin.git");
        git(
            &env.project_root,
            &["clone", "--bare", ".", origin.to_str().unwrap()],
        );
        git(
            &env.project_root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        let tip = git_stdout(
            &origin,
            &[
                "-c",
                "user.email=rimz@example.test",
                "-c",
                "user.name=RimZ Test",
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "upstream",
            ],
        );
        git(&origin, &["update-ref", "refs/heads/main", &tip]);
        let output = launch_team_worktree(&env, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {stderr}");
        let tree = env.home_root.join("project-worktrees/demo");
        assert_eq!(git_stdout(&tree, &["rev-parse", "HEAD"]), tip, "{args:?}");
        assert_eq!(
            git_stdout(&env.project_root, &["rev-parse", "origin/main"]),
            tip
        );
        assert!(!crate::common::git::git_succeeds(
            &tree,
            &["config", "branch.demo.remote"]
        ));
    }
}

#[cfg(unix)]
#[test]
fn solo_worktree_launch_cuts_from_the_remote_tip_only_with_from_trunk() {
    use crate::common::git::{git, git_stdout};

    for (args, from_tip) in [
        (
            vec!["agents", "launch", "worker", "-w", "demo", "--from-trunk"],
            true,
        ),
        (
            vec![
                "agents",
                "worker",
                "complete the work",
                "--stay",
                "false",
                "--report=false",
                "-w",
                "demo",
                "--from-trunk",
            ],
            true,
        ),
        (vec!["agents", "launch", "worker", "-w", "demo"], false),
    ] {
        let env = team_worktree_launch_env();
        let origin = env.home_root.join("origin.git");
        git(
            &env.project_root,
            &["clone", "--bare", ".", origin.to_str().unwrap()],
        );
        git(
            &env.project_root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        let head = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
        let tip = git_stdout(
            &origin,
            &[
                "-c",
                "user.email=rimz@example.test",
                "-c",
                "user.name=RimZ Test",
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "upstream",
            ],
        );
        git(&origin, &["update-ref", "refs/heads/main", &tip]);
        let output = launch_team_worktree(&env, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {stderr}");
        let tree = env.home_root.join("project-worktrees/demo");
        let expected = if from_tip { &tip } else { &head };
        assert_eq!(
            &git_stdout(&tree, &["rev-parse", "HEAD"]),
            expected,
            "{args:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn from_trunk_launch_warns_and_continues_when_origin_is_offline() {
    use crate::common::git::git;

    let env = team_worktree_launch_env();
    git(
        &env.project_root,
        &[
            "remote",
            "add",
            "origin",
            env.home_root.join("missing.git").to_str().unwrap(),
        ],
    );
    let output = launch_team_worktree(
        &env,
        &["agents", "launch", "worker", "-w", "demo", "--from-trunk"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: could not fetch origin/main for the worktree"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("warning: could not fetch").count(), 1);
    assert!(output.status.success(), "{stderr}");
    assert!(env.home_root.join("project-worktrees/demo").exists());
}

#[cfg(unix)]
pub(crate) fn team_worktree_launch_env() -> Env {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "solo",
        "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    env
}

#[cfg(unix)]
pub(crate) fn launch_team_worktree(env: &Env, args: &[&str]) -> std::process::Output {
    let shim = write_env_dump_shim(env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    env.rimz().args(["--mux", "zellij"]).args(args)
        .env("SHELL", write_fake_login_shell(env, "rimz-test-sh", &[]))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("agent-env"))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#)
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", format!("{} [Created 1s ago]\n", workspace.session_name))
        .bounded_output().unwrap()
}

/// One profile is one cell, so a flagged launch into a closed worktree holding its recorded
/// agent takes the entry check: the refusal names no resume, and its `--existing` command keeps
/// the flag.
#[cfg(unix)]
#[test]
fn subagent_profile_launch_into_a_closed_worktree_refuses_with_existing_and_no_resume() {
    let env = team_worktree_launch_env();
    crate::common::write_definition(
        &env,
        "subagents",
        "scout",
        "description: Scout\nharness: claude\ntools: []",
        "",
    );
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    for (signal, source) in [
        (LifecycleSignal::Registered, "test"),
        (LifecycleSignal::Ended, "rimz.agent-ended"),
    ] {
        let mut observation = AgentLifecycleObservation::new(Some("closed-scout".into()), signal);
        observation.worktree_path = Some(tree.display().to_string());
        observation.launch = LaunchParams {
            profile: Some("scout".to_owned()),
            profile_scope: Some(rimz::config::effective::ProfileScope::Subagents),
            lane: Some(rimz::worktree::own_lane(&env.project_root, &tree)),
            ..LaunchParams::default()
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                source,
                &observation,
            ))
            .unwrap();
    }
    let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
    for (args, command) in [
        (
            vec!["agents", "scout", "--subagent-profile", "-w", "demo"],
            "launch fresh with `rimz agents scout --subagent-profile -w demo --existing`",
        ),
        (
            vec![
                "agents",
                "scout",
                "--subagent-profile",
                "-p",
                "ship",
                "-w",
                "demo",
                "--timeout",
                "1s",
            ],
            "launch fresh with `rimz agents scout --subagent-profile -p -w demo --existing ship`",
        ),
    ] {
        let output = launch_team_worktree(&env, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("worktree `demo` has work in progress; {command}")),
            "{stderr}"
        );
        assert!(!stderr.contains("--continue"), "{stderr}");
        assert!(!stderr.contains("resume with"), "{stderr}");
        assert_eq!(
            serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
            before
        );
    }
}

/// A tree holding work, an uncommitted file or a commit only it has, refuses entry unless
/// `--existing` is passed, leaving the tree and roster as they were.
#[cfg(unix)]
#[test]
fn existing_worktree_entry_refusals_leave_checkout_and_roster_untouched() {
    let cases = [
        (
            vec!["agents", "claude", "-w", "demo"],
            1,
            "rimz agents claude -w demo --existing",
            true,
        ),
        (
            vec!["agents", "claude", "-w", "demo"],
            1,
            "rimz agents claude -w demo --existing",
            false,
        ),
        (
            vec![
                "agents",
                "claude",
                "-p",
                "ship",
                "-w",
                "demo",
                "--timeout",
                "1s",
            ],
            2,
            "rimz agents claude -p -w demo --existing ship",
            true,
        ),
        (
            vec!["teams", "solo#demo"],
            1,
            "rimz teams 'solo#demo' --existing",
            false,
        ),
        (
            vec!["agents", "solo.lead", "-w", "demo"],
            1,
            "rimz agents solo.lead -w demo --existing",
            true,
        ),
        (
            vec![
                "agents",
                "solo.lead",
                "-p",
                "ship",
                "-w",
                "demo",
                "--timeout",
                "1s",
            ],
            2,
            "rimz agents solo.lead -p -w demo --existing ship",
            true,
        ),
        (
            vec![
                "message",
                "@claude",
                "ship",
                "--create",
                "--worktree",
                "demo",
            ],
            1,
            "rimz agents claude -w demo --existing ship",
            true,
        ),
    ];
    let observed = cases.map(|(args, exit, command, uncommitted)| {
        use crate::common::git::git;
        let env = team_worktree_launch_env();
        env.rimz()
            .args(["worktree", "new", "demo"])
            .assert()
            .success();
        let tree = env.home_root.join("project-worktrees/demo");
        crate::common::trust_claude_project(&env, &tree);
        std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
        if !uncommitted {
            git(&tree, &["add", "unfinished.txt"]);
            git(&tree, &["commit", "-q", "-m", "unfinished"]);
        }
        let before = rimz::worktree::read_marker_for_worktree(&tree)
            .unwrap()
            .unwrap();
        let output = launch_team_worktree(&env, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let after = rimz::worktree::read_marker_for_worktree(&tree).unwrap();
        let state = if uncommitted {
            "1 uncommitted file; landed on main"
        } else {
            "0 uncommitted files; not landed (1 commit ahead of main)"
        };
        let correct = output.status.code() == Some(exit)
            && stderr.contains(&format!(
                "worktree `demo` has work in progress; launch fresh with `{command}`\n"
            ))
            && stderr.contains("last agent activity: none recorded")
            && stderr.contains(state)
            && !stderr.contains("rimz worktree remove demo")
            && env.store().snapshot_cached().unwrap().agents.is_empty()
            && after.is_some_and(|after| after.created_at == before.created_at)
            && std::fs::read_to_string(tree.join("unfinished.txt")).unwrap() == "keep this\n";
        (correct, stderr.into_owned())
    });
    assert!(
        observed.iter().all(|(correct, _)| *correct),
        "{observed:#?}"
    );
}

/// A tree that holds no work, as `rimz worktree new` leaves it, is entered without asking by a
/// single agent and by a team with no cohort there, with new sessions and the tree kept.
#[cfg(unix)]
#[test]
fn existing_worktree_without_work_is_entered_without_asking() {
    for (args, notice) in [
        (
            vec!["agents", "claude", "-w", "demo"],
            "launching `claude` fresh in worktree `demo`",
        ),
        (
            vec!["teams", "solo#demo"],
            "launching team `solo` fresh in worktree `demo`",
        ),
    ] {
        let env = team_worktree_launch_env();
        env.rimz()
            .args(["worktree", "new", "demo"])
            .assert()
            .success();
        let tree = env.home_root.join("project-worktrees/demo");
        crate::common::trust_claude_project(&env, &tree);
        let before = rimz::worktree::read_marker_for_worktree(&tree)
            .unwrap()
            .unwrap();
        let output = launch_team_worktree(&env, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {stderr}");
        assert!(stderr.contains(notice), "{args:?}: {stderr}");
        assert!(!env.store().snapshot_cached().unwrap().agents.is_empty());
        assert_eq!(
            rimz::worktree::read_marker_for_worktree(&tree)
                .unwrap()
                .unwrap()
                .created_at,
            before.created_at
        );
    }
}

/// A tree `rimz worktree new --from-pr` made is entered without `--existing` while its `HEAD` is
/// the PR head, whichever way it was checked out: same-repository, fork, review-only, or external
/// after `--allow-external`. A commit only the tree has makes each refuse until `--existing` is
/// passed.
#[cfg(unix)]
#[test]
fn a_pr_tree_at_its_head_is_entered_without_asking() {
    use crate::common::git::{git, publish_pr_ref, publish_pr_ref_without_branch};
    if crate::common::git::git_missing() {
        return;
    }
    let same_repo = crate::common::gh_same_repo_head();
    let agent = ["agents", "claude", "-w"];
    let cases = [
        (
            "same-repository",
            true,
            same_repo,
            &["--from-pr", "1"][..],
            "pr-1",
            &["teams", "solo", "-w"][..],
        ),
        (
            "fork",
            true,
            crate::common::gh_fork_head(),
            &["--from-pr", "1"],
            "pr-1",
            &agent,
        ),
        (
            "review-only",
            true,
            same_repo,
            &["--from-pr", "1", "--branch", "review"],
            "pr-1",
            &agent,
        ),
        (
            "external",
            false,
            same_repo,
            &["review/x", "--from-pr", "1", "--allow-external"],
            "review/x",
            &agent,
        ),
    ];
    let observed = cases.map(
        |(kind, branch_on_origin, forge_head, checkout, name, launch)| {
            let env = team_worktree_launch_env();
            if branch_on_origin {
                publish_pr_ref(&env, "refs/pull/1/head");
            } else {
                publish_pr_ref_without_branch(&env, "refs/pull/1/head");
            }
            crate::common::git::configure_github_origin_rewrite(&env);
            let forge = crate::common::write_gh_pr_head_shim(&env, forge_head);
            env.rimz()
                .args(["worktree", "new"])
                .args(checkout)
                .env("PATH", path_with_front(&forge))
                .assert()
                .success();
            let tree_name = name.replace('/', "-");
            let tree = env.home_root.join("project-worktrees").join(&tree_name);
            crate::common::trust_claude_project(&env, &tree);
            let launch = [launch, &[name]].concat();
            let (fresh, notice) = if launch[0] == "teams" {
                (
                    format!("rimz teams 'solo#{tree_name}' --existing"),
                    format!("launching team `solo` fresh in worktree `{tree_name}`"),
                )
            } else {
                (
                    format!("rimz agents claude -w {tree_name} --existing"),
                    format!("launching `claude` fresh in worktree `{tree_name}`"),
                )
            };
            std::fs::write(tree.join("unpushed.txt"), "local\n").unwrap();
            git(&tree, &["add", "unpushed.txt"]);
            git(&tree, &["commit", "-q", "-m", "unpushed"]);
            let refused = launch_team_worktree(&env, &launch);
            let refused_stderr = String::from_utf8_lossy(&refused.stderr).into_owned();
            let refused_ok = refused.status.code() == Some(1)
                && refused_stderr.contains(&format!(
                    "worktree `{tree_name}` has work in progress; launch fresh with `{fresh}`\n"
                ))
                && env.store().snapshot_cached().unwrap().agents.is_empty();
            git(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
            let entered = launch_team_worktree(&env, &launch);
            let entered_stderr = String::from_utf8_lossy(&entered.stderr).into_owned();
            let entered_ok = entered.status.success()
                && entered_stderr.contains(&notice)
                && !entered_stderr.contains("work in progress");
            (
                kind,
                refused_ok && entered_ok,
                refused_stderr,
                entered_stderr,
            )
        },
    );
    assert!(
        observed.iter().all(|(_, correct, _, _)| *correct),
        "{observed:#?}"
    );
}

#[cfg(unix)]
#[test]
fn existing_flag_enters_existing_worktree_without_reseeding() {
    let env = team_worktree_launch_env();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
    let before = rimz::worktree::read_marker_for_worktree(&tree)
        .unwrap()
        .unwrap();
    let output = launch_team_worktree(&env, &["agents", "claude", "-w", "demo", "--existing"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("launching `claude` fresh in worktree `demo`"),
        "{stderr}"
    );
    assert_eq!(
        rimz::worktree::read_marker_for_worktree(&tree)
            .unwrap()
            .unwrap()
            .created_at,
        before.created_at
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("unfinished.txt")).unwrap(),
        "keep this\n"
    );
    assert!(!env.store().snapshot_cached().unwrap().agents.is_empty());
}

/// `-w NAME --existing` when no tree named NAME exists creates the tree and launches.
#[cfg(unix)]
#[test]
fn existing_flag_creates_a_missing_worktree_and_launches() {
    let env = team_worktree_launch_env();
    let tree = env.home_root.join("project-worktrees/brand-new");
    assert!(!tree.exists());
    crate::common::trust_claude_project(&env, &tree);
    let output = launch_team_worktree(
        &env,
        &["agents", "claude", "-w", "brand-new", "--existing", "ship"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        tree.is_dir(),
        "expected worktree created at {}",
        tree.display()
    );
    assert!(
        rimz::worktree::read_marker_for_worktree(&tree)
            .unwrap()
            .is_some(),
        "expected RimZ worktree marker"
    );
    assert!(!env.store().snapshot_cached().unwrap().agents.is_empty());
}

/// A closed team cohort in a tree holding no work is entered with new sessions and no flag;
/// once the tree holds work, both a regular launch and a loop fire refuse with the facts,
/// resume command, and `--existing` command without touching checkout or roster, and `--existing`
/// enters it. A single-agent loop fire still skips the entry check.
#[cfg(unix)]
#[test]
fn closed_team_cohort_and_loop_fire_follow_the_holds_work_rule() {
    let env = team_worktree_launch_env();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    let workspace = env.resolve_workspace(&env.project_root);
    let seed_closed_solo = |id: &str| {
        for (signal, source) in [
            (LifecycleSignal::Registered, "test"),
            (LifecycleSignal::Ended, "rimz.agent-ended"),
        ] {
            let mut observation = AgentLifecycleObservation::new(Some(id.into()), signal);
            observation.worktree_path = Some(tree.display().to_string());
            observation.launch = LaunchParams {
                profile: Some("worker".to_owned()),
                team: Some("solo".to_owned()),
                role: Some("lead".to_owned()),
                lane: Some(rimz::worktree::own_lane(&env.project_root, &tree)),
                ..LaunchParams::default()
            };
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    source,
                    &observation,
                ))
                .unwrap();
        }
    };
    let launch_under_fire = |args: &[&str]| {
        let shim = write_env_dump_shim(&env, "claude");
        let fire = rimz::ids::FireId::new(&rimz::ids::TaskId::new());
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &workspace.session_name,
            serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
        );
        env.rimz()
            .args(["--mux", "zellij"])
            .args(args)
            .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("agent-env"))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
                "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_LOOP_TASK", "nightly")
            .env("RIMZ_LOOP_FIRE", fire.as_str())
            .bounded_output()
            .unwrap()
    };

    seed_closed_solo("closed-solo-1");

    // 1. Clean tree with a closed cohort: entered without `--existing`!
    let clean_open = launch_team_worktree(&env, &["teams", "solo#demo"]);
    let clean_stderr = String::from_utf8_lossy(&clean_open.stderr);
    assert!(clean_open.status.success(), "{clean_stderr}");
    assert!(
        clean_stderr.contains("launching team `solo` fresh in worktree `demo`"),
        "{clean_stderr}"
    );

    // End the newly launched member so the cohort is closed again.
    for agent in env.store().snapshot_cached().unwrap().agents.iter() {
        if agent.ended_at.is_none() {
            let mut observation = AgentLifecycleObservation::new(
                Some(agent.agent_id.clone()),
                LifecycleSignal::Ended,
            );
            observation.worktree_path = agent.worktree_path.clone();
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    agent.kind.as_str(),
                    "rimz.agent-ended",
                    &observation,
                ))
                .unwrap();
        }
    }

    // 2. Dirty tree with a closed cohort: both normal launch and loop fire refuse without
    // `--existing`, listing resume and `--existing` commands and leaving roster untouched.
    std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
    let before = serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap();
    for (label, output) in [
        ("human", launch_team_worktree(&env, &["teams", "solo#demo"])),
        (
            "loop-fire",
            launch_under_fire(&["teams", "launch", "solo", "-w", "demo"]),
        ),
    ] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
        assert!(
            stderr.contains(
                "worktree `demo` has work in progress; resume with `rimz teams resume 'solo#demo'`, or launch fresh with `rimz teams 'solo#demo' --existing`\n"
            ),
            "{label}: {stderr}"
        );
        assert!(
            !stderr.contains("rimz worktree remove demo"),
            "{label}: {stderr}"
        );
        assert_eq!(
            serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
            before,
            "{label}: roster changed on refusal"
        );
    }

    // 2b. A single team seat into the dirty closed cohort prints seat commands, never the whole
    // team's, and leaves the roster untouched.
    let seat_refused = launch_team_worktree(&env, &["agents", "solo.lead", "-w", "demo"]);
    let seat_refused_stderr = String::from_utf8_lossy(&seat_refused.stderr);
    assert_eq!(seat_refused.status.code(), Some(1), "{seat_refused_stderr}");
    assert!(
        seat_refused_stderr.contains(
            "worktree `demo` has work in progress; resume with `rimz agents solo.lead -w demo --continue`, or launch fresh with `rimz agents solo.lead -w demo --existing`\n"
        ),
        "{seat_refused_stderr}"
    );
    assert!(
        !seat_refused_stderr.contains("rimz teams"),
        "{seat_refused_stderr}"
    );
    assert_eq!(
        serde_json::to_value(env.store().snapshot_cached().unwrap().agents).unwrap(),
        before,
        "seat refusal changed roster"
    );

    // 3. Single-agent loop fire skips the entry check even while the tree holds work.
    let agent_fire = launch_under_fire(&["agents", "claude", "-w", "demo"]);
    let agent_fire_stderr = String::from_utf8_lossy(&agent_fire.stderr);
    assert!(agent_fire.status.success(), "{agent_fire_stderr}");

    // 4. Single team seat with `--existing` enters the dirty closed cohort naming the seat spec.
    let seat_enter =
        launch_team_worktree(&env, &["agents", "solo.lead", "-w", "demo", "--existing"]);
    let seat_enter_stderr = String::from_utf8_lossy(&seat_enter.stderr);
    assert!(seat_enter.status.success(), "{seat_enter_stderr}");
    assert!(
        seat_enter_stderr.contains("launching `solo.lead` fresh in worktree `demo`"),
        "{seat_enter_stderr}"
    );
    for agent in env.store().snapshot_cached().unwrap().agents.iter() {
        if agent.ended_at.is_none() && agent.team.as_deref() == Some("solo") {
            let mut observation = AgentLifecycleObservation::new(
                Some(agent.agent_id.clone()),
                LifecycleSignal::Ended,
            );
            observation.worktree_path = agent.worktree_path.clone();
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    agent.kind.as_str(),
                    "rimz.agent-ended",
                    &observation,
                ))
                .unwrap();
        }
    }

    // 5. Team loop fire with `--existing` enters the dirty closed cohort.
    let team_fire = launch_under_fire(&["teams", "launch", "solo", "-w", "demo", "--existing"]);
    let team_fire_stderr = String::from_utf8_lossy(&team_fire.stderr);
    assert!(team_fire.status.success(), "{team_fire_stderr}");
    assert!(
        team_fire_stderr.contains("launching team `solo` fresh in worktree `demo`"),
        "{team_fire_stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("unfinished.txt")).unwrap(),
        "keep this\n"
    );
}

#[cfg(unix)]
#[test]
fn an_occupied_worktree_still_launches_without_an_entry_prompt() {
    let env = team_worktree_launch_env();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/demo");
    std::fs::create_dir(tree.join("src")).unwrap();
    crate::common::trust_claude_project(&env, &tree);
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "test",
            &AgentLifecycleObservation {
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_3",
                )),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "occupant",
                    std::process::id(),
                    None,
                )),
                worktree_path: Some(tree.join("src").display().to_string()),
                ..AgentLifecycleObservation::new(
                    Some("occupant".into()),
                    LifecycleSignal::Registered,
                )
            },
        ))
        .unwrap();
    let output = launch_team_worktree(&env, &["agents", "claude", "-w", "demo"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("--existing"), "{stderr}");
    assert_eq!(env.store().snapshot_cached().unwrap().agents.len(), 2);
}

#[cfg(unix)]
#[test]
fn unreadable_existing_worktree_status_refuses_before_launching() {
    let env = team_worktree_launch_env();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    let bin = write_env_dump_shim(&env, "claude");
    let git = which::which("git").unwrap();
    crate::common::write_path_shim(
        &bin,
        "git",
        &format!(
            "for entry_arg in \"$@\"; do\n if [ \"$entry_arg\" = status ]; then echo 'entry status failed' >&2; exit 1; fi\ndone\nexec {} \"$@\"",
            shlex::try_quote(git.to_str().unwrap()).unwrap()
        ),
    );
    let output = launch_team_worktree(&env, &["agents", "claude", "-w", "demo"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success()
            && stderr.contains("status --porcelain")
            && stderr.contains("entry status failed"),
        "{stderr}"
    );
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert!(tree.exists());
}

#[cfg(unix)]
fn assert_worktree_launch_lane_admission(args: &[&str], lane: &str, reuse: bool) {
    let env = Env::new();
    if !init_launch_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "solo",
        "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    if reuse {
        env.rimz()
            .args(["worktree", "new", lane])
            .assert()
            .success();
    }
    crate::channel::register_idle_lane_agent(&env, "sess-lane", lane, None);
    let before_events = env.read_events().len();
    let output = env.rimz().args(args).output().expect("launch");
    let stderr = String::from_utf8_lossy(&output.stderr);
    if reuse {
        assert!(!stderr.contains("held by live agents"), "{stderr}");
        return;
    }
    assert!(!output.status.success());
    assert!(
        stderr.contains(&format!("channel `{lane}` is held by live agents")),
        "{stderr}"
    );
    assert!(!env.home_root.join("project-worktrees").join(lane).exists());
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    assert_eq!(snapshot.agents.len(), 1);
    assert_eq!(snapshot.agents[0].agent_id.as_str(), "sess-lane");
    assert_eq!(env.read_events().len(), before_events);
    let worktrees = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&env.project_root)
        .output()
        .expect("list worktrees");
    assert!(worktrees.status.success());
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout)
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
}

#[cfg(unix)]
#[test]
fn unreadable_machine_config_blocks_worktree_launch_before_store_events() {
    let env = Env::new();
    env.record(&env.project_root);
    if !init_launch_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    let config = env.rimz_home().join("config.toml");
    std::fs::write(
        &config,
        "[agents.worktree.hooks]\ncreated = touch HOOKRAN\n",
    )
    .unwrap();
    env.rimz()
        .args(["agents", "claude,codex", "--new-pane"])
        .assert()
        .failure()
        .stderr(contains("cannot launch"))
        .stderr(contains("TOML error"))
        .stderr(contains(config.display().to_string()))
        .stderr(contains("rimz config get"))
        .stderr(contains("rimz: warning:").not());
    for args in [
        vec!["agents", "claude", "-p", "test hook", "-w", "demo"],
        vec!["agents", "claude", "-w", "demo", "--existing"],
    ] {
        env.rimz()
            .args(args)
            .assert()
            .failure()
            .stderr(contains("cannot launch"))
            .stderr(contains("TOML error"))
            .stderr(contains(config.display().to_string()))
            .stderr(contains("rimz config get"))
            .stderr(contains("rimz: warning:").not());
        assert!(!env.state_path_for(&env.project_root).events_log.exists());
        assert!(!env.home_root.join("project-worktrees").exists());
    }
}

#[cfg(unix)]
#[test]
fn unreadable_core_config_refuses_non_worktree_launches_before_store_events() {
    let env = Env::new();
    env.record(&env.project_root);
    let agents_dir = env.rimz_home().join("agents");
    let subagents_dir = env.rimz_home().join("subagents");
    let teams_dir = env.rimz_home().join("teams");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::create_dir_all(&subagents_dir).unwrap();
    std::fs::create_dir_all(&teams_dir).unwrap();
    std::fs::write(
        agents_dir.join("custom-worker.md"),
        "---\nkind: claude\n---\n",
    )
    .unwrap();
    std::fs::write(
        subagents_dir.join("custom-helper.md"),
        "---\nkind: claude\n---\n",
    )
    .unwrap();
    std::fs::write(
        teams_dir.join("custom-team.md"),
        "---\nlayout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: custom-worker, owns: [Build]}\n---\nWork.\n",
    )
    .unwrap();
    let config = env.rimz_home().join("config.toml");

    for (label, text, expected_detail) in [
        ("toml error", "[agents\n", "TOML error"),
        (
            "malformed middleware",
            "[middleware]\nlaunch = [\"dir/audit\"]\n",
            "middleware.launch",
        ),
    ] {
        std::fs::write(&config, text).unwrap();
        let cases: &[(&str, &[&str], bool)] = &[
            ("typed layout", &["agents", "claude"], false),
            ("custom agent profile", &["agents", "custom-worker"], false),
            ("supervised print", &["agents", "claude", "-p", "hi"], false),
            ("continue", &["agents", "claude", "--continue"], false),
            (
                "exact resume",
                &["agents", "claude", "--resume=sess-1"],
                false,
            ),
            ("teams shorthand", &["teams", "custom-team"], false),
            ("teams launch", &["teams", "launch", "custom-team"], false),
            ("teams resume", &["teams", "resume", "custom-team"], false),
            (
                "message create",
                &["message", "--create", "@claude", "hi"],
                false,
            ),
            (
                "custom subagent profile",
                &["subagents", "custom-helper", "hi"],
                true,
            ),
        ];
        for &(origin, args, as_agent_caller) in cases {
            let mut cmd = env.rimz();
            if as_agent_caller {
                cmd.env("RIMZ_AGENT_KIND", "claude");
            }
            let output = cmd.args(args).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success(),
                "{label}/{origin} should refuse:\nstdout: {}\nstderr: {stderr}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(
                stderr.contains("cannot launch:")
                    && stderr.contains(expected_detail)
                    && stderr.contains(&config.display().to_string())
                    && stderr.contains("rimz config get"),
                "{label}/{origin} missing refusal details:\n{stderr}"
            );
            assert!(
                !stderr.contains("rimz: warning:"),
                "{label}/{origin} must not print built-in defaults notice ahead of refusal:\n{stderr}"
            );
            assert!(
                !env.state_path_for(&env.project_root).events_log.exists(),
                "{label}/{origin} must not write store events"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn failed_created_hook_blocks_launch_before_store_events() {
    let env = Env::new();
    if !init_launch_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    env.install_agent_hooks("claude");
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[agents]\nisolation = 'host'\n[agents.worktree.hooks]\ncreated = 'echo launch-hook-failed >&2; exit 3'\n").unwrap();
    env.rimz()
        .args(["agents", "claude", "-p", "test hook", "-w", "demo"])
        .assert()
        .failure()
        .stderr(contains("launch-hook-failed"));
    assert!(!env.state_path_for(&env.project_root).events_log.exists());
    assert!(!env.home_root.join("project-worktrees/demo").exists());
}

#[cfg(unix)]
#[test]
fn existing_launch_requires_a_named_worktree_before_side_effects() {
    let env = Env::new();
    for args in [
        vec!["agents", "claude,codex", "--existing"],
        vec!["agents", "claude,codex", "--existing", "-w"],
    ] {
        env.rimz()
            .args(args)
            .assert()
            .failure()
            .stderr(contains("--existing needs a named worktree (-w NAME)"));
    }
    assert!(!env.state_path_for(&env.project_root).events_log.exists());
    assert!(!env.home_root.join("project-worktrees").exists());
}

#[cfg(unix)]
#[test]
fn supervised_unmanaged_worktree_requires_terminal_confirmation() {
    let env = Env::new();
    if !init_launch_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let path = env.home_root.join("project-worktrees/review");
    assert!(
        std::process::Command::new("git")
            .current_dir(&env.project_root)
            .args(["worktree", "add", "-b", "review"])
            .arg(&path)
            .status()
            .expect("add worktree")
            .success()
    );
    env.rimz()
        .args(["agents", "codex", "-p", "review this", "-w", "review"])
        .stdin(std::process::Stdio::null())
        .assert()
        .code(2)
        .stderr(contains("rerun in a terminal to confirm entering it"));
    assert!(
        rimz::worktree::read_marker_for_worktree(&path)
            .expect("marker")
            .is_none()
    );
    assert!(env.store().snapshot().expect("snapshot").agents.is_empty());
}

#[cfg(unix)]
#[test]
fn supervised_cross_repo_worktree_refuses_non_terminal_input() {
    let env = Env::new();
    let current_root = env.home_root.join("current");
    if !init_launch_repo(&env.project_root) || !init_launch_repo(&current_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let room_root = canonical(&env.project_root);
    let current_root = canonical(&current_root);
    let workspace_id = rimz::WorkspaceId::from_project_root(&room_root);

    let expected_room = rimz::theme::fmt::home_relative_path_to(env.home_root.to_str(), &room_root);
    let expected_current =
        rimz::theme::fmt::home_relative_path_to(env.home_root.to_str(), &current_root);
    env.rimz()
        .current_dir(&current_root)
        .env(rimz::workspace::ENV_WORKSPACE_ID, workspace_id.as_str())
        .env(rimz::workspace::ENV_PROJECT_ROOT, &room_root)
        .stdin(std::process::Stdio::null())
        .args([
            "agents",
            "codex",
            "-p",
            "fix the parser",
            "--worktree=supervised-cross-root",
        ])
        .assert()
        .code(2)
        .stderr(contains(format!("room root: {expected_room}")))
        .stderr(contains(format!("current git root: {expected_current}")))
        .stderr(contains(format!("--root {}", current_root.display())));

    assert!(
        !env.home_root
            .join("current-worktrees")
            .join("supervised-cross-root")
            .exists(),
        "a non-terminal mismatch must refuse before creating the worktree",
    );
}

#[cfg(unix)]
#[test]
fn supervised_print_and_stay_false_seat_refusals_exit_2_with_rimz_prefix() {
    let env = Env::new();
    for (args, expected) in [
        (
            vec!["agents", "claude", "do the task", "-p", "--model", "senior"],
            "use `--tier senior`",
        ),
        (
            vec![
                "agents",
                "claude",
                "do the task",
                "--stay",
                "false",
                "--model",
                "senior",
            ],
            "use `--tier senior`",
        ),
        (
            vec![
                "agents",
                "claude",
                "do the task",
                "-p",
                "--harness",
                "droid",
                "--model",
                "x",
            ],
            "droid",
        ),
        (
            vec![
                "agents",
                "claude",
                "do the task",
                "--stay",
                "false",
                "--harness",
                "droid",
                "--model",
                "x",
            ],
            "droid",
        ),
    ] {
        let output = env
            .rimz()
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run rimz");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: stderr={stderr}");
        assert!(
            stderr.starts_with("rimz: ") && stderr.contains(expected),
            "{args:?}: stderr={stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn ambiguous_prompt_leader_refuses_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);

    env.rimz()
        .args(["agents", "claude,claude", "do the thing"])
        .assert()
        .failure()
        .stderr(contains("this layout has several `claude` cells"))
        .stderr(contains(
            "give the first cell an inline role (`claude:lead,claude`)",
        ));

    assert!(
        !env.state_path_for(&env.project_root).events_log.exists(),
        "an ambiguous leader must not append launch events",
    );
}

#[cfg(unix)]
#[test]
fn prompt_without_an_agent_cell_refuses_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);

    env.rimz()
        .args(["agents", "term", "do the thing"])
        .assert()
        .failure()
        .stderr(contains(
            "this layout has no agent cell to receive a prompt",
        ));

    assert!(
        !env.state_path_for(&env.project_root).events_log.exists(),
        "a missing prompt target must not append launch events",
    );
}

#[cfg(unix)]
#[test]
fn resume_with_empty_store_refuses_before_mux_probe() {
    let env = Env::new();
    env.record(&env.project_root);

    env.rimz()
        .args(["agents", "claude", "--continue"])
        .assert()
        .failure()
        .stderr(contains(
            "nothing to resume for `claude`; launch without `--continue`",
        ));
}

/// A machine team whose layout cell resolves nowhere refuses both team launch doorways with its
/// own file's error, not the agents home's, also when the built-in `peer` or an executable on
/// PATH shares its name.
#[cfg(unix)]
#[test]
fn team_launch_doorways_refuse_a_machine_team_whose_layout_cell_does_not_resolve() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    for name in ["crew", "peer", "sh"] {
        let file = crate::common::write_definition(
            &env,
            "teams",
            name,
            "leader: coder\nstages: [Build]\nlayout: \"coder,ghost\"\nroles:\n  - {role: coder, profile: worker, owns: [Build]}",
            "Complete the work.",
        );
        for args in [vec!["teams", "launch", name], vec!["teams", name]] {
            let output = env.rimz().args(&args).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert_eq!(
                stderr,
                format!(
                    "error: {}: team `{name}` layout token `ghost` is not a declared role or \
                     valid roleless cell\n",
                    file.display()
                ),
                "{args:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn team_resume_doorways_refuse_in_the_teams_scene_before_mux_probe() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    for args in [
        vec!["teams", "resume", "forge#typo"],
        vec!["teams", "forge#typo", "--continue"],
        vec!["teams", "launch", "forge#typo", "--continue"],
        vec!["teams", "resume", "forge", "-w", "typo"],
        vec!["teams", "forge", "-w", "typo", "--continue"],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("nothing to resume for `forge#typo`; launch with `rimz teams forge`"),
            "{stderr}"
        );
        assert!(
            !stderr.contains("--continue") && !stderr.contains("rimz agents"),
            "{stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn prompt_with_shell_metacharacters_stays_one_argument_after_terminator() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex-prompt.env");
    let mut prompt = r#"say "hello there"; $HOME `whoami` \\ with spaces "#.repeat(1024);
    prompt.truncate(40 * 1024);
    assert_eq!(prompt.len(), 40 * 1024);
    let argv = rimz::harness::launch::exec_argv(
        &env.rimz_bin(),
        &env.runtime_paths(),
        &fresh_exec("codex", Some(&prompt)),
    )
    .expect("encode large prompt");

    env.rimz()
        .args(argv.into_iter().skip(1))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("codex prompt launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped.lines().any(|line| line == "ARGC=19"),
        "launch argv did not contain the reminder, terminator, and prompt:\n{dumped}"
    );
    assert!(dumped.lines().any(|line| line == "ARGV_2=-c"), "{dumped}");
    assert!(
        dumped
            .lines()
            .any(|line| line == "ARGV_3=tui.question_esc_back=false"),
        "{dumped}"
    );
    assert!(
        dumped.lines().any(|line| line == "ARGV_18=--"),
        "launch argv did not protect the prompt with --:\n{dumped}"
    );
    assert!(
        dumped
            .lines()
            .any(|line| line == format!("ARGV_19={prompt}")),
        "prompt argv element was changed by the shell wrapper:\n{dumped}"
    );
}

#[cfg(unix)]
#[test]
fn catalog_refresh_failure_is_recorded_before_prompt_compile_failure() {
    use crate::common::codex_appserver_stub;
    use rimz::agents::ProviderLogin;
    use rimz::config::PromptSource;
    use rimz::diag::record::{DiagEvent, DiagSeverity, ModelCatalogFallback};

    let env = Env::new();
    env.record(&env.project_root);
    let missing_prompt = env.home_root.join("missing-system-prompt.md");
    let mut request = fresh_exec("codex", None);
    request.identity.params.model = Some("astra".into());
    request.system_prompt_file = Some(PromptSource::File(missing_prompt.clone()));
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("RIMZ_CODEX_BIN", codex_appserver_stub())
        .bounded_output()
        .expect("wrapper exits after prompt compile failure");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot read prompt file"), "{stderr}");
    assert!(
        stderr.contains(missing_prompt.to_str().unwrap()),
        "{stderr}"
    );
    assert!(
        stderr.contains("codex alias astra is using baked fallback gpt-6-astra: fresh catalog has no matching family"),
        "{stderr}"
    );

    let workspace = env.resolve_workspace(&env.project_root);
    let records = env.diag_records(&workspace.session_name);
    assert_eq!(records.len(), 1, "{records:#?}; stderr: {stderr}");
    assert_eq!(records[0].severity, DiagSeverity::Warn);
    assert_eq!(
        records[0].event,
        DiagEvent::ModelCatalogRefreshFailed {
            agent_kind: request.kind.clone(),
            login: ProviderLogin::default_for(request.kind).key(),
            alias: "astra".into(),
            rung: ModelCatalogFallback::Baked,
            reason: "fresh catalog has no matching family".into(),
        }
    );
}

#[cfg(unix)]
#[test]
fn launch_prompt_artifact_round_trips_and_missing_file_fails() {
    use rimz::harness::launch::{ExecWireErr, decode_exec_request, exec_argv};

    let env = Env::new();
    let runtime = env.runtime_paths();
    for prompt in [String::new(), "line with \"quotes\"\n雪\r\n".repeat(2048)] {
        let request = fresh_exec("codex", Some(&prompt));
        let argv = exec_argv(&env.rimz_bin(), &runtime, &request).expect("exec argv");
        assert!(
            argv.iter().any(|arg| arg == "--request-file"),
            "the exec request must travel by file"
        );
        let request_path = std::path::Path::new(argv.last().expect("request path"));
        assert_eq!(request_path.parent(), Some(runtime.prompt_dir().as_path()));
        let request_name = request_path.file_name().unwrap().to_str().unwrap();
        assert!(request_name.starts_with("exec.") && request_name.ends_with(".json"));
        let payload = std::fs::read_to_string(request_path).expect("request contents");
        assert!(
            argv.join(" ").len() < 4096,
            "request must not travel through mux argv"
        );
        let wire: serde_json::Value = serde_json::from_str(&payload).expect("wire JSON");
        assert!(wire["action"]["prompt"].is_null());
        let path = std::path::Path::new(wire["prompt_file"].as_str().expect("prompt path"));
        assert_eq!(path.parent(), Some(runtime.prompt_dir().as_path()));
        assert!(
            path.file_name()
                .expect("name")
                .to_string_lossy()
                .starts_with("task.")
        );
        assert_eq!(
            std::fs::read_to_string(path).expect("prompt contents"),
            prompt
        );
        assert_eq!(
            decode_exec_request("codex", None, &payload).expect("decode"),
            request
        );

        std::fs::remove_file(path).expect("remove artifact");
        assert!(matches!(
            decode_exec_request("codex", None, &payload),
            Err(ExecWireErr::PromptRead { .. })
        ));
        assert!(matches!(
            decode_exec_request("claude", None, &payload),
            Err(ExecWireErr::KindMismatch { .. })
        ));
        assert!(matches!(
            decode_exec_request("codex", Some(&env.project_root), &payload),
            Err(ExecWireErr::WorktreeMismatch)
        ));

        let mut invalid = wire;
        invalid["action"] =
            serde_json::json!({"action": "resume", "session_id": "session", "extra_args": []});
        assert!(matches!(
            decode_exec_request("codex", None, &invalid.to_string()),
            Err(ExecWireErr::Parse(_))
        ));
        std::fs::remove_file(request_path).expect("remove request");
        let missing = env
            .rimz()
            .args(&argv[1..])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let missing = String::from_utf8(missing).unwrap();
        assert!(
            missing.contains("decoding hidden agent exec request"),
            "{missing}"
        );
        assert!(
            missing.contains(request_path.to_str().unwrap()),
            "{missing}"
        );
    }
    std::fs::remove_dir(runtime.prompt_dir()).expect("empty artifact directory");
    std::fs::write(runtime.prompt_dir(), "not a directory").expect("block artifact writes");
    assert!(matches!(
        exec_argv(
            &env.rimz_bin(),
            &runtime,
            &fresh_exec("codex", Some("prompt"))
        ),
        Err(ExecWireErr::PromptWrite(_))
    ));
}

#[cfg(unix)]
#[test]
fn unsupported_profile_skills_refuse_before_launch_and_run_records() {
    for supervised in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let config_dir = env.rimz_home();
        std::fs::create_dir_all(&config_dir).expect("mkdir config");
        std::fs::write(
            config_dir.join("config.toml"),
            "[agents]\nisolation = \"scoped\"\n",
        )
        .expect("write unsupported skills profile");
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nharness: amp\nskills: []",
            "",
        );
        let mut command = env.rimz();
        command.args(["agents", "worker", "hello"]);
        if supervised {
            command.args(["--stay", "false"]);
        }
        command.assert().failure().stderr(contains(
            "provider amp cannot mark skills user-only; remove the profile skills list",
        ));

        let paths = env.state_path_for(&env.project_root);
        assert!(
            !paths.runs_dir.exists()
                || std::fs::read_dir(&paths.runs_dir)
                    .expect("read runs")
                    .next()
                    .is_none(),
            "unsupported skills must not create a run record (supervised={supervised})",
        );
        assert!(
            env.store().read_events().expect("read events").is_empty(),
            "unsupported skills must not append launch events (supervised={supervised})",
        );
    }
}

#[cfg(unix)]
#[test]
fn oversized_prompt_refuses_before_launch_and_run_records() {
    for supervised in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let prompt = "x".repeat(120 * 1024 + 1);
        let mut command = env.rimz();
        command.args(["agents", "codex", &prompt]);
        if supervised {
            command.args(["--stay", "false"]);
        }
        command
            .assert()
            .failure()
            .stderr(contains("122881 bytes"))
            .stderr(contains("122880-byte argv safety limit"));

        let paths = env.state_path_for(&env.project_root);
        assert!(
            !paths.runs_dir.exists()
                || std::fs::read_dir(&paths.runs_dir)
                    .expect("read runs")
                    .next()
                    .is_none(),
            "oversized prompt must not create a run record (supervised={supervised})",
        );
        assert!(
            env.store().read_events().expect("read events").is_empty(),
            "oversized prompt must not append launch events (supervised={supervised})",
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn exec_prompt_failures_fail_provisional_launch_and_release_run_waiter() {
    use rimz::harness::run::RunCancellation;
    use rimz::harness::run_wake::{ExpectedRunFrame, RunWaiter};
    use rimz::store::run::{RunRecord, RunStatus};

    for missing_artifact in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let launch_id = "launch_prompt_failure";
        seed_provisional_agent_launch(&env, launch_id, "pruner");
        let prompt = if missing_artifact {
            "prompt".to_owned()
        } else {
            "x".repeat(120 * 1024 + 1)
        };
        let record = RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            prompt.clone(),
            env.project_root.clone(),
        );
        rimz::harness::run::create(store.paths(), &record).expect("pending run");
        let waiter = RunWaiter::bind(
            store.runtime_paths(),
            ExpectedRunFrame {
                workspace_id: env.workspace_id.clone(),
                run_id: record.run_id.clone(),
            },
            RunCancellation::new(),
        )
        .expect("run waiter");
        let mut request = fresh_exec("codex", Some(&prompt));
        request.run_id = Some(record.run_id.clone());
        request.identity.name = Some("pruner".to_owned());
        request.identity.launch_id = Some(launch_id.to_owned());
        let argv = exec_args(&env, &request);
        if missing_artifact {
            let payload = std::fs::read_to_string(argv.last().expect("request path")).unwrap();
            let wire: serde_json::Value = serde_json::from_str(&payload).expect("wire");
            std::fs::remove_file(wire["prompt_file"].as_str().expect("artifact path"))
                .expect("remove prompt artifact");
        }
        let output = env
            .rimz()
            .args(argv)
            .bounded_output()
            .expect("wrapper exits");
        assert!(!output.status.success());
        let expected = if missing_artifact {
            "reading launch prompt"
        } else {
            "122880-byte argv safety limit"
        };
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        let terminal = waiter
            .wait_terminal(&store, Some(std::time::Duration::from_secs(1)), None)
            .await
            .expect("parent unblocks");
        assert_eq!(
            terminal.status,
            RunStatus::Failed,
            "failure must not leave the parent waiting until timeout"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = terminal.failure_tail.expect("launch error on the record");
        assert!(reason.contains(expected), "{reason}");
        assert!(
            reason.split(": ").all(|message| stderr.contains(message)),
            "{reason}\n{stderr}"
        );
        assert!(store.read_events().expect("launch events").iter().any(|event| matches!(
            event.kind(), EventKind::AgentLaunch(ref payload) if payload.state == AgentLaunchState::Failed && payload.agent_id == launch_id
        )));
        if !missing_artifact {
            continue;
        }
        let wait = |json: bool| {
            let mut command = env.rimz();
            command.args(["agents", "wait", record.run_id.as_str()]);
            if json {
                command.arg("--json");
            }
            command.bounded_output().expect("wait on a settled run")
        };
        let printed: serde_json::Value =
            serde_json::from_slice(&wait(true).stdout).expect("wait result map");
        assert_eq!(printed[record.run_id.as_str()]["error"], reason.as_str());
        let human = wait(false);
        let human = String::from_utf8_lossy(&human.stderr);
        let (_, after_status) = human
            .split_once("(exit 1)")
            .unwrap_or_else(|| panic!("no failed-run line:\n{human}"));
        assert!(human.contains("rimz: run "), "{human}");
        assert!(after_status.contains(&reason), "{human}");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn exec_spawn_failure_fails_the_run_with_its_reason_and_releases_run_waiter() {
    use rimz::harness::run::RunCancellation;
    use rimz::harness::run_wake::{ExpectedRunFrame, RunWaiter};
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "prompt".to_owned(),
        env.project_root.clone(),
    );
    rimz::harness::run::create(store.paths(), &record).expect("pending run");
    let waiter = RunWaiter::bind(
        store.runtime_paths(),
        ExpectedRunFrame {
            workspace_id: env.workspace_id.clone(),
            run_id: record.run_id.clone(),
        },
        RunCancellation::new(),
    )
    .expect("run waiter");
    let mut request = fresh_exec("codex", Some("prompt"));
    request.run_id = Some(record.run_id.clone());
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", "/nonexistent")
        // The wrapper spawns the in-pane step, which runs this binary.
        .env("RIMZ_BIN", env.home_root.join("missing-rimz"))
        .bounded_output()
        .expect("wrapper exits");
    assert!(!output.status.success());
    let terminal = waiter
        .wait_terminal(&store, Some(std::time::Duration::from_secs(1)), None)
        .await
        .expect("parent unblocks");
    assert_eq!(terminal.status, RunStatus::Failed);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = terminal.failure_tail.expect("spawn error on the record");
    assert!(reason.starts_with("running "), "{reason}\n{stderr}");
    assert!(reason.contains("No such file or directory"), "{reason}");
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn exec_failed_definition_persists_detail_before_releasing_run_waiter() {
    use rimz::harness::run::RunCancellation;
    use rimz::harness::run_wake::{ExpectedRunFrame, RunWaiter};
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).expect("config directory");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"scoped\"\n",
    )
    .expect("sandbox config");
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: codex\ntools: [Skill]\nskills: [missing]",
        "Worker prompt.",
    );
    // A broken library entry fails the definition at load; a name no root holds would pass it.
    std::fs::create_dir_all(env.agents_home().join("skills")).unwrap();
    std::os::unix::fs::symlink("gone", env.agents_home().join("skills/missing")).unwrap();
    let store = env.store();
    let launch_id = "launch_definition_failure";
    seed_provisional_agent_launch(&env, launch_id, "pruner");
    let record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "prompt".to_owned(),
        env.project_root.clone(),
    );
    rimz::harness::run::create(store.paths(), &record).expect("pending run");
    let waiter = RunWaiter::bind(
        store.runtime_paths(),
        ExpectedRunFrame {
            workspace_id: env.workspace_id.clone(),
            run_id: record.run_id.clone(),
        },
        RunCancellation::new(),
    )
    .expect("run waiter");
    let mut request = fresh_exec("codex", Some("prompt"));
    request.run_id = Some(record.run_id.clone());
    request.identity.name = Some("pruner".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    request.identity.params.profile = Some("worker".to_owned());
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("PATH", "/nonexistent")
        .bounded_output()
        .expect("wrapper exits before bubblewrap preflight");
    assert!(!output.status.success());
    let terminal = waiter
        .wait_terminal(&store, Some(std::time::Duration::from_secs(1)), None)
        .await
        .expect("parent unblocks");
    assert_eq!(terminal.status, RunStatus::Failed);
    let detail = terminal.failure_tail.expect("definition failure detail");
    assert!(detail.contains("agents/worker.md:"), "{detail}");
    assert!(detail.contains("missing"), "{detail}");
    assert!(String::from_utf8_lossy(&output.stderr).contains(&detail));
    assert!(store.read_events().expect("launch events").iter().any(|event| matches!(
        event.kind(), EventKind::AgentLaunch(ref payload) if payload.state == AgentLaunchState::Failed && payload.agent_id == launch_id
    )));
}

/// A `codex` that appends one line to `log` per session launch and exits 7
/// before any hook; the wrapper's version probe is not a launch. Launches
/// past `RIMZ_TEST_STARTUP_DEATHS`, when set, exit 0 instead. Each launch
/// leaves its environment in `<log>.env`, and with `RIMZ_TEST_STARTUP_STTY`
/// set a death first leaves the terminal raw, as a TUI killed mid-setup does.
/// With `RIMZ_TEST_STARTUP_DEATH_GATE` set, a launch touches `<gate>.ready`
/// after recording its start and waits up to 60 s for `<gate>.go` before
/// exiting.
#[cfg(unix)]
fn write_counting_dead_agent(env: &Env, log: &std::path::Path) -> std::path::PathBuf {
    let dir = env.home_root.join("agent-bin");
    crate::common::write_path_shim(
        &dir,
        "codex",
        &format!(
            "if [ \"${{1:-}}\" = --version ]; then echo 0.163.0; exit 0; fi\nprintf 'launch\\n' >> '{log}'\nenv > '{log}.env'\nif [ -n \"${{RIMZ_TEST_STARTUP_DEATH_GATE:-}}\" ]; then : > \"${{RIMZ_TEST_STARTUP_DEATH_GATE}}.ready\"; i=0; while [ ! -e \"${{RIMZ_TEST_STARTUP_DEATH_GATE}}.go\" ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done; fi\nif [ \"$(($(wc -l < '{log}')))\" -gt \"${{RIMZ_TEST_STARTUP_DEATHS:-99}}\" ]; then exit 0; fi\nif [ -n \"${{RIMZ_TEST_STARTUP_STTY:-}}\" ]; then stty raw -echo; fi\nexit 7",
            log = log.display()
        ),
    );
    dir
}

#[cfg(unix)]
fn write_startup_relaunch_config(env: &Env, body: &str) {
    let home = env.rimz_home();
    std::fs::create_dir_all(&home).expect("mkdir rimz home");
    std::fs::write(home.join("config.toml"), format!("[agents]\n{body}\n"))
        .expect("write machine config");
}

/// A root launch that keeps its wrapper, with a provisional card and no run.
#[cfg(unix)]
fn startup_death_request(env: &Env, launch_id: &str) -> ExecRequest {
    seed_provisional_agent_launch(env, launch_id, "pruner");
    let mut request = fresh_exec("codex", None);
    request.close_pane_on_exit = true;
    request.identity = ExecIdentity {
        name: Some("pruner".to_owned()),
        launch_id: Some(launch_id.to_owned()),
        params: LaunchParams {
            team: Some("trim".to_owned()),
            role: Some("pruner".to_owned()),
            ..LaunchParams::default()
        },
        ..ExecIdentity::default()
    };
    request
}

#[cfg(unix)]
fn launch_retries(env: &Env) -> Vec<rimz::harness::assist_log::Assist> {
    rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
        .into_iter()
        .map(|record| record.assist)
        .filter(|assist| {
            matches!(
                assist,
                rimz::harness::assist_log::Assist::LaunchRetry { .. }
            )
        })
        .collect()
}

#[cfg(unix)]
fn launch_count(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |log| log.lines().count())
}

#[cfg(unix)]
#[test]
fn an_unbound_picker_exit_is_silent_ends_its_card_and_never_retries() {
    for code in [0, 1, 7] {
        picker_exit_case(false, code);
    }
}

#[cfg(unix)]
#[test]
fn a_bound_picker_exit_keeps_its_normal_hint_and_never_retries() {
    for code in [0, 1] {
        picker_exit_case(true, code);
    }
}

#[cfg(unix)]
fn picker_exit_case(bound: bool, code: i32) {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = env.home_root.join("agent-bin");
    crate::common::write_path_shim(
        &shim_dir,
        "codex",
        &format!(
            r#"if [ "${{1:-}}" = --version ]; then echo 0.163.0; exit 0; fi
printf 'launch\n' >> "$RIMZ_TEST_PICK_LOG"
if [ "$RIMZ_TEST_PICK_BOUND" = 1 ]; then
    printf '%s\n' '{{"hook_event_name":"SessionStart","session_id":"sess-picked"}}' | "$RIMZ_TEST_PICK_BIN" hooks feed --source codex || exit 99
fi
exit {code}"#,
        ),
    );
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"0s\"");
    let launch_id = "launch_picker";
    seed_launch(&env, launch_id, "picker", LaunchParams::default());
    let mut request = fresh_exec("codex", None);
    request.identity.name = Some("picker".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    request.action = ExecAction::Pick {
        extra_args: Vec::new(),
    };
    request.close_pane_on_exit = false;
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("TMUX_PANE", "%1")
        .env("RIMZ_TEST_PICK_LOG", &launch_log)
        .env("RIMZ_TEST_PICK_BOUND", if bound { "1" } else { "0" })
        .env("RIMZ_TEST_PICK_BIN", env.rimz_bin())
        .bounded_output()
        .expect("picker exit settles");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    assert_eq!(launch_count(&launch_log), 1, "{stderr}");
    assert_eq!(launch_retries(&env), Vec::new(), "no picker retry assist");
    assert!(!stderr.contains("relaunching"), "{stderr}");
    assert!(!stderr.contains("died at startup"), "{stderr}");
    assert!(!stderr.contains("failed to start"), "{stderr}");
    if bound {
        assert!(stderr.contains("agent `codex` exited"), "{stderr}");
        assert!(
            stderr.contains("resume with `rimz agents resume @picker`"),
            "{stderr}"
        );
    } else {
        assert!(stderr.is_empty(), "unbound picker must be silent: {stderr}");
    }

    let store = env.store();
    let events = store.read_events().expect("picker events");
    assert!(
        !events.iter().any(|event| matches!(
            event.kind(), EventKind::AgentLaunch(payload)
                if payload.agent_id.as_str() == launch_id && payload.state == AgentLaunchState::Failed
        )),
        "a picker exit is not a failed startup: {events:#?}"
    );
    let ended_id = if bound { "sess-picked" } else { launch_id };
    assert!(events.iter().any(|event| matches!(
        event.kind(), EventKind::AgentLifecycle(payload)
            if payload.observation.agent_id.as_ref().map(AgentSessionId::as_str) == Some(ended_id)
                && payload.event_name.as_deref() == Some("rimz.agent-ended")
    )), "the wrapper must stamp its card ended: {events:#?}");
    let projection = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("picker audit projection");
    assert!(
        projection
            .agents
            .iter()
            .any(|agent| { agent.agent_id.as_str() == ended_id && agent.ended_at.is_some() }),
        "picker card is ended: {:#?}",
        projection.agents
    );

    if code != 0 {
        let workspace = env.resolve_workspace(&env.project_root);
        let exits: Vec<_> = env
            .diag_records(&workspace.session_name)
            .into_iter()
            .map(|record| serde_json::to_value(record.event).unwrap())
            .filter(|event| event["kind"] == "provider_startup_exit")
            .collect();
        assert_eq!(exits.len(), 1, "picker diagnostics are retained: {exits:?}");
        assert_eq!(exits[0]["action"], "pick");
        assert_eq!(exits[0]["exit_code"], code);
        assert_eq!(exits[0]["relaunches"], 0);
    }
}

#[cfg(unix)]
#[test]
fn close_pane_exec_relaunches_a_startup_death_to_the_cap_then_reports_the_failure() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    let idle_shell_marker = env.home_root.join("idle-shell.marker");
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"0s\"");
    let launch_id = "launch_startup_failure";
    let request = startup_death_request(&env, launch_id);
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_IDLE_SHELL_MARKER", &idle_shell_marker)
        .bounded_output()
        .expect("agents exec returns without waiting on non-tty stdin");

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(&idle_shell_marker).expect("idle shell marker"),
        "idle shell\n"
    );
    assert_eq!(launch_count(&launch_log), 4, "one launch, three relaunches");
    let retries = launch_retries(&env);
    assert_eq!(retries.len(), 3, "{retries:?}");
    for (retry, expected) in retries.iter().zip(1u8..) {
        match retry {
            rimz::harness::assist_log::Assist::LaunchRetry {
                label,
                run_id,
                attempt,
                exit_code,
                relaunched,
                ..
            } => {
                assert_eq!(label, "@pruner");
                assert_eq!(*run_id, None);
                assert_eq!(*attempt, expected);
                assert_eq!(*exit_code, Some(7));
                assert!(*relaunched);
            }
            other => panic!("expected a launch_retry assist: {other:?}"),
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    for attempt in 1..=3 {
        let line = format!(
            "codex exited with code 7 before its session opened; relaunching in 0s ({attempt} of 3, Ctrl-C cancels)"
        );
        assert!(stderr.contains(&line), "{stderr}");
    }
    assert!(
        stderr.contains("codex died at startup 4 times; not relaunching it again"),
        "{stderr}"
    );
    assert!(stderr.contains("failed to start"), "{stderr}");
    assert!(stderr.contains("exit status: 7"), "{stderr}");
    assert!(stderr.contains("rimz agents trim.pruner"), "{stderr}");
    assert!(env.store().read_events().expect("launch events").iter().any(|event| matches!(
        event.kind(), EventKind::AgentLaunch(ref payload) if payload.state == AgentLaunchState::Failed && payload.agent_id == launch_id
    )));
}

#[cfg(unix)]
#[test]
fn a_provider_startup_exit_is_recorded_without_relaunches() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let shim_dir = env.home_root.join("agent-bin");
    crate::common::write_path_shim(
        &shim_dir,
        "codex",
        "if [ \"${1:-}\" = --version ]; then echo 0.163.0; exit 0; fi\nexit 2",
    );
    write_startup_relaunch_config(&env, "startup-relaunches = 0");
    let request = startup_death_request(&env, "launch_startup_diag");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .bounded_output()
        .expect("agents exec settles the provider exit");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exit status: 2"),
        "{output:?}"
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let exits: Vec<_> = env
        .diag_records(&workspace.session_name)
        .into_iter()
        .map(|record| serde_json::to_value(record.event).unwrap())
        .filter(|event| event["kind"] == "provider_startup_exit")
        .collect();
    assert_eq!(
        exits.len(),
        1,
        "{}",
        env.diag_tail(&workspace.session_name, 40)
    );
    let exit = &exits[0];
    assert_eq!(exit["agent_kind"], "codex");
    assert_eq!(exit["agent_name"], "pruner");
    assert_eq!(exit["action"], "launch");
    assert_eq!(exit["exit_code"], 2);
    assert!(exit["signal"].is_null());
    assert!(exit["startup_ms"].as_u64().unwrap() <= 60_000);
    assert_eq!(exit["relaunches"], 0);
}

#[cfg(unix)]
#[test]
fn a_zero_startup_relaunch_cap_settles_the_first_startup_death() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    write_startup_relaunch_config(&env, "startup-relaunches = 0");
    let request = startup_death_request(&env, "launch_no_relaunch");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .bounded_output()
        .expect("agents exec returns without waiting on non-tty stdin");

    assert_eq!(launch_count(&launch_log), 1);
    assert_eq!(launch_retries(&env), Vec::new());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to start"), "{stderr}");
    assert!(!stderr.contains("relaunching"), "{stderr}");
    assert!(!stderr.contains("died at startup"), "{stderr}");
}

/// An in-place launch has no run, no pane to close, and no worktree: the
/// wrapper stays behind it only to relaunch a startup death.
#[cfg(unix)]
#[test]
fn an_in_place_launch_keeps_its_wrapper_and_relaunches_a_startup_death() {
    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"0s\"");
    let launch_id = "launch_in_place";
    let mut request = startup_death_request(&env, launch_id);
    request.close_pane_on_exit = false;
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_STARTUP_DEATHS", "1")
        .bounded_output()
        .expect("agents exec returns with its provider");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(launch_count(&launch_log), 2, "{stderr}");
    assert_eq!(
        output.status.code(),
        Some(0),
        "the second provider's status: {stderr}"
    );
    assert!(
        stderr.contains("relaunching in 0s (1 of 3, Ctrl-C cancels)"),
        "{stderr}"
    );
    assert_eq!(launch_retries(&env).len(), 1);
    assert!(!env.store().read_events().expect("launch events").iter().any(|event| matches!(
        event.kind(), EventKind::AgentLaunch(ref payload) if payload.state == AgentLaunchState::Failed && payload.agent_id == launch_id
    )));
}

#[cfg(unix)]
#[test]
fn a_stop_signal_during_the_startup_relaunch_wait_cancels_the_relaunch() {
    use nix::sys::signal::{Signal, kill};
    use std::io::Read as _;

    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"5m\"");
    let request = startup_death_request(&env, "launch_stopped_wait");
    let mut wrapper = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn exec wrapper");
    let mut stderr = wrapper.stderr.take().expect("wrapper stderr");
    let mut seen = String::new();
    let mut byte = [0u8; 1];
    while !seen.contains("relaunching in 5m (1 of 3, Ctrl-C cancels)") {
        assert_eq!(
            stderr.read(&mut byte).expect("read wrapper stderr"),
            1,
            "the wrapper exited before it announced its wait: {seen}"
        );
        seen.push(byte[0] as char);
    }
    kill(
        nix::unistd::Pid::from_raw(i32::try_from(wrapper.id()).expect("test pid fits i32")),
        Signal::SIGTERM,
    )
    .expect("signal the waiting wrapper");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while wrapper.try_wait().expect("poll wrapper").is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = wrapper.kill();
            panic!("the wrapper kept waiting after its stop signal");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    stderr
        .read_to_string(&mut seen)
        .expect("drain wrapper stderr");

    assert_eq!(launch_count(&launch_log), 1, "no second launch: {seen}");
    assert_eq!(launch_retries(&env), Vec::new());
    assert!(!seen.contains("died at startup"), "{seen}");
}

#[cfg(unix)]
fn spawn_startup_relaunch_wrapper(
    env: &Env,
    request: &ExecRequest,
    command: impl FnOnce(&mut std::process::Command),
) -> std::process::Child {
    write_startup_relaunch_config(env, "startup-relaunch-wait = \"5m\"");
    let mut wrapper = env.rimz();
    wrapper
        .args(exec_args(env, request))
        .env("SHELL", write_fake_login_shell(env, "rimz-test-sh", &[]))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    command(&mut wrapper);
    wrapper.spawn().expect("spawn exec wrapper")
}

/// Spawns `request` behind a five-minute relaunch wait, runs `during` once the
/// wait is announced, and returns the wrapper's stderr once it exits.
#[cfg(unix)]
fn interrupt_the_startup_relaunch_wait(
    env: &Env,
    request: &ExecRequest,
    command: impl FnOnce(&mut std::process::Command),
    during: impl FnOnce(),
) -> String {
    use std::io::Read as _;

    let mut wrapper = spawn_startup_relaunch_wrapper(env, request, command);
    let mut stderr = wrapper.stderr.take().expect("wrapper stderr");
    let mut seen = String::new();
    let mut byte = [0u8; 1];
    while !seen.contains("relaunching in 5m") {
        if stderr.read(&mut byte).expect("read wrapper stderr") == 0 {
            let _ = wrapper.wait();
            return seen;
        }
        seen.push(byte[0] as char);
    }
    during();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while wrapper.try_wait().expect("poll wrapper").is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = wrapper.kill();
            panic!("the wrapper kept waiting to relaunch: {seen}");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    stderr
        .read_to_string(&mut seen)
        .expect("drain wrapper stderr");
    seen
}

/// A terminal run is read at the respawn decision: the wrapper relaunches
/// nothing for a run settled while it waited.
#[cfg(unix)]
#[test]
fn a_run_canceled_during_the_startup_relaunch_wait_is_not_relaunched() {
    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    let store = env.store();
    let run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "prune".into(),
        env.project_root.clone(),
    );
    rimz::harness::run::create(store.paths(), &run).expect("pending run");
    let mut request = startup_death_request(&env, "launch_canceled_wait");
    request.run_id = Some(run.run_id.clone());
    let stderr = interrupt_the_startup_relaunch_wait(
        &env,
        &request,
        |wrapper| {
            wrapper.env("PATH", path_with_front(&shim_dir));
        },
        || {
            rimz::harness::run::cancel_and_wake(&store, &run.run_id).expect("cancel the run");
        },
    );

    assert!(stderr.contains("relaunching in 5m"), "{stderr}");
    assert_eq!(launch_count(&launch_log), 1, "{stderr}");
    assert_eq!(launch_retries(&env), Vec::new());
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .expect("run")
            .status,
        rimz::store::run::RunStatus::Canceled
    );
}

/// A late first hook from the dead provider opens the session; the wrapper
/// reads the registered card at the respawn decision and relaunches nothing.
#[cfg(unix)]
#[test]
fn a_session_registered_during_the_startup_relaunch_wait_is_not_relaunched() {
    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    let launch_id = "launch_late_hook";
    let request = startup_death_request(&env, launch_id);
    let provider_env = launch_log.with_extension("log.env");
    let stderr = interrupt_the_startup_relaunch_wait(
        &env,
        &request,
        |wrapper| {
            wrapper.env("PATH", path_with_front(&shim_dir));
        },
        || {
            let mut hook = env.hook_command("codex");
            for line in std::fs::read_to_string(&provider_env)
                .expect("provider environment")
                .lines()
            {
                if let Some((key, value)) = line.split_once('=')
                    && key.starts_with("RIMZ_")
                {
                    hook.env(key, value);
                }
            }
            let payload = serde_json::json!({
                "hook_event_name": "SessionStart",
                "session_id": "sess-late-hook",
                "cwd": env.project_root,
            });
            let fed = env
                .spawn_payload(hook, &payload.to_string())
                .wait_with_output()
                .expect("feed the late hook");
            assert!(
                fed.status.success(),
                "{}",
                String::from_utf8_lossy(&fed.stderr)
            );
        },
    );

    assert!(stderr.contains("relaunching in 5m"), "{stderr}");
    assert_eq!(launch_count(&launch_log), 1, "{stderr}");
    assert_eq!(launch_retries(&env), Vec::new());
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    assert!(
        !snapshot
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == launch_id),
        "the late hook replaced the provisional card: {:#?}",
        snapshot.agents
    );
}

/// A subagent whose parent ends around a startup death is settled as a parent
/// end. With `parent_ended_before_death` the parent stays alive until the
/// wrapper has parked and the provider has recorded its start, then ends
/// before the provider exits 7; with the periodic watchdog interval far past
/// the test, only the wrapper's confirmation at the first-hook grace's end
/// observes it, so no relaunch is announced. Otherwise the parent ends during
/// the announced relaunch wait and the watchdog cancels before the respawn.
#[cfg(unix)]
fn parent_end_after_a_startup_death(parent_ended_before_death: bool) {
    use std::io::Read as _;

    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    std::os::unix::fs::symlink(crate::common::zellij_trace_shim(), shim_dir.join("zellij"))
        .expect("zellij trace shim");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let parent = |hook, signal| {
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                &workspace.session_name,
                "codex",
                hook,
                &AgentLifecycleObservation::new(Some("parent".into()), signal),
            ))
            .expect("parent lifecycle");
    };
    parent("SessionStart", LifecycleSignal::Registered);
    let launch_id = "launch_orphaned_child";
    seed_launch(
        &env,
        launch_id,
        "otter",
        LaunchParams {
            parent_agent_id: Some("parent".into()),
            parent_agent_kind: Some(kind.clone()),
            launch_depth: Some(1),
            ..LaunchParams::default()
        },
    );
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "inspect".into(),
        env.project_root.clone(),
    );
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).expect("pending run");
    let mut request = fresh_exec("codex", Some("inspect"));
    request.run_id = Some(run.run_id.clone());
    request.subagent = true;
    request.exit_on_run_completion = true;
    request.close_pane_on_exit = true;
    request.identity.name = Some("otter".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    let mux_log = env.home_root.join("mux.log");
    let death_gate = env.home_root.join("startup-death-gate");
    let wrapper_env = |wrapper: &mut std::process::Command| {
        if parent_ended_before_death {
            wrapper.env("RIMZ_TEST_STARTUP_DEATH_GATE", &death_gate);
        }
        wrapper
            .args(["--mux", "zellij"])
            .env("PATH", path_with_front(&shim_dir))
            .env("ZELLIJ_PANE_ID", "4")
            .env("RIMZ_TEST_ZELLIJ_LOG", &mux_log)
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
            // Before the startup death, no periodic probe lands within the
            // test, so only the grace-end confirmation cancels; in the wait,
            // probes land well before its five minutes end.
            .env(
                "RIMZ_TEST_SUBAGENT_PARENT_PROBE_INTERVAL_MS",
                if parent_ended_before_death {
                    "3600000"
                } else {
                    "250"
                },
            );
    };
    let stderr = if parent_ended_before_death {
        let ready_marker = death_gate.with_extension("ready");
        let go_marker = death_gate.with_extension("go");
        let mut wrapper = spawn_startup_relaunch_wrapper(&env, &request, wrapper_env);
        let mut stderr = wrapper.stderr.take().expect("wrapper stderr");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let parked = rimz::proc::argv(wrapper.id())
                .is_some_and(|argv| argv.iter().any(|arg| arg == "--supervise"));
            if ready_marker.exists() && parked {
                break;
            }
            if wrapper.try_wait().expect("poll wrapper").is_some() {
                let mut seen = String::new();
                let _ = stderr.read_to_string(&mut seen);
                panic!("wrapper exited before provider reached startup-death gate: {seen}");
            }
            if std::time::Instant::now() >= ready_deadline {
                let _ = wrapper.kill();
                let _ = wrapper.wait();
                panic!(
                    "provider did not reach startup-death gate (ready={}, parked={parked})",
                    ready_marker.exists()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        parent("SessionEnd", LifecycleSignal::Ended);
        std::fs::write(&go_marker, b"go\n").expect("release startup death");
        let exit_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while wrapper.try_wait().expect("poll wrapper").is_none() {
            if std::time::Instant::now() >= exit_deadline {
                let _ = wrapper.kill();
                let _ = wrapper.wait();
                let mut seen = String::new();
                let _ = stderr.read_to_string(&mut seen);
                panic!("the wrapper kept waiting to relaunch: {seen}");
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let mut seen = String::new();
        stderr
            .read_to_string(&mut seen)
            .expect("drain wrapper stderr");
        seen
    } else {
        interrupt_the_startup_relaunch_wait(&env, &request, wrapper_env, || {
            parent("SessionEnd", LifecycleSignal::Ended);
        })
    };

    assert_eq!(
        stderr.contains("relaunching in 5m"),
        !parent_ended_before_death,
        "{stderr}"
    );
    assert_eq!(launch_count(&launch_log), 1, "{stderr}");
    assert_eq!(launch_retries(&env), Vec::new());
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .expect("run")
            .status,
        rimz::store::run::RunStatus::Canceled,
        "{stderr}"
    );
    let mux = std::fs::read_to_string(&mux_log).unwrap_or_default();
    assert!(mux.contains("close-pane"), "{mux}");
}

#[cfg(unix)]
#[test]
fn a_parent_ended_before_a_startup_death_cancels_the_startup_relaunch() {
    parent_end_after_a_startup_death(true);
}

#[cfg(unix)]
#[test]
fn a_parent_ended_in_the_startup_relaunch_wait_cancels_the_relaunch() {
    parent_end_after_a_startup_death(false);
}

/// A provider that dies with the terminal raw would turn Ctrl-C into a byte
/// the wrapper never sees; the wrapper restores the modes the provider
/// started from before it waits.
#[cfg(unix)]
#[test]
fn ctrl_c_cancels_the_relaunch_wait_after_a_startup_death_left_the_terminal_raw() {
    use nix::sys::termios::LocalFlags;
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};

    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"5m\"");
    let request = startup_death_request(&env, "launch_raw_terminal");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.args(exec_args(&env, &request));
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]));
    cmd.env("PATH", path_with_front(&shim_dir));
    cmd.env("RIMZ_TEST_STARTUP_STTY", "1");
    let mut wrapper = pair.slave.spawn_command(cmd).expect("spawn exec wrapper");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let (tx, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        while reader.read(&mut byte).is_ok_and(|read| read == 1) {
            if tx.send(byte[0]).is_err() {
                break;
            }
        }
    });
    let mut seen = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !seen.contains("relaunching in 5m") {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match output.recv_timeout(remaining) {
            Ok(byte) => seen.push(byte as char),
            Err(_) => panic!("the wrapper never announced its wait: {seen}"),
        }
    }
    pair.master
        .take_writer()
        .expect("pty writer")
        .write_all(b"\x03")
        .expect("press Ctrl-C");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while wrapper.try_wait().expect("poll wrapper").is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = wrapper.kill();
            panic!("Ctrl-C did not cancel the relaunch wait: {seen}");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    while let Ok(byte) = output.recv_timeout(std::time::Duration::from_millis(200)) {
        seen.push(byte as char);
    }

    assert_eq!(launch_count(&launch_log), 1, "{seen}");
    assert_eq!(launch_retries(&env), Vec::new());
    let tty = std::fs::File::open(pair.master.tty_name().expect("pty path")).expect("open pty");
    let modes = nix::sys::termios::tcgetattr(&tty).expect("pty modes");
    assert!(
        modes
            .local_flags
            .contains(LocalFlags::ISIG | LocalFlags::ICANON | LocalFlags::ECHO),
        "the shell gets a working terminal back: {:?}",
        modes.local_flags
    );
}

#[cfg(unix)]
#[test]
fn an_unparseable_startup_relaunch_wait_refuses_the_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    write_startup_relaunch_config(&env, "startup-relaunch-wait = \"soon\"");
    let request = startup_death_request(&env, "launch_bad_wait");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("PATH", path_with_front(&shim_dir))
        .bounded_output()
        .expect("agents exec refuses");

    assert!(!output.status.success());
    assert_eq!(launch_count(&launch_log), 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("agents.startup-relaunch-wait"), "{stderr}");
    assert!(stderr.contains("s/m/h/d"), "{stderr}");
}

#[cfg(unix)]
fn close_held_subagent(parent_ends: bool, interrupt_provider: bool) {
    use nix::sys::termios::LocalFlags;
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};

    let env = Env::new();
    env.record(&env.project_root);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    if interrupt_provider {
        crate::common::write_path_shim(
            &shim_dir,
            "codex",
            "if [ \"${1:-}\" = --version ]; then echo 0.163.0; exit 0; fi\ntrap 'exit 130' INT\nprintf 'provider ready\\n'\nwhile :; do sleep 1; done",
        );
    }
    std::os::unix::fs::symlink(crate::common::zellij_trace_shim(), shim_dir.join("zellij"))
        .expect("zellij trace shim");
    write_startup_relaunch_config(&env, "startup-relaunches = 0");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let parent = |hook, signal| {
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                &workspace.session_name,
                "codex",
                hook,
                &AgentLifecycleObservation::new(Some("parent".into()), signal),
            ))
            .expect("parent lifecycle");
    };
    parent("SessionStart", LifecycleSignal::Registered);
    let launch_id = "launch_held_child";
    seed_launch(
        &env,
        launch_id,
        "otter",
        LaunchParams {
            parent_agent_id: Some("parent".into()),
            parent_agent_kind: Some(kind.clone()),
            launch_depth: Some(1),
            ..LaunchParams::default()
        },
    );
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        kind,
        rimz::agents::PermissionMode::Auto,
        "inspect".into(),
        env.project_root.clone(),
    );
    run.subagent = true;
    run.keep = true;
    rimz::harness::run::create(store.paths(), &run).expect("pending run");
    let mut request = fresh_exec("codex", Some("inspect"));
    request.run_id = Some(run.run_id.clone());
    request.subagent = true;
    request.exit_on_run_completion = true;
    request.close_pane_on_exit = false;
    request.identity.name = Some("otter".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    let mux_log = env.home_root.join("mux.log");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.args(["--mux", "zellij"]);
    cmd.args(exec_args(&env, &request));
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]));
    cmd.env("PATH", path_with_front(&shim_dir));
    cmd.env("ZELLIJ_PANE_ID", "4");
    cmd.env("RIMZ_TEST_ZELLIJ_LOG", &mux_log);
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name);
    cmd.env("RIMZ_TEST_SUBAGENT_PARENT_PROBE_INTERVAL_MS", "250");
    if !interrupt_provider {
        cmd.env("RIMZ_TEST_STARTUP_STTY", "1");
    }
    let mut wrapper = pair.slave.spawn_command(cmd).expect("spawn exec wrapper");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let mut writer = pair.master.take_writer().expect("pty writer");
    let (tx, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        while reader.read(&mut byte).is_ok_and(|read| read == 1) {
            if tx.send(byte[0]).is_err() {
                break;
            }
        }
    });
    let mut seen = String::new();
    let mut read_until = |needle: &str| {
        let start = seen.len();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !seen[start..].contains(needle) {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match output.recv_timeout(remaining) {
                Ok(byte) => seen.push(byte as char),
                Err(_) => {
                    let _ = wrapper.kill();
                    panic!("the wrapper never printed {needle:?}: {seen}");
                }
            }
        }
    };
    if interrupt_provider {
        read_until("provider ready\r\n");
        writer.write_all(b"\x03").expect("interrupt the provider");
    }
    read_until("; --keep holds ");
    read_until("\n");
    let settled = rimz::harness::run::load(store.paths(), &run.run_id).expect("settled run");
    if parent_ends {
        parent("SessionEnd", LifecycleSignal::Ended);
    } else {
        writer.write_all(b"\x03").expect("close the held pane");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while wrapper.try_wait().expect("poll wrapper").is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = wrapper.kill();
            panic!("the held pane did not close: {seen}");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let mux = std::fs::read_to_string(&mux_log).unwrap_or_default();
    assert!(mux.contains("close-pane"), "{mux}");
    assert!(
        seen.contains("; --keep holds this pane until its parent ends; press Ctrl-C to close it"),
        "{seen}"
    );
    assert_eq!(
        serde_json::to_value(rimz::harness::run::load(store.paths(), &run.run_id).unwrap())
            .unwrap(),
        serde_json::to_value(settled).unwrap(),
        "closing a hold must neither decline nor otherwise change the answer"
    );
    let snapshot = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("child history");
    let child = snapshot
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("otter"))
        .expect("child card");
    assert!(child.ended_at.is_some(), "the wrapper stamps its own end");
    let tty = std::fs::File::open(pair.master.tty_name().expect("pty path")).expect("open pty");
    let modes = nix::sys::termios::tcgetattr(&tty).expect("pty modes");
    assert!(
        modes
            .local_flags
            .contains(LocalFlags::ISIG | LocalFlags::ICANON | LocalFlags::ECHO),
        "the held pane restores the provider's starting modes: {:?}",
        modes.local_flags
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_closes_a_held_subagent_without_declining_its_answer() {
    close_held_subagent(false, false);
}

#[cfg(unix)]
#[test]
fn parent_end_closes_a_held_subagent_and_ends_its_card() {
    close_held_subagent(true, false);
}

#[cfg(unix)]
#[test]
fn the_ctrl_c_that_exits_a_provider_does_not_skip_its_subagents_hold() {
    close_held_subagent(false, true);
}

/// A run canceled from outside its pane, as a loop fire's collection cancels the blocking
/// launch its ended fire owns, ends its provider whether or not it was launched with `--keep`:
/// `--keep` decides only whether the pane outlives the provider.
#[cfg(unix)]
fn a_canceled_run_ends_its_provider(keep: bool) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read as _, Write as _};

    let env = Env::new();
    env.record(&env.project_root);
    let shim_dir = env.home_root.join("agent-bin");
    let pid_file = env.home_root.join("provider.pid");
    crate::common::write_path_shim(
        &shim_dir,
        "codex",
        &format!(
            "if [ \"${{1:-}}\" = --version ]; then echo 0.163.0; exit 0; fi\necho $$ > '{}'\nprintf 'provider ready\\n'\nwhile :; do sleep 1; done",
            pid_file.display()
        ),
    );
    std::os::unix::fs::symlink(crate::common::zellij_trace_shim(), shim_dir.join("zellij"))
        .expect("zellij trace shim");
    write_startup_relaunch_config(&env, "startup-relaunches = 0");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let launch_id = "launch_owned_run";
    seed_launch(&env, launch_id, "otter", LaunchParams::default());
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "inspect".into(),
        env.project_root.clone(),
    );
    run.keep = keep;
    rimz::harness::run::create(store.paths(), &run).expect("pending run");
    let mut request = fresh_exec("codex", Some("inspect"));
    request.run_id = Some(run.run_id.clone());
    (request.close_pane_on_exit, request.exit_on_run_completion) =
        rimz::harness::plan::run_exit_policy(!keep);
    request.identity.name = Some("otter".to_owned());
    request.identity.launch_id = Some(launch_id.to_owned());
    let mux_log = env.home_root.join("mux.log");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.args(["--mux", "zellij"]);
    cmd.args(exec_args(&env, &request));
    cmd.cwd(env.project_root.as_os_str());
    cmd.env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]));
    cmd.env("PATH", path_with_front(&shim_dir));
    cmd.env("ZELLIJ_PANE_ID", "4");
    cmd.env("RIMZ_TEST_ZELLIJ_LOG", &mux_log);
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name);
    let mut wrapper = pair.slave.spawn_command(cmd).expect("spawn exec wrapper");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let mut writer = pair.master.take_writer().expect("pty writer");
    let (tx, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        while reader.read(&mut byte).is_ok_and(|read| read == 1) {
            if tx.send(byte[0]).is_err() {
                break;
            }
        }
    });
    let mut seen = String::new();
    let mut read_until =
        |needle: &str, wrapper: &mut Box<dyn portable_pty::Child + Send + Sync>| {
            let start = seen.len();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !seen[start..].contains(needle) {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                match output.recv_timeout(remaining) {
                    Ok(byte) => seen.push(byte as char),
                    Err(_) => {
                        let _ = wrapper.kill();
                        panic!("the wrapper never printed {needle:?}: {seen}");
                    }
                }
            }
            seen.clone()
        };
    read_until("provider ready\r\n", &mut wrapper);
    let provider: u32 = std::fs::read_to_string(&pid_file)
        .expect("provider pid")
        .trim()
        .parse()
        .expect("numeric pid");

    rimz::harness::run::cancel_and_wake(&store, &run.run_id).expect("cancel the run");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while rimz::proc::process_liveness(provider, None) == rimz::proc::ProcessLiveness::Live {
        if std::time::Instant::now() >= deadline {
            let _ = wrapper.kill();
            panic!("the canceled run's provider {provider} still runs (keep={keep})");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let wait_for_exit = |wrapper: &mut Box<dyn portable_pty::Child + Send + Sync>| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while wrapper.try_wait().expect("poll wrapper").is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = wrapper.kill();
                panic!("the pane did not close (keep={keep})");
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    };
    let closes = || {
        std::fs::read_to_string(&mux_log)
            .unwrap_or_default()
            .matches("close-pane")
            .count()
    };
    if keep {
        let seen = read_until(
            "rimz: run canceled; --keep holds this pane; press Ctrl-C to close it",
            &mut wrapper,
        );
        assert!(
            wrapper.try_wait().expect("poll wrapper").is_none(),
            "a kept pane outlives its provider: {seen}"
        );
        assert_eq!(closes(), 0, "a kept pane stays open: {seen}");
        writer.write_all(b"\x03").expect("close the held pane");
    }
    wait_for_exit(&mut wrapper);
    assert_eq!(closes(), 1, "the pane closes once (keep={keep})");
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .expect("run")
            .status,
        rimz::store::run::RunStatus::Canceled
    );
}

#[cfg(unix)]
#[test]
fn a_canceled_kept_run_ends_its_provider_and_holds_its_pane() {
    a_canceled_run_ends_its_provider(true);
}

#[cfg(unix)]
#[test]
fn a_canceled_unkept_run_ends_its_provider_with_its_pane() {
    a_canceled_run_ends_its_provider(false);
}

/// The wrapper would refuse the same value inside the pane; the entry point
/// refuses it first, so no pane opens and no receipt or launch row appears.
#[cfg(unix)]
#[test]
fn an_unusable_startup_relaunch_wait_refuses_every_launch_doorway_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let caller = AgentSessionId::from("launch_root_caller");
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("provider-root-caller"),
                launch_id: Some(caller.clone()),
                agent_name: "caller".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("main".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .expect("seed the subagents caller");
    let events = || env.store().read_events().expect("read events").len();
    let seeded = events();
    for wait in ["", "18446744073709551615s"] {
        write_startup_relaunch_config(&env, &format!("startup-relaunch-wait = \"{wait}\""));
        for args in [
            vec!["agents", "codex"],
            vec!["agents", "codex", "-p", "hello"],
            vec!["subagents", "codex", "hello"],
        ] {
            let mut command = env.rimz();
            if args[0] == "subagents" {
                command
                    .env(rimz::harness::launch::ENV_AGENT_KIND, "codex")
                    .env(rimz::harness::launch::ENV_AGENT_ID, caller.as_str());
            }
            let output = command.args(&args).output().expect("run launch");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?} {wait:?}: {stderr}");
            assert!(
                stderr.contains("agents.startup-relaunch-wait")
                    && stderr.contains("0s through 24h")
                    && stderr.contains("rimz config set agents.startup-relaunch-wait 3s"),
                "{args:?} {wait:?}: {stderr}"
            );
            assert!(
                output.stdout.is_empty(),
                "{args:?} {wait:?} printed a receipt"
            );
            assert_eq!(events(), seeded, "{args:?} {wait:?} appended launch events");
        }
    }
}

#[cfg(unix)]
fn seed_provisional_agent_launch(env: &Env, launch_id: &str, agent_name: &str) {
    seed_launch(
        env,
        launch_id,
        agent_name,
        LaunchParams {
            role: Some("pruner".to_owned()),
            team: Some("trim".to_owned()),
            kind_ordinal: Some(1),
            ..LaunchParams::default()
        },
    );
}

#[cfg(unix)]
fn seed_launch(env: &Env, launch_id: &str, agent_name: &str, launch: LaunchParams) {
    crate::common::wait::seed_provisional_launch(env, "codex", launch_id, agent_name, launch);
}

#[cfg(unix)]
#[test]
fn host_skill_errors_refuse_before_launch_without_writes() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read, Skill]",
        "Claude base.",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\nskills: [not-installed]",
        "",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    let before = env.store().read_events().unwrap();
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["agents", "worker", "--isolation", "host"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    // The machine load leaves a name no root holds to the launch, whose own checkout decides it.
    let tier = env.project_root.join(".claude/skills");
    assert!(
        stderr.contains("error: profile 'worker': unknown skill 'not-installed'; searched ["),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("{:?}", tier.display().to_string())),
        "{stderr}"
    );
    let unread = env.project_root.join(".agents/skills");
    assert!(
        !stderr.contains(&format!("{:?}", unread.display().to_string())),
        "claude never reads .agents/skills, so installing there is no fix: {stderr}"
    );
    assert!(
        stderr.contains("]; install it in one of these roots or remove it from skills"),
        "{stderr}"
    );
    assert!(!stderr.contains("missing at"), "{stderr}");
    assert_eq!(env.store().read_events().unwrap().len(), before.len());
    assert!(!env.runtime_paths().prompt_dir().exists());
}

#[cfg(unix)]
#[test]
fn scoped_skill_errors_refuse_before_launch_without_writes() {
    if let Err(err) = rimz::sandbox::preflight(rimz::config::Isolation::Scoped) {
        crate::common::skip(&format!("bubblewrap unusable: {err}"));
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.home_root.join(".claude")).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read, Skill]",
        "Claude base.",
    );
    std::fs::write(
        env.rimz_home().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\nisolation: scoped\ntools: [Read, Skill]\nskills: [typo]\n---\n",
    )
    .unwrap();
    let before = env.store().read_events().unwrap();
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["agents", "worker"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("error: profile 'worker': unknown skill \"typo\"; searched ["),
        "{stderr}"
    );
    assert!(
        stderr.contains("]; install the skill or remove it from the profile"),
        "{stderr}"
    );
    assert_eq!(env.store().read_events().unwrap().len(), before.len());
    assert!(!env.runtime_paths().prompt_dir().exists());
}

/// A scoped agent whose profile now lists a skill no root holds (deleted since its launch) is
/// refused by the restart's preflight, before its pane is replaced or any record changes.
#[cfg(unix)]
#[test]
fn a_scoped_restart_refuses_a_listed_skill_gone_since_launch_before_the_respawn() {
    if let Err(err) = rimz::sandbox::preflight(rimz::config::Isolation::Scoped) {
        crate::common::skip(&format!("bubblewrap unusable: {err}"));
        return;
    }
    let env = Env::new();
    env.install_agent_hooks("claude");
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'scoped'\n",
    )
    .unwrap();
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\ntools: [Read, Skill]",
        "Claude base.",
    );
    std::fs::write(
        env.rimz_home().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\nisolation: scoped\ntools: [Read, Skill]\nskills: [gone]\n---\n",
    )
    .unwrap();
    register_paned_planner(
        &env,
        LaunchParams {
            profile: Some("worker".to_owned()),
            ..LaunchParams::default()
        },
        None,
    );
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "swap-shell", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = r#"[{"id": 1, "is_plugin": false, "tab_id": 1, "title": "claude", "pane_command": "claude"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let before = env.store().read_events().unwrap();
    let output = env
        .rimz()
        .args([
            "--mux",
            "zellij",
            "agents",
            "restart",
            "@planner",
            "--no-continue",
        ])
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("error: profile 'worker': unknown skill \"gone\"; searched ["),
        "{stderr}"
    );
    assert!(
        stderr.contains("]; install the skill or remove it from the profile"),
        "{stderr}"
    );
    let mux_log = std::fs::read_to_string(env.home_root.join("mux.log")).unwrap_or_default();
    assert!(!mux_log.contains("new-pane"), "{mux_log}");
    let after = env.store().read_events().unwrap();
    assert_eq!(after.len(), before.len(), "{after:#?}");
}

#[cfg(unix)]
#[test]
fn profile_isolation_is_preflighted_before_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home().join("agents")).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("agents/codex.md"),
        "---\ndescription: Base.\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("agents/boxed.md"),
        "---\ndescription: Boxed.\nharness: codex\nisolation: scoped\ntools: [Bash]\n---\n",
    )
    .unwrap();
    let shim_dir = write_env_dump_shim(&env, "codex");
    let bwrap = shim_dir.join("bwrap");
    std::fs::write(
        &bwrap,
        "#!/bin/sh\necho profile-bwrap-refuses >&2\nexit 1\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .env("PATH", path_with_front(&shim_dir))
        .args(["agents", "boxed"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("profile-bwrap-refuses"), "{stderr}");
    assert!(env.store().read_events().unwrap().is_empty());
    std::fs::write(
        env.rimz_home().join("agents/boxed.md"),
        "---\ndescription: Boxed.\nharness: codex\nisolation: host\ntools: [Bash]\n---\n",
    )
    .unwrap();
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .env("PATH", path_with_front(&shim_dir))
        .args(["agents", "explain", "boxed", "--json"])
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["isolation"], "host");
    assert_eq!(report["isolation_source"], "profile default boxed");
}

/// `--continue` preflights a matched session on the isolation it will run
/// under: the `--isolation` override, else the stored value, never the
/// machine default. A failing `bwrap` on PATH makes any sandbox preflight
/// refuse, so only the stored-sandbox case without an override reaches it.
#[cfg(unix)]
#[test]
fn cohort_resume_preflights_a_matched_session_on_its_effective_isolation() {
    use rimz::config::Isolation;

    for (stored, flag, needs_bwrap) in [
        (Some(Isolation::Scoped), None, true),
        (Some(Isolation::Host), None, false),
        (Some(Isolation::Scoped), Some("host"), false),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("codex");
        crate::common::trust_codex_preflight_hooks(&env);
        std::fs::create_dir_all(env.rimz_home()).expect("config directory");
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = \"scoped\"\n",
        )
        .expect("sandbox machine config");
        let shim_dir = write_env_dump_shim(&env, "codex");
        let bwrap = shim_dir.join("bwrap");
        std::fs::write(&bwrap, "#!/bin/sh\necho fake-bwrap-refuses >&2\nexit 1\n")
            .expect("write failing bwrap");
        let mut permissions = std::fs::metadata(&bwrap)
            .expect("bwrap metadata")
            .permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&bwrap, permissions).expect("chmod bwrap");

        let workspace = env.resolve_workspace(&env.project_root);
        let kind = AgentKind::new_unchecked("codex");
        let session_id = "closed-codex-session";
        let store = env.store();
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: session_id.into(),
                    launch_id: Some(session_id.into()),
                    agent_name: "quiet-otter".to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        isolation: stored,
                        ..LaunchParams::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        session_id,
                        u32::MAX,
                        None,
                    )),
                    worktree_path: Some(workspace.worktree_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed closed session");
        let transcript = env.home_root.join("closed.jsonl");
        std::fs::write(&transcript, "{}\n").expect("write conversation");
        let mut observation =
            AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Ended);
        observation.transcript_path = Some(transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                kind.as_str(),
                "SessionEnd",
                &observation,
            ))
            .expect("close session");

        let mut command = env.rimz();
        command
            .current_dir(&env.project_root)
            .env("PATH", path_with_front(&shim_dir))
            .args(["agents", "codex", "--continue"]);
        if let Some(flag) = flag {
            command.args(["--isolation", flag]);
        }
        let output = command.bounded_output().expect("resume exits");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // No room runs here, so a case that clears preflight stops at the
        // live-room check; the sandbox preflight refuses before it.
        assert!(!output.status.success(), "{stderr}");
        assert!(
            !stderr.contains("nothing to resume"),
            "the seeded session must match (stored={stored:?}, flag={flag:?}): {stderr}"
        );
        let expected = if needs_bwrap {
            "fake-bwrap-refuses"
        } else {
            "no live RimZ room"
        };
        assert!(
            stderr.contains(expected),
            "stored={stored:?}, flag={flag:?}: {stderr}"
        );
    }
}
#[test]
fn agent_launched_tier_routing_uses_exhausted_room_default() {
    let env = Env::new();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[tiers]\nsenior = ['opus', 'astra']\n[accounts.claude.work]\nhome = '/srv/work'\n").unwrap();
    for kind in ["claude", "codex"] {
        crate::common::write_definition(&env, "agents", kind, "description: Base", "Base.");
    }
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\ntier: senior\ntools: [Bash]",
        "",
    );
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store
        .begin_agent_launch_batch(
            &[rimz::store::writer::AgentLaunchRequest {
                kind: rimz::ids::AgentKind::new_unchecked("claude"),
                login: rimz::store::writer::LaunchLogin::Pinned("work".parse().unwrap()),
                agent_id: "caller".into(),
                name: rimz::store::writer::AgentLaunchName::Explicit("caller".into()),
                launch: Default::default(),
                run_id: None,
                prompt: None,
            }],
            rimz::store::writer::AgentLaunchScope {
                session_name: workspace.session_name,
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let runtime = env.runtime_paths();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries: [(
                rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude"))
                    .into(),
                rimz::agents::account::RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(
                                jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1),
                            ),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();
    let output = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "caller")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["kind"], "codex",
        "the exhausted room account routes to the next provider despite the caller's work account"
    );
    assert!(
        report["tier_skipped"]
            .as_array()
            .is_some_and(|skipped| !skipped.is_empty()),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn seats_of_one_batch_on_a_shared_account_set_its_history_aside_once() {
    let env = Env::new();
    let work = env.home_root.join("work");
    let native = env.home_root.join(".codex");
    for home in [&work, &native] {
        std::fs::create_dir_all(home.join("sessions")).unwrap();
    }
    std::fs::write(work.join("sessions/old.jsonl"), "before sharing").unwrap();
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[agents]\nisolation = \"host\"\n[accounts.codex.work]\nhome = {:?}\n",
            work.to_str().unwrap()
        ),
    )
    .unwrap();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let seats = ["launch_seat_a", "launch_seat_b"];
    let seat = |id: &str| rimz::store::writer::AgentLaunchRequest {
        kind: AgentKind::new_unchecked("codex"),
        login: rimz::store::writer::LaunchLogin::Pinned("work".parse().unwrap()),
        agent_id: id.into(),
        name: rimz::store::writer::AgentLaunchName::Explicit(id.replace('_', "-")),
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    env.store()
        .begin_agent_launch_batch(
            &seats.map(seat),
            rimz::store::writer::AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let shim_dir = write_env_dump_shim(&env, "codex");
    for id in seats {
        let mut request = fresh_exec("codex", None);
        request.identity.name = Some(id.replace('_', "-"));
        request.identity.launch_id = Some(id.to_owned());
        request.identity.params.login = Some("work".parse().unwrap());
        env.rimz()
            .args(exec_args(&env, &request))
            .arg("--root")
            .arg(&env.project_root)
            .env_remove("CODEX_HOME")
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim_dir))
            .env(
                "RIMZ_TEST_AGENT_ENV_DUMP",
                env.home_root.join(format!("{id}.env")),
            )
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("zellij.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
            .assert_success_within_timeout("launch one seat of the batch");
    }
    assert_eq!(
        std::fs::read_link(work.join("sessions")).unwrap(),
        std::path::Path::new("../.codex/sessions")
    );
    let stamps: Vec<_> = std::fs::read_dir(work.join(".rimz-aside"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [stamp] = &stamps[..] else {
        panic!("expected one set-aside directory, found {stamps:?}");
    };
    assert_eq!(
        std::fs::read_to_string(stamp.join("sessions/old.jsonl")).unwrap(),
        "before sharing"
    );
}

#[cfg(unix)]
#[test]
fn unreachable_rimz_reference_warns_on_stderr_and_card_and_the_agent_starts() {
    use rimz::config::PromptSource;

    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "reference-shell", &[]);
    let shim = write_env_dump_shim(&env, "codex");
    let probe = env.home_root.join("reference-provider-env");
    let prompt = env.home_root.join("reference-prompt.md");
    std::fs::write(
        &prompt,
        "Watch with rimz(watch); hand off with rimz(nope).\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::new(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "agent",
            "agent.launched",
            serde_json::json!({"agent_id": "launch-reference", "launch_id": "launch-reference",
            "agent_name": "reference-agent", "agent_name_explicit": true, "state": "starting"}),
        ))
        .unwrap();
    let mut request = ExecRequest::bare_launch(AgentKind::new_unchecked("codex"), Vec::new());
    request.identity.launch_id = Some("launch-reference".into());
    request.identity.name = Some("reference-agent".into());
    request.system_prompt_file = Some(PromptSource::File(prompt));
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &probe)
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(probe.is_file(), "the provider never started: {stderr}");
    let expected = "the system prompt names rimz(nope), which this launch reaches neither as a \
                    tool of RimZ's MCP server nor as a callable skill; the agent starts without it";
    let warnings: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("rimz: "))
        .filter(|text| text.contains("rimz("))
        .collect();
    assert_eq!(warnings, [expected], "{stderr}");
    let shown = env
        .rimz()
        .args(["agents", "show", "@reference-agent", "--json"])
        .bounded_output()
        .unwrap();
    assert!(shown.status.success(), "{shown:?}");
    let report: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    let card = report["agent"]["launch_warnings"].as_array().unwrap();
    assert!(card.iter().any(|warning| warning == expected), "{report}");
    assert!(
        !card.iter().any(|warning| warning
            .as_str()
            .is_some_and(|text| text.contains("rimz(watch)"))),
        "{report}"
    );
}

#[test]
fn explain_preserves_override_lines_tuning_sources_and_toml_chains_across_routing() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n\
         [tiers]\nintern = ['luna', 'haiku']\njunior = ['sonnet']\n\
         senior = ['opus', 'sol']\nprincipal = ['fable']\n",
    )
    .unwrap();
    for (tree, name, fm, body) in [
        (
            "agents",
            "claude",
            "description: Claude base\ntools: [Read]\neffort: medium",
            "Claude house.",
        ),
        (
            "agents",
            "codex",
            "description: Codex base\ntools: [Read]\neffort: medium\nfast: off",
            "Codex house.",
        ),
        (
            "agents",
            "mdp",
            "description: Mdp\nharness: codex\nmodel: sol\neffort: low\nfast: on\n\
             budget: 7\ntools: [Bash, Read]",
            "Mdp craft.",
        ),
        (
            "agents",
            "lead",
            "description: Lead\nharness: claude\nmodel: opus\ntools: [Read]",
            "Lead craft.",
        ),
    ] {
        crate::common::write_definition(&env, tree, name, fm, body);
    }
    crate::common::write_repo_definition(
        &env,
        "agents",
        "tl",
        "description: Tl\nharness: claude\neffort: high",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "agents",
        "tk",
        "description: Tk\nharness: codex\neffort: low\nfast: off",
        "",
    );
    crate::common::write_repo_definition(
        &env,
        "subagents",
        "tsub",
        "description: Tsub\nharness: claude\neffort: high",
        "",
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    let explain = |args: &[&str]| -> serde_json::Value {
        let output = env
            .rimz()
            .args(["agents", "explain"])
            .args(args)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };

    // Harness-base L under `--harness codex --tier senior` picks codex's tier row and codex base
    // tuning.
    let bare_tier = explain(&["claude", "--harness", "codex", "--tier", "senior"]);
    assert_eq!(bare_tier["kind"], "codex", "{bare_tier}");
    assert_eq!(bare_tier["model"], "sol", "{bare_tier}");
    assert_eq!(bare_tier["effort"], "medium", "{bare_tier}");
    assert_eq!(
        bare_tier["effort_source"], "harness base codex",
        "{bare_tier}"
    );
    assert_eq!(bare_tier["fast"], false, "{bare_tier}");
    assert_eq!(
        bare_tier["fast_source"], "harness base codex",
        "{bare_tier}"
    );
    assert_eq!(
        bare_tier["profile"]["chain"],
        serde_json::json!(["claude", "codex"]),
        "{bare_tier}"
    );
    assert!(
        bare_tier["prompt"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|src| src["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("agents/codex.md"))),
        "{bare_tier}"
    );

    // Markdown L writing `model: opus` refuses `--harness codex` alone with profile facts, and
    // takes codex base tuning once `--tier` or `--model` supplies a codex-compatible model.
    env.rimz()
        .args(["agents", "explain", "lead", "--harness", "codex"])
        .assert()
        .failure()
        .stderr(
            contains("Agent profile `lead` runs `opus`, a Claude model")
                .and(contains("`--harness` alone does not change the model")),
        );
    for args in [
        &["lead", "--harness", "codex", "--tier", "senior"][..],
        &["lead", "--harness", "codex", "--model", "astra"][..],
    ] {
        let report = explain(args);
        assert_eq!(report["effort"], "medium", "{args:?}: {report}");
        assert_eq!(
            report["effort_source"], "harness base codex",
            "{args:?}: {report}"
        );
        assert_eq!(report["fast"], false, "{args:?}: {report}");
        assert_eq!(
            report["fast_source"], "harness base codex",
            "{args:?}: {report}"
        );
    }

    // Project TOML profiles stay working across `--harness` + `--model` pins and subagent scope.
    let tl = explain(&["tl", "--harness", "codex", "--model", "astra"]);
    assert_eq!(tl["kind"], "codex", "{tl}");
    assert_eq!(tl["effort"], "high", "{tl}");
    assert_eq!(tl["effort_source"], "profile tl", "{tl}");
    assert_eq!(tl["fast"], false, "{tl}");
    assert_eq!(tl["fast_source"], "harness base codex", "{tl}");

    let tsub = explain(&[
        "tsub",
        "--subagent-profile",
        "--harness",
        "codex",
        "--model",
        "astra",
    ]);
    assert_eq!(tsub["kind"], "codex", "{tsub}");
    assert_eq!(tsub["effort"], "high", "{tsub}");
    assert_eq!(tsub["fast"], false, "{tsub}");
}

#[test]
fn subagent_profile_with_model_inherit_on_cli_paths_without_parent() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base\nmodel: sonnet\ntools: [Read]",
        "Claude base.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "general",
        "description: General worker\nmodel: inherit\neffort: low\ncapabilities: [read]",
        "General worker.",
    );
    crate::common::write_definition(
        &env,
        "subagents",
        "pinned",
        "description: Pinned worker\nharness: claude\nmodel: inherit\neffort: low",
        "Pinned worker.",
    );

    // Kindless inherit profile has no parent on `agents explain --subagent-profile`: refuses with
    // fix.
    let refused = env
        .rimz()
        .args(["agents", "explain", "general", "--subagent-profile"])
        .bounded_output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("pass `--model`") && !stderr.contains("--tier"),
        "{stderr}"
    );

    // Supplying --harness alone on kindless inherit refuses with subagent profile facts; pairing
    // --harness with --model launches cleanly without literal "inherit".
    env.rimz()
        .args([
            "agents",
            "explain",
            "general",
            "--subagent-profile",
            "--harness",
            "claude",
        ])
        .assert()
        .failure()
        .stderr(
            contains("Subagent profile `general` inherits your model")
                .and(contains("`--harness` alone does not change the model")),
        );
    let with_agent = env
        .rimz()
        .args([
            "agents",
            "explain",
            "general",
            "--subagent-profile",
            "--harness",
            "claude",
            "--model",
            "sonnet",
            "--json",
        ])
        .bounded_output()
        .unwrap();
    assert!(
        with_agent.status.success(),
        "{}",
        String::from_utf8_lossy(&with_agent.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&with_agent.stdout).unwrap();
    assert_eq!(report["kind"], "claude");
    assert_eq!(report["model"], "sonnet");
    assert!(
        !report["provider_argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "inherit"),
        "{report}"
    );

    // Pinned inherit profile runs without a parent using the harness base's model.
    let pinned = env
        .rimz()
        .args([
            "agents",
            "explain",
            "pinned",
            "--subagent-profile",
            "--json",
        ])
        .bounded_output()
        .unwrap();
    assert!(
        pinned.status.success(),
        "{}",
        String::from_utf8_lossy(&pinned.stderr)
    );
    let pinned_report: serde_json::Value = serde_json::from_slice(&pinned.stdout).unwrap();
    assert_eq!(pinned_report["kind"], "claude");
    assert_eq!(pinned_report["model"], "sonnet");
    assert!(
        !pinned_report["provider_argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "inherit"),
        "{pinned_report}"
    );

    // Launch-time --model inherit refuses on CLI too.
    let flag_refused = env
        .rimz()
        .args([
            "agents",
            "explain",
            "pinned",
            "--subagent-profile",
            "--model",
            "inherit",
        ])
        .bounded_output()
        .unwrap();
    assert!(!flag_refused.status.success());
    let flag_stderr = String::from_utf8_lossy(&flag_refused.stderr);
    assert!(
        flag_stderr.contains(
            "error: `--model inherit` is not a launch model: `inherit` belongs in a subagent \
             profile's `model:`; pass a concrete model or omit `--model`"
        ),
        "{flag_stderr}"
    );

    // `rimz agents validate` accepts both profiles and prints inherit cleanly.
    let validated = env
        .rimz()
        .args(["agents", "validate"])
        .bounded_output()
        .unwrap();
    assert!(
        validated.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&validated.stdout),
        String::from_utf8_lossy(&validated.stderr)
    );
    let stdout = String::from_utf8_lossy(&validated.stdout);
    assert!(
        stdout.contains("general") && stdout.contains("inherit"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn legacy_agent_override_diagnostic_emits_only_at_real_launch_and_never_on_second_replay() {
    use rimz::diag::record::{DiagEvent, DiagSeverity};
    use rimz::harness::resume::{
        ResumeContext, SingleResumeOptions, plan_recorded_resume, plan_resume,
    };

    let decode_argv = |argv: &[String]| -> rimz::harness::launch::ExecRequest {
        let path = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .expect("exec request path");
        let payload = std::fs::read_to_string(path).expect("exec request contents");
        let worktree = argv.windows(2).find_map(|pair| {
            (pair[0] == "--worktree-path").then(|| std::path::Path::new(&pair[1]))
        });
        let kind = &argv
            .windows(3)
            .find(|words| words[0] == "agents" && words[1] == "exec")
            .expect("exec wrapper")[2];
        rimz::harness::launch::decode_exec_request(kind, worktree, &payload)
            .expect("decode exec request")
    };

    let env = Env::new();
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (name, front, body) in [
        (
            "claude",
            "description: Claude base\ntools: [Read]",
            "Claude.",
        ),
        (
            "worker",
            "description: Worker\nharness: claude\nmodel: opus\neffort: high",
            "Work.",
        ),
        (
            "reviewer",
            "description: Reviewer\nharness: claude\nmodel: sonnet\neffort: low",
            "Review.",
        ),
    ] {
        crate::common::write_definition(&env, "agents", name, front, body);
    }
    let workspace = env.resolve_workspace(&env.project_root);
    let session_id = AgentSessionId::from("legacy-diag-sess");
    let launch_id = AgentSessionId::from("launch_legacy_diag");
    let kind = AgentKind::new_unchecked("claude");
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: session_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: "legacy-otter".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("worker".to_owned()),
                    isolation: Some(rimz::config::Isolation::Host),
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        model: Some("opus".to_owned()),
                        effort: Some("high".to_owned()),
                        agent: Some("reviewer".to_owned()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();

    let discard_records = || {
        env.diag_records(&workspace.session_name)
            .into_iter()
            .filter(|rec| matches!(rec.event, DiagEvent::LegacyAgentOverrideDiscarded { .. }))
            .collect::<Vec<_>>()
    };

    // 1. Preview (`rimz agents explain @legacy-otter --json`) emits zero diagnostics.
    env.rimz()
        .args(["agents", "explain", "@legacy-otter", "--json"])
        .assert()
        .success();
    assert!(
        discard_records().is_empty(),
        "explain must emit zero discard diagnostics"
    );

    // 2. Store fold, hibernation preflight (`restart_posture`), resume planning, and team-restore
    //    hold planning emit zero diagnostics.
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let stored = audit
        .agents
        .iter()
        .find(|row| row.agent_id == session_id)
        .expect("stored legacy agent")
        .clone();
    let machine = rimz::config::MachineConfig::parse_text(
        &env.rimz_home().join("config.toml"),
        &std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap(),
        &env.rimz_home(),
    )
    .unwrap();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();
    let _ =
        rimz::launcher::swap::restart_posture(&stored, &[], &env.project_root, &machine).unwrap();
    let runtime = env.runtime_paths();
    let resume_ctx = ResumeContext {
        in_place: false,
        project_root: Some(&env.project_root),
        workspace_id: &workspace.workspace_id,
        rimz_bin: &env.rimz_bin(),
        runtime: &runtime,
        profiles: &effective.profiles,
        subagent_profiles: &effective.subagent_profiles,
        selection: &rimz::config::Selection::default(),
        max: 10,
        accounts: &machine.accounts,
    };
    let (first_plan, _) = plan_recorded_resume(
        &stored,
        resume_ctx,
        &SingleResumeOptions::default(),
        |_| true,
        |_| true,
    );
    assert!(first_plan.skipped.is_empty(), "{:?}", first_plan.skipped);
    let _ = plan_resume(&audit.agents, &audit.ended, resume_ctx, |_| true, |_| true);
    // Building a team-restore / hibernation hold command (`rimz agents exec --hibernate-hold`)
    // emits zero discard diagnostics too.
    let hold_request = rimz::harness::launch::HibernateHoldRequest {
        workspace_id: workspace.workspace_id.clone(),
        session_name: workspace.session_name.clone(),
        project_root: env.project_root.clone(),
        kind: kind.clone(),
        agent_id: session_id.clone(),
        launch_id: Some(launch_id.clone()),
        name: Some("legacy-otter".to_owned()),
        handle: Some("legacy-otter".to_owned()),
        epoch: None,
        cwd: Some(env.project_root.clone()),
        entered_worktree: None,
        close_pane_on_exit: false,
        attach_on_start: false,
        wake_error: None,
        wake_retry: None,
        since: None,
        reclaimed_bytes: 0,
    };
    let _hold_argv =
        rimz::harness::launch::hibernate_hold_argv(&env.rimz_bin(), &runtime, &hold_request)
            .unwrap();
    assert!(
        discard_records().is_empty(),
        "preflight, plan, and hold must emit zero discard diagnostics"
    );

    // 3. Actual relaunch through `rimz agents exec` emits exactly one diagnostic after spawn and
    //    writes the converted record on attach.
    let shim_path = write_env_dump_shim(&env, "claude");
    let shim_dir = shim_path.parent().expect("shim dir");
    let dump = env.home_root.join("legacy-diag-env.dump");
    let first_argv = &first_plan.tabs[0].layout.columns[0].panes[0].argv;
    let first_req = decode_argv(first_argv);
    assert_eq!(
        first_req.discarded_legacy_agent.as_deref(),
        Some("reviewer")
    );
    assert_eq!(
        first_req
            .identity
            .params
            .record
            .as_ref()
            .and_then(|r| r.agent.as_deref()),
        None
    );
    env.rimz()
        .args(&first_argv[1..])
        .arg("--root")
        .arg(&env.project_root)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .env("TMUX_PANE", "%9")
        .assert_success_within_timeout("first legacy resume exec");

    let after_first = discard_records();
    assert_eq!(after_first.len(), 1, "{after_first:#?}");
    assert_eq!(after_first[0].severity, DiagSeverity::Info);
    assert_eq!(
        after_first[0].event,
        DiagEvent::LegacyAgentOverrideDiscarded {
            agent_kind: kind.clone(),
            agent_id: Some(session_id.clone()),
            agent_name: Some("legacy-otter".to_owned()),
            discarded: "reviewer".to_owned(),
        }
    );

    // 4. The next replay of the now-converted row emits zero new diagnostics.
    let converted = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|row| row.agent_id == session_id)
        .expect("converted row");
    assert_eq!(
        converted
            .record
            .as_deref()
            .and_then(|record| record.agent.as_deref()),
        None
    );
    let (second_plan, _) = plan_recorded_resume(
        &converted,
        resume_ctx,
        &SingleResumeOptions::default(),
        |_| true,
        |_| true,
    );
    let second_argv = &second_plan.tabs[0].layout.columns[0].panes[0].argv;
    let second_req = decode_argv(second_argv);
    assert_eq!(second_req.discarded_legacy_agent, None);
    env.rimz()
        .args(&second_argv[1..])
        .arg("--root")
        .arg(&env.project_root)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .env("TMUX_PANE", "%9")
        .assert_success_within_timeout("second converted resume exec");
    assert_eq!(
        discard_records().len(),
        1,
        "second replay of converted row must emit no new diagnostic"
    );
}

#[cfg(unix)]
#[test]
fn explain_and_fresh_cli_paths_enforce_a3_and_a4_harness_pin_rules() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("antigravity");
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (tree, name, fm) in [
        (
            "agents",
            "claude",
            "description: Claude base\ntools: [Read]",
        ),
        ("agents", "codex", "description: Codex base\ntools: [Read]"),
        ("agents", "pi", "description: Pi base\ntools: [Read]"),
        (
            "agents",
            "antigravity",
            "description: Antigravity base\ntools: [Read]",
        ),
        (
            "agents",
            "writer",
            "description: Writer\nmodel: opus\ntools: [Read]",
        ),
        (
            "subagents",
            "helper",
            "description: Helper\nharness: claude\nmodel: opus\ntools: [Read]",
        ),
    ] {
        crate::common::write_definition(&env, tree, name, fm, &format!("{name} base."));
    }

    let explain = |args: &[&str]| -> serde_json::Value {
        let output = env
            .rimz()
            .args(["agents", "explain"])
            .args(args)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };

    // A3(1): plain profile writing `model: opus` -> Claude + opus.
    let plain = explain(&["writer"]);
    assert_eq!(plain["kind"], "claude", "{plain}");
    assert_eq!(plain["model"], "opus", "{plain}");

    // A3(2): `--harness pi` alone refuses in CLI flag terms even for a model client.
    env.rimz()
        .args(["agents", "explain", "writer", "--harness", "pi"])
        .assert()
        .failure()
        .stderr(
            contains("Agent profile `writer` runs `opus`, a Claude model")
                .and(contains("`--harness` alone does not change the model"))
                .and(contains("Pass the `--model` or `--tier` you want")),
        );

    // A3(3): `--model opus --harness pi` explains Pi + opus.
    let on_pi_explicit = explain(&["writer", "--model", "opus", "--harness", "pi"]);
    assert_eq!(on_pi_explicit["kind"], "pi", "{on_pi_explicit}");
    assert_eq!(on_pi_explicit["model"], "opus", "{on_pi_explicit}");

    // A3(4): `--harness codex` alone refuses with profile facts; `--harness codex --model opus`
    // refuses as incompatible in CLI flag terms.
    env.rimz()
        .args(["agents", "explain", "writer", "--harness", "codex"])
        .assert()
        .failure()
        .stderr(
            contains("Agent profile `writer` runs `opus`, a Claude model")
                .and(contains("`--harness` alone does not change the model"))
                .and(contains("--model"))
                .and(contains("--tier")),
        );
    env.rimz()
        .args([
            "agents",
            "explain",
            "writer",
            "--harness",
            "codex",
            "--model",
            "opus",
        ])
        .assert()
        .failure()
        .stderr(
            contains("`opus` is a Claude model, and harness `codex` cannot run it").and(contains(
                "pass a Codex `--model` or `--tier`, or drop `--harness`",
            )),
        );

    // A3(5): `--model neon` moves to Antigravity + neon.
    let on_neon = explain(&["writer", "--model", "neon"]);
    assert_eq!(on_neon["kind"], "antigravity", "{on_neon}");
    assert_eq!(on_neon["model"], "neon", "{on_neon}");

    // A3(6): `--harness nosuch` refuses listing registered runtime names.
    env.rimz()
        .args(["agents", "explain", "writer", "--harness", "nosuch"])
        .assert()
        .code(2)
        .stderr(
            contains("nosuch")
                .and(contains("claude"))
                .and(contains("codex"))
                .and(contains("pi"))
                .and(contains("opencode-mini")),
        );

    // A4 fresh same-pane exec path refuses `--harness codex` alone (and incompatible pair) before
    // placement, rendering CLI flag terms.
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        Vec::new(),
    );
    env.rimz()
        .args(["--mux", "zellij", "agents", "writer", "--harness", "codex"])
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ_PANE_ID", "1")
        .assert()
        .failure()
        .stderr(
            contains("Agent profile `writer` runs `opus`, a Claude model")
                .and(contains("`--harness` alone does not change the model"))
                .and(contains("--model"))
                .and(contains("--tier")),
        );

    // A4 fresh `rimz subagents` path refuses `--harness codex` alone before placement, rendering
    // CLI flag terms through `exit_print_usage_error` (`-p`) as well.
    crate::common::wait::register_calling_agent(&env);
    let mut subagent_cmd = crate::common::wait::agent_wait(&env);
    subagent_cmd
        .args([
            "--mux",
            "zellij",
            "subagents",
            "helper",
            "--harness",
            "codex",
            "Audit this.",
        ])
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ_PANE_ID", "1");
    subagent_cmd.assert().failure().stderr(
        contains("Subagent profile `helper` runs `opus`, a Claude model")
            .and(contains("`--harness` alone does not change the model"))
            .and(contains("--model"))
            .and(contains("--tier")),
    );
}

#[cfg(unix)]
#[test]
fn agents_explain_fileless_variant_with_harness_reports_target_chain() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (name, fm) in [
        ("opencode", "description: OpenCode base\ntools: [Read]"),
        ("codex", "description: Codex base\ntools: [Read]"),
    ] {
        crate::common::write_definition(&env, "agents", name, fm, &format!("{name} base."));
    }
    let output = env
        .rimz()
        .args([
            "agents",
            "explain",
            "opencode-mini",
            "--harness",
            "codex",
            "--model",
            "gpt-5.4",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["kind"], "codex", "{report}");
    assert_eq!(
        report["profile"]["chain"],
        serde_json::json!(["codex"]),
        "fileless variant under --harness codex must report codex chain, not opencode: {report}"
    );
}

#[test]
fn profile_listings_keep_parity_across_key_spellings() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for (tree, name, fm) in [
        (
            "agents",
            "claude",
            "description: Claude base\nharness: claude\nmodel: sonnet\neffort: medium\ntools: [Read]",
        ),
        (
            "agents",
            "codex",
            "description: Codex base\nmodel: astra\neffort: high\ntools: [Read]",
        ),
        (
            "agents",
            "opencode",
            "description: OpenCode base\nmodel: opus\neffort: low\ntools: [Read]",
        ),
        (
            "agents",
            "coder",
            "description: Harness-only profile\nharness: claude",
        ),
        (
            "agents",
            "reviewer",
            "description: Profile with parent\nextends: coder\neffort: high",
        ),
        (
            "agents",
            "mini",
            "description: Variant profile\nharness: opencode-mini",
        ),
        (
            "agents",
            "mini-child",
            "description: Child of variant\nextends: mini\neffort: high",
        ),
        (
            "agents",
            "routed",
            "description: Model-routed profile\nmodel: astra\neffort: medium",
        ),
        (
            "subagents",
            "scout",
            "description: Subagent following agents parent\nextends: reviewer",
        ),
    ] {
        crate::common::write_definition(&env, tree, name, fm, &format!("{name} prompt."));
    }

    let list_rows = |args: &[&str]| {
        let output = env
            .rimz()
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        let mut rows = json
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                assert!(
                    entry.get("agent").is_none(),
                    "retired `agent` key must not appear: {entry}"
                );
                (
                    entry["name"].as_str().unwrap().to_owned(),
                    entry["harness"].as_str().map(str::to_owned),
                    entry["model"].as_str().map(str::to_owned),
                    entry["effort"].as_str().map(str::to_owned),
                )
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };

    let row = |name: &str, harness: &str, model: &str, effort: &str| {
        (
            name.to_owned(),
            Some(harness.to_owned()),
            Some(model.to_owned()),
            Some(effort.to_owned()),
        )
    };
    assert_eq!(
        list_rows(&["agents", "profiles", "--json"]),
        vec![
            row("claude", "claude", "sonnet", "medium"),
            row("coder", "claude", "sonnet", "medium"),
            row("codex", "codex", "astra", "high"),
            row("mini", "opencode", "opus", "low"),
            row("mini-child", "opencode", "opus", "high"),
            row("opencode", "opencode", "opus", "low"),
            row("opencode-mini", "opencode", "opus", "low"),
            row("reviewer", "claude", "sonnet", "high"),
            row("routed", "codex", "astra", "medium"),
        ]
    );
    assert_eq!(
        list_rows(&["subagents", "profiles", "--json"]),
        vec![
            row("claude", "claude", "sonnet", "medium"),
            row("codex", "codex", "astra", "high"),
            row("opencode", "opencode", "opus", "low"),
            row("opencode-mini", "opencode", "opus", "low"),
            row("scout", "claude", "sonnet", "high"),
        ]
    );
}

#[cfg(unix)]
#[test]
fn live_team_readds_one_closed_seat_and_keeps_held_and_whole_team_running() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: lead,coder\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: coder, profile: worker}",
        "Complete the work.",
    );
    env.rimz()
        .args(["worktree", "new", "topic"])
        .assert()
        .success();
    let worktree =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
    let worktree = canonical(&worktree);
    crate::common::trust_claude_project(&env, &worktree);
    // Keep uncommitted files in the tree to prove re-adding leaves them intact.
    let wip = worktree.join("wip.txt");
    std::fs::write(&wip, "in progress\n").unwrap();
    let forge_team: rimz::config::Team = toml::from_str(concat!(
        "stages = ['Build']\nleader = 'lead'\n",
        "[[roles]]\nrole = 'lead'\nprofile = 'worker'\nowns = ['Build']\n",
        "[[roles]]\nrole = 'coder'\nprofile = 'worker'",
    ))
    .unwrap();
    let notes_dir = rimz::harness::team_notes::register(
        &env.store(),
        &worktree,
        "forge",
        &forge_team,
        rimz::harness::team_notes::Launch::Fresh,
    )
    .unwrap()
    .expect("staged team notes dir");
    // Mark the board Done so we prove re-adding into a live team never rotates `.rimz/team`.
    std::fs::write(notes_dir.join("blackboard.md"), "Stage: Done\n").unwrap();

    let lane = rimz::worktree::own_lane(&env.project_root, &worktree);
    let append_member = |session_id: &str,
                         name: Option<&str>,
                         role: &str,
                         pane: &str,
                         live_owner: bool,
                         signal: LifecycleSignal| {
        let observation = AgentLifecycleObservation {
            agent_name: name.map(str::to_owned),
            pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
            runtime_owner: live_owner.then(|| {
                rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    session_id,
                    env.agent_owner_pid(),
                    None,
                )
            }),
            worktree_path: Some(worktree.display().to_string()),
            launch: LaunchParams {
                lane: Some(lane.clone()),
                team: Some("forge".to_owned()),
                role: Some(role.to_owned()),
                ..Default::default()
            },
            ..AgentLifecycleObservation::new(Some(session_id.into()), signal)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    };
    append_member(
        "lead-sess",
        Some("lead-pet"),
        "lead",
        "zellij:terminal_3",
        true,
        LifecycleSignal::Registered,
    );
    append_member(
        "coder-dead",
        Some("dead-coder"),
        "coder",
        "zellij:terminal_4",
        false,
        LifecycleSignal::Registered,
    );
    append_member(
        "coder-dead",
        Some("dead-coder"),
        "coder",
        "zellij:terminal_4",
        false,
        LifecycleSignal::Ended,
    );

    let launch_events = || -> Vec<AgentLaunchPayload> {
        env.store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.kind() {
                EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting => {
                    Some(payload.clone())
                }
                _ => None,
            })
            .collect()
    };
    let run_zellij = |cwd: &std::path::Path, log_name: &str, panes: &[u64], args: &[&str]| {
        let log = env.home_root.join(log_name);
        let _ = std::fs::remove_file(&log);
        let panes_json = serde_json::Value::Array(
            panes
                .iter()
                .map(|id| {
                    serde_json::json!({
                        "id": id,
                        "is_plugin": false,
                        "tab_id": 1,
                        "title": "claude",
                        "pane_command": "claude",
                    })
                })
                .collect(),
        )
        .to_string();
        let output = env
            .rimz()
            .current_dir(cwd)
            .args(["--mux", "zellij"])
            .args(args)
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_TEST_ZELLIJ_TRACE_CONTEXT", "1")
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
                "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_1 sh\n",
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes_json)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let trace = std::fs::read_to_string(&log).unwrap_or_default();
        (output, trace)
    };

    // 1. Re-add closed coder without a prompt from the project root (dirty tree, Done board).
    let before = launch_events().len();
    let (out, trace) = run_zellij(
        &env.project_root,
        "readd-no-prompt.log",
        &[1, 3],
        &["agents", "forge.coder", "-w", "topic"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains(
            "forge#topic is already running without its coder seat; starting a fresh one"
        ),
        "stderr={stderr}"
    );
    assert!(
        stdout.contains("launched forge in worktree #topic")
            && stdout.contains("@coder")
            && !stdout.contains("<- leader"),
        "stdout={stdout}"
    );
    let launches = launch_events();
    assert_eq!(launches.len(), before + 1, "launches={launches:?}");
    let added = launches.last().unwrap();
    assert_eq!(added.launch.team.as_deref(), Some("forge"));
    assert_eq!(added.launch.role.as_deref(), Some("coder"));
    assert_eq!(added.launch.lane.as_ref(), Some(&lane));
    assert_eq!(added.prompt, None);
    assert!(trace.contains("new-tab"), "trace={trace}");
    assert!(
        !trace.contains("focus-pane-id\tterminal_3"),
        "trace={trace}"
    );
    assert!(
        env.store().list_messages().unwrap().is_empty(),
        "re-add must dispatch no message to live members"
    );
    assert_eq!(std::fs::read_to_string(&wip).unwrap(), "in progress\n");
    assert_eq!(
        canonical(&worktree.join(".rimz/team")),
        canonical(&notes_dir),
        "re-adding a seat to a live team must keep its .rimz/team archive even at Done"
    );

    let end_last_starting_launch = || {
        let added = launch_events().pop().expect("starting launch to end");
        let obs = AgentLifecycleObservation {
            launch_id: Some(added.agent_id.clone()),
            worktree_path: Some(worktree.display().to_string()),
            ..AgentLifecycleObservation::new(Some(added.agent_id), LifecycleSignal::Ended)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &obs,
            ))
            .unwrap();
    };

    let before_starting_refusal = launch_events().len();
    let (starting_refused, _trace) = run_zellij(
        &env.project_root,
        "readd-starting-refused.log",
        &[1, 3],
        &["agents", "forge.coder", "-w", "topic", "too soon"],
    );
    assert_eq!(starting_refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&starting_refused.stderr).contains(
            "forge#topic is still starting its coder seat; run the launch again in a moment"
        ),
        "stderr={}",
        String::from_utf8_lossy(&starting_refused.stderr)
    );
    assert_eq!(launch_events().len(), before_starting_refusal);
    end_last_starting_launch();

    // 2. Re-add closed coder with a prompt and --timeout (accepted on a fresh seat).
    let before = launch_events().len();
    let (out, trace) = run_zellij(
        &env.project_root,
        "readd-prompt.log",
        &[1, 3],
        &[
            "agents",
            "forge.coder",
            "-w",
            "topic",
            "--timeout",
            "1h",
            "fix the build",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains(
            "forge#topic is already running without its coder seat; starting a fresh one"
        ),
        "stderr={stderr}"
    );
    assert!(
        stdout.contains("  prompt    → @coder  \"fix the build\"\n"),
        "stdout={stdout}"
    );
    let launches = launch_events();
    assert_eq!(launches.len(), before + 1, "launches={launches:?}");
    let added = launches.last().unwrap();
    assert_eq!(added.launch.team.as_deref(), Some("forge"));
    assert_eq!(added.launch.role.as_deref(), Some("coder"));
    assert_eq!(added.prompt.as_deref(), Some("fix the build"));
    assert!(
        !trace.contains("focus-pane-id\tterminal_3"),
        "trace={trace}"
    );
    assert!(env.store().list_messages().unwrap().is_empty());
    end_last_starting_launch();

    // 3. Bare role with `-w topic` from inside the team's lane re-adds the closed seat.
    let before = launch_events().len();
    let (out, _trace) = run_zellij(
        &worktree,
        "readd-bare-role.log",
        &[1, 3],
        &["agents", "coder", "-w", "topic"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains(
            "forge#topic is already running without its coder seat; starting a fresh one"
        ),
        "stderr={stderr}"
    );
    let launches = launch_events();
    assert_eq!(launches.len(), before + 1, "launches={launches:?}");
    let added = launches.last().unwrap();
    assert_eq!(added.launch.team.as_deref(), Some("forge"));
    assert_eq!(added.launch.role.as_deref(), Some("coder"));
    assert_eq!(added.launch.lane.as_ref(), Some(&lane));
    end_last_starting_launch();

    // 3b. A loop-driven CLI launch (`RIMZ_LOOP_FIRE` with no `RIMZ_AGENT_ID`) does not re-add an
    //     unheld role to a live team; it keeps the base missing-seat refusal.
    let before = launch_events().len();
    let loop_fire = rimz::ids::FireId::new(&rimz::ids::TaskId::new());
    let loop_log = env.home_root.join("loop-fire-readd.log");
    let loop_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args([
            "--mux",
            "zellij",
            "agents",
            "forge.coder",
            "-w",
            "topic",
            "fire check",
        ])
        .env("RIMZ_LOOP_FIRE", loop_fire.as_str())
        .env("RIMZ_LOOP_TASK", "nightly")
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_TEST_ZELLIJ_TRACE_CONTEXT", "1")
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env("RIMZ_TEST_ZELLIJ_LOG", &loop_log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    assert_eq!(loop_out.status.code(), Some(1));
    let loop_stderr = String::from_utf8_lossy(&loop_out.stderr);
    assert!(
        loop_stderr.contains(
            "forge#topic is already running, but its coder seat is not live; message a live member:"
        ),
        "stderr={loop_stderr}"
    );
    assert_eq!(launch_events().len(), before);

    // 4. Once coder is held by a live member, `forge.coder -w topic` and `coder -w topic` keep
    //    "already running", focus the live member, dispatch prompts to coder, and refuse
    //    `--timeout`.
    append_member(
        "coder-live",
        Some("live-coder"),
        "coder",
        "zellij:terminal_5",
        true,
        LifecycleSignal::Registered,
    );
    // Keep coder mid-turn so the held-role prompt parks cleanly at the Done boundary without
    // waiting on a live provider's turn-start hook in the fake mux.
    append_member(
        "coder-live",
        Some("live-coder"),
        "coder",
        "zellij:terminal_5",
        true,
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    let before = launch_events().len();
    for (cwd, args) in [
        (
            &env.project_root,
            &["agents", "forge.coder", "-w", "topic"][..],
        ),
        (&worktree, &["agents", "coder", "-w", "topic"][..]),
    ] {
        let (out, trace) = run_zellij(cwd, "held-no-prompt.log", &[1, 3, 5], args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: stderr={stderr}");
        assert!(
            stderr.contains("forge#topic is already running; focused it")
                && !stderr.contains("starting a fresh one"),
            "{args:?}: stderr={stderr}"
        );
        assert!(
            trace.contains("focus-pane-id\tterminal_5"),
            "{args:?}: expected focus on live coder pane, trace={trace}"
        );
    }
    assert_eq!(launch_events().len(), before);

    let (refused_timeout, _trace) = run_zellij(
        &env.project_root,
        "held-timeout.log",
        &[1, 3, 5],
        &["agents", "forge.coder", "-w", "topic", "--timeout", "1h"],
    );
    assert_eq!(refused_timeout.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused_timeout.stderr);
    assert!(
        stderr.contains(
            "forge#topic is already running; a launch that opens no fresh seat cannot carry a \
             stay, schema, or timeout"
        ),
        "stderr={stderr}"
    );
    assert_eq!(launch_events().len(), before);

    let (dispatched, _trace) = run_zellij(
        &env.project_root,
        "held-prompt.log",
        &[1, 3, 5],
        &["agents", "forge.coder", "-w", "topic", "hello coder"],
    );
    let stderr = String::from_utf8_lossy(&dispatched.stderr);
    assert!(dispatched.status.success(), "stderr={stderr}");
    assert!(
        stderr.contains("forge#topic is already running; prompt sent to its coder seat"),
        "stderr={stderr}"
    );
    assert_eq!(launch_events().len(), before);
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1, "messages={messages:?}");
    assert_eq!(messages[0].agent_id.as_str(), "coder-live");

    append_member(
        "lead-sess",
        Some("lead-pet"),
        "lead",
        "zellij:terminal_3",
        false,
        LifecycleSignal::Ended,
    );
    let before = launch_events().len();
    let (whole_fill, _trace) = run_zellij(
        &env.project_root,
        "whole-fill-prompt.log",
        &[1, 5],
        &["agents", "forge", "-w", "topic", "kick off"],
    );
    let stderr = String::from_utf8_lossy(&whole_fill.stderr);
    let stdout = String::from_utf8_lossy(&whole_fill.stdout);
    assert!(
        whole_fill.status.success(),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stderr
            .contains("forge#topic is already running without its lead seat; starting a fresh one"),
        "stderr={stderr}"
    );
    assert!(
        stdout.contains("launched 1 of 2 forge seats in worktree #topic"),
        "stdout={stdout}"
    );
    let launches = launch_events();
    assert_eq!(launches.len(), before + 1, "launches={launches:?}");
    let fresh_lead = launches.last().unwrap();
    assert_eq!(fresh_lead.launch.role.as_deref(), Some("lead"));
    assert_eq!(fresh_lead.launch.launch_ordinal, Some(0));
    assert_eq!(fresh_lead.prompt.as_deref(), Some("kick off"));
    assert_eq!(
        env.store().list_messages().unwrap().len(),
        1,
        "fresh leader takes the prompt directly instead of messaging live coder"
    );
    assert_eq!(
        std::fs::read_to_string(notes_dir.join("blackboard.md")).unwrap(),
        "Stage: Done\n",
        "whole-team fill keeps the existing board intact"
    );

    end_last_starting_launch();
    let before = launch_events().len();
    let (readd_lead, _trace) = run_zellij(
        &env.project_root,
        "readd-lead.log",
        &[1, 5],
        &["agents", "forge.lead", "-w", "topic"],
    );
    let stderr = String::from_utf8_lossy(&readd_lead.stderr);
    assert!(readd_lead.status.success(), "stderr={stderr}");
    assert!(
        stderr
            .contains("forge#topic is already running without its lead seat; starting a fresh one"),
        "stderr={stderr}"
    );
    let launches = launch_events();
    assert_eq!(launches.len(), before + 1, "launches={launches:?}");
    assert_eq!(
        launches.last().unwrap().launch.role.as_deref(),
        Some("lead")
    );
}

#[cfg(unix)]
#[test]
fn partly_live_team_fill_matrix_and_guardrails() {
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope, EventKind};
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};

    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[commands]\nterm = 'sh'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\nmodel: claude-opus-4-6\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: coder/scout,reviewer\nleader: coder\nstages: [Build, Review]\nroles:\n  \
         - {role: coder, profile: worker, owns: [Build]}\n  \
         - {role: scout, profile: worker}\n  \
         - {role: reviewer, profile: worker, owns: [Review]}",
        "Complete the work.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "peer",
        "layout: coder/worker,worker\nleader: coder\nstages: [Build]\nroles:\n  \
         - {role: coder, profile: worker, owns: [Build]}",
        "Work together.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "withcmd",
        "layout: coder/scout,term\nleader: coder\nstages: [Build]\nroles:\n  \
         - {role: coder, profile: worker, owns: [Build]}\n  \
         - {role: scout, profile: worker}",
        "Work together.",
    );

    let fake_tmux_dir = env.home_root.join("fake-tmux");
    std::fs::create_dir_all(&fake_tmux_dir).unwrap();
    let fake_tmux = fake_tmux_dir.join("tmux");
    std::fs::write(
        &fake_tmux,
        r##"#!/bin/sh
while [ "$1" = -S ] || [ "$1" = -L ] || [ "$1" = -u ]; do
  if [ "$1" = -u ]; then shift; else shift 2; fi
done
printf '%s\n' "$*" >> "$RIMZ_TEST_TMUX_LOG"
target=
prev=
for arg; do
  if [ "$prev" = "-t" ]; then target=$arg; fi
  prev=$arg
done
case "$1" in
  -V) printf 'tmux 3.5\n'; exit 0 ;;
  has-session) exit 0 ;;
  list-sessions) printf '%s\n' "$RIMZ_TEST_TMUX_SESSION"; exit 0 ;;
  list-panes)
    case "$*" in
      *"#{s/,/_/g:session_name}"*)
        printf '%s\n' "$RIMZ_TEST_TMUX_PANES"
        ;;
      *"#{pane_id}"*)
        printf '%s\n' "$RIMZ_TEST_TMUX_PANES" | awk -F, 'NF>=3 {print $3}'
        ;;
      *)
        printf '%s\n' "$RIMZ_TEST_TMUX_PANES"
        ;;
    esac
    exit 0
    ;;
  display-message)
    win=$(printf '%s\n' "$RIMZ_TEST_TMUX_PANES" | awk -F, -v p="$target" '$3 == p {print $2; exit}')
    [ -z "$win" ] && win="@1"
    case "$*" in
      *"#{session_name} #{window_id}"*) printf '%s %s\n' "$RIMZ_TEST_TMUX_SESSION" "$win" ;;
      *"#{pane_height} #{pane_width}"*) printf '40 160\n' ;;
      *"#{window_width}|#{status}"*) printf '160|on\n' ;;
      *"#{pane_id}|"*) printf '%s|\n' "$target" ;;
      *"#{window_id}"*) printf '%s\n' "$win" ;;
      *) printf '160\n' ;;
    esac
    exit 0
    ;;
  new-window)
    if [ -n "$RIMZ_TEST_TMUX_FAIL_NEW_WINDOW" ]; then
      echo "fake tmux new-window failure" >&2
      exit 1
    fi
    printf '@20 %%20\n'
    exit 0
    ;;
  split-window) printf '%%21\n'; exit 0 ;;
  *) exit 0 ;;
esac
"##,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let claude_shim = crate::common::write_env_dump_shim(&env, "claude");
    let tmux_path = format!(
        "{}:{}:{}",
        fake_tmux_dir.display(),
        claude_shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let make_wt = |name: &str| {
        env.rimz()
            .args(["worktree", "new", name])
            .assert()
            .success();
        let wt =
            rimz::worktree::worktree_path(&env.project_root, &Default::default(), name).unwrap();
        let wt = canonical(&wt);
        crate::common::trust_claude_project(&env, &wt);
        wt
    };

    let seed_live = |wt: &std::path::Path,
                     team: &str,
                     id: &str,
                     name: &str,
                     role: Option<&str>,
                     ordinal: u32,
                     pane: &str| {
        let lane = rimz::worktree::own_lane(&env.project_root, wt);
        let obs = AgentLifecycleObservation {
            agent_name: Some(name.to_owned()),
            pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                id,
                env.agent_owner_pid(),
                None,
            )),
            worktree_path: Some(wt.display().to_string()),
            launch: LaunchParams {
                lane: Some(lane),
                team: Some(team.to_owned()),
                role: role.map(str::to_owned),
                profile: Some("worker".to_owned()),
                model: Some("claude-opus-4-6".to_owned()),
                launch_ordinal: Some(ordinal),
                ..Default::default()
            },
            ..AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &obs,
            ))
            .unwrap();
    };

    let launch_events = || -> Vec<AgentLaunchPayload> {
        env.store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.kind() {
                EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting => {
                    Some(payload.clone())
                }
                _ => None,
            })
            .collect()
    };

    let run_tmux = |log_name: &str,
                    panes_lines: &str,
                    fail_new_window: bool,
                    extra_env: &[(&str, &str)],
                    args: &[&str]| {
        let log = env.home_root.join(log_name);
        let _ = std::fs::remove_file(&log);
        let mut cmd = env.rimz();
        cmd.current_dir(&env.project_root)
            .args(["--mux", "tmux"])
            .args(args)
            .env("PATH", &tmux_path)
            .env("TMUX", "/tmp/fake-tmux,1,0")
            .env("TMUX_PANE", "%1")
            .env("RIMZ_TEST_TMUX_LOG", &log)
            .env("RIMZ_TEST_TMUX_SESSION", &workspace.session_name)
            .env("RIMZ_TEST_TMUX_PANES", panes_lines);
        if fail_new_window {
            cmd.env("RIMZ_TEST_TMUX_FAIL_NEW_WINDOW", "1");
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let out = cmd.bounded_output().unwrap();
        let trace = std::fs::read_to_string(&log).unwrap_or_default();
        (out, trace)
    };

    let wt_one = make_wt("one-miss");
    let forge_team: rimz::config::Team = toml::from_str(concat!(
        "stages = ['Build', 'Review']\nleader = 'coder'\n",
        "[[roles]]\nrole = 'coder'\nprofile = 'worker'\nowns = ['Build']\n",
        "[[roles]]\nrole = 'scout'\nprofile = 'worker'\n",
        "[[roles]]\nrole = 'reviewer'\nprofile = 'worker'\nowns = ['Review']",
    ))
    .unwrap();
    let notes_one = rimz::harness::team_notes::register(
        &env.store(),
        &wt_one,
        "forge",
        &forge_team,
        rimz::harness::team_notes::Launch::Fresh,
    )
    .unwrap()
    .unwrap();
    std::fs::write(notes_one.join("blackboard.md"), "Stage: Done\n").unwrap();
    seed_live(
        &wt_one,
        "forge",
        "coder-1",
        "otter",
        Some("coder"),
        0,
        "tmux:%3",
    );
    seed_live(
        &wt_one,
        "forge",
        "scout-1",
        "lynx",
        Some("scout"),
        1,
        "tmux:%4",
    );

    let pane_line = |window: &str, pane: &str, cmd: &str, cwd: &std::path::Path| {
        format!(
            "{},{window},{pane},{cmd},{},,main,{cmd},0,,1,,,0",
            workspace.session_name,
            cwd.display()
        )
    };
    let panes_one = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@1", "%3", "claude", &wt_one),
        pane_line("@1", "%4", "claude", &wt_one),
    ]
    .join("\n");

    let (refused_new_pane, _) = run_tmux(
        "refuse-new-pane.log",
        &panes_one,
        false,
        &[],
        &["agents", "forge", "-w", "one-miss", "--new-pane"],
    );
    assert_eq!(refused_new_pane.status.code(), Some(1));

    let (refused_timeout, _) = run_tmux(
        "refuse-timeout.log",
        &panes_one,
        false,
        &[],
        &[
            "teams",
            "launch",
            "forge",
            "-w",
            "one-miss",
            "--timeout",
            "1h",
        ],
    );
    assert_eq!(refused_timeout.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused_timeout.stderr).contains(
            "forge#one-miss is already running; a launch that joins a live team cannot carry a \
             stay, schema, or timeout"
        ),
        "stderr={}",
        String::from_utf8_lossy(&refused_timeout.stderr)
    );

    let (resume_err, _) = run_tmux(
        "resume-hint.log",
        &panes_one,
        false,
        &[],
        &["teams", "resume", "forge#one-miss"],
    );
    assert_eq!(resume_err.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&resume_err.stderr).contains(
            "or start the missing seats fresh with `rimz teams launch forge -w one-miss`"
        ),
        "stderr={}",
        String::from_utf8_lossy(&resume_err.stderr)
    );

    let (fail_tab, _) = run_tmux(
        "fail-tab.log",
        &panes_one,
        true,
        &[],
        &["teams", "launch", "forge", "-w", "one-miss", "ship it"],
    );
    assert_eq!(fail_tab.status.code(), Some(1));
    let fail_stderr = String::from_utf8_lossy(&fail_tab.stderr);
    assert!(
        fail_stderr.contains("forge#one-miss keeps its live seats; no prompt was sent"),
        "stderr={fail_stderr}"
    );
    assert!(env.store().list_messages().unwrap().is_empty());

    let (fill_one, trace_one) = run_tmux(
        "fill-one.log",
        &panes_one,
        false,
        &[],
        &["teams", "launch", "forge", "-w", "one-miss"],
    );
    let stdout_one = String::from_utf8_lossy(&fill_one.stdout);
    let stderr_one = String::from_utf8_lossy(&fill_one.stderr);
    assert!(
        fill_one.status.success(),
        "stdout={stdout_one}\nstderr={stderr_one}"
    );
    assert!(
        stderr_one.contains(
            "forge#one-miss is already running without its reviewer seat; starting a fresh one"
        ),
        "stderr={stderr_one}"
    );
    assert!(
        stdout_one.contains("launched 1 of 3 forge seats in worktree #one-miss"),
        "stdout={stdout_one}"
    );
    assert!(
        stdout_one.contains("<- leader, already live"),
        "stdout={stdout_one}"
    );
    assert!(stdout_one.contains("already live"), "stdout={stdout_one}");
    assert!(
        trace_one.contains("new-window") && trace_one.contains("-a") && trace_one.contains("-t @1"),
        "expected new tab anchored after live leader window @1, trace:\n{trace_one}"
    );
    assert!(
        trace_one.contains("select-window -t @20") || trace_one.contains("select-pane -t %20"),
        "no-prompt live-leader fill should focus the new tab:\n{trace_one}"
    );
    assert_eq!(
        std::fs::read_to_string(notes_one.join("blackboard.md")).unwrap(),
        "Stage: Done\n"
    );
    let history_json = std::fs::read_to_string(rimz::disk::paths::team_launch_history_path_under(
        &env.rimz_home(),
    ))
    .unwrap_or_default();
    assert!(
        history_json.contains("\"forge\""),
        "fill must record launch history: {history_json}"
    );

    let wt_two = make_wt("two-miss");
    seed_live(
        &wt_two,
        "forge",
        "coder-2",
        "otter-two",
        Some("coder"),
        0,
        "tmux:%6",
    );
    let turn_obs = AgentLifecycleObservation {
        pane_id: Some(rimz::ids::PaneId::parse("tmux:%6").unwrap()),
        worktree_path: Some(wt_two.display().to_string()),
        ..AgentLifecycleObservation::new(
            Some("coder-2".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        )
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &turn_obs,
        ))
        .unwrap();
    let panes_two = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@2", "%6", "claude", &wt_two),
    ]
    .join("\n");
    let before_two = launch_events().len();
    let (fill_two, trace_two) = run_tmux(
        "fill-two.log",
        &panes_two,
        false,
        &[],
        &["teams", "forge#two-miss", "Fix the footer"],
    );
    let stdout_two = String::from_utf8_lossy(&fill_two.stdout);
    let stderr_two = String::from_utf8_lossy(&fill_two.stderr);
    assert!(
        fill_two.status.success(),
        "stdout={stdout_two}\nstderr={stderr_two}"
    );
    assert!(
        stderr_two.contains("forge#two-miss is already running without its scout and reviewer seats; starting fresh ones"),
        "stderr={stderr_two}"
    );
    assert!(
        stdout_two.contains("launched 2 of 3 forge seats in worktree #two-miss"),
        "stdout={stdout_two}"
    );
    assert!(
        stdout_two.contains("prompt    → @coder") && stdout_two.contains("\"Fix the footer\""),
        "stdout={stdout_two}"
    );
    assert!(
        stdout_two.contains("<- leader, already live"),
        "stdout={stdout_two}"
    );
    let roster_pos = stdout_two.find("@reviewer").expect("reviewer in roster");
    let dispatch_pos = stdout_two
        .find("for @coder#two-miss")
        .or_else(|| stdout_two.find("to @coder#two-miss"))
        .expect("dispatch line after roster");
    assert!(
        dispatch_pos > roster_pos,
        "dispatch must follow roster:\n{stdout_two}"
    );
    let added_two = &launch_events()[before_two..];
    assert_eq!(added_two.len(), 2);
    assert!(added_two.iter().all(|p| p.prompt.is_none()));
    assert_eq!(
        added_two
            .iter()
            .map(|p| (p.launch.role.as_deref(), p.launch.launch_ordinal))
            .collect::<Vec<_>>(),
        vec![(Some("scout"), Some(1)), (Some("reviewer"), Some(2))]
    );
    assert!(
        trace_two.contains("new-window -d")
            && !trace_two.contains("select-pane -t %20")
            && trace_two.contains("select-pane -t %6"),
        "live leader + prompt must open tab unfocused then focus live leader:\n{trace_two}"
    );

    let wt_bg = make_wt("bg-fill");
    seed_live(
        &wt_bg,
        "forge",
        "coder-bg",
        "otter-bg",
        Some("coder"),
        0,
        "tmux:%7",
    );
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &AgentLifecycleObservation {
                pane_id: Some(rimz::ids::PaneId::parse("tmux:%7").unwrap()),
                worktree_path: Some(wt_bg.display().to_string()),
                ..AgentLifecycleObservation::new(
                    Some("coder-bg".into()),
                    LifecycleSignal::TurnStarted { turn_id: None },
                )
            },
        ))
        .unwrap();
    let panes_bg = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@3", "%7", "claude", &wt_bg),
    ]
    .join("\n");
    let (fill_bg, trace_bg) = run_tmux(
        "fill-bg.log",
        &panes_bg,
        false,
        &[],
        &[
            "teams",
            "launch",
            "forge",
            "-w",
            "bg-fill",
            "--bg",
            "bg prompt",
        ],
    );
    assert!(
        fill_bg.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&fill_bg.stderr)
    );
    assert!(
        trace_bg.contains("new-window -d")
            && !trace_bg.contains("select-pane -t %7")
            && !trace_bg.contains("select-pane -t %20"),
        "--bg must never move focus:\n{trace_bg}"
    );

    let wt_fire = make_wt("fire-lane");
    seed_live(
        &wt_fire,
        "forge",
        "coder-fire",
        "otter-fire",
        Some("coder"),
        0,
        "tmux:%8",
    );
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &AgentLifecycleObservation {
                pane_id: Some(rimz::ids::PaneId::parse("tmux:%8").unwrap()),
                worktree_path: Some(wt_fire.display().to_string()),
                ..AgentLifecycleObservation::new(
                    Some("coder-fire".into()),
                    LifecycleSignal::TurnStarted { turn_id: None },
                )
            },
        ))
        .unwrap();
    let panes_fire = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@4", "%8", "claude", &wt_fire),
    ]
    .join("\n");
    let before_fire = launch_events().len();
    let fire_id = rimz::ids::FireId::new(&rimz::ids::TaskId::new()).to_string();
    let (fire_out, _) = run_tmux(
        "fire-fill.log",
        &panes_fire,
        false,
        &[("RIMZ_LOOP_TASK", "nightly"), ("RIMZ_LOOP_FIRE", &fire_id)],
        &[
            "teams",
            "launch",
            "forge",
            "-w",
            "fire-lane",
            "nightly check",
        ],
    );
    assert!(
        fire_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&fire_out.stderr)
    );
    assert_eq!(
        launch_events().len(),
        before_fire,
        "loop fire on partly live lane must open no seats"
    );

    let wt_start = make_wt("starting-lane");
    let start_lane = rimz::worktree::own_lane(&env.project_root, &wt_start);
    let mut start_req = AgentLaunchRequest {
        login: LaunchLogin::RoomDefault,
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        agent_id: rimz::ids::AgentSessionId::from("launch_starting_coder"),
        name: AgentLaunchName::Explicit("starting-otter".into()),
        launch: LaunchParams {
            lane: Some(start_lane),
            team: Some("forge".into()),
            role: Some("coder".into()),
            launch_ordinal: Some(0),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    start_req.launch.checkout = Some(wt_start.display().to_string());
    let _ = env
        .store()
        .begin_agent_launch_batch(
            &[start_req],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: wt_start.clone(),
                branch: Some("starting-lane".into()),
                description: None,
            },
        )
        .unwrap();
    let before_start = launch_events().len();
    let (start_whole, _) = run_tmux(
        "starting-whole.log",
        &panes_one,
        false,
        &[],
        &["teams", "launch", "forge", "-w", "starting-lane", "hi"],
    );
    assert_eq!(start_whole.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&start_whole.stderr).contains(
            "forge#starting-lane is still starting its coder seat; run the launch again in a moment"
        ),
        "stderr={}",
        String::from_utf8_lossy(&start_whole.stderr)
    );
    let (start_one_role, _) = run_tmux(
        "starting-role.log",
        &panes_one,
        false,
        &[],
        &["agents", "forge.coder", "-w", "starting-lane", "hi"],
    );
    assert_eq!(start_one_role.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&start_one_role.stderr).contains(
            "forge#starting-lane is still starting its coder seat; run the launch again in a moment"
        ),
        "stderr={}",
        String::from_utf8_lossy(&start_one_role.stderr)
    );
    assert_eq!(launch_events().len(), before_start);

    let wt_roleless = make_wt("roleless-lane");
    seed_live(
        &wt_roleless,
        "peer",
        "peer-0",
        "p0",
        Some("coder"),
        0,
        "tmux:%9",
    );
    let panes_rl = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@5", "%9", "claude", &wt_roleless),
    ]
    .join("\n");
    let before_rl = launch_events().len();
    let (rl_one, _) = run_tmux(
        "roleless-1.log",
        &panes_rl,
        false,
        &[],
        &["teams", "launch", "peer", "-w", "roleless-lane"],
    );
    let rl_stderr = String::from_utf8_lossy(&rl_one.stderr);
    assert!(rl_one.status.success(), "stderr={rl_stderr}");
    assert!(
        rl_stderr.contains(
            "peer#roleless-lane is already running without 2 of its 3 seats; starting fresh ones"
        ),
        "stderr={rl_stderr}"
    );
    let added_rl = &launch_events()[before_rl..];
    assert_eq!(
        added_rl
            .iter()
            .map(|p| p.launch.launch_ordinal)
            .collect::<Vec<_>>(),
        vec![Some(1), Some(2)]
    );
    seed_live(&wt_roleless, "peer", "peer-2", "p2", None, 2, "tmux:%10");
    let end_ord1 = AgentLifecycleObservation {
        launch_id: Some(added_rl[0].agent_id.clone()),
        worktree_path: Some(wt_roleless.display().to_string()),
        ..AgentLifecycleObservation::new(Some(added_rl[0].agent_id.clone()), LifecycleSignal::Ended)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &end_ord1,
        ))
        .unwrap();
    let panes_rl2 = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@5", "%9", "claude", &wt_roleless),
        pane_line("@5", "%10", "claude", &wt_roleless),
    ]
    .join("\n");
    let before_rl2 = launch_events().len();
    let (rl_two, _) = run_tmux(
        "roleless-2.log",
        &panes_rl2,
        false,
        &[],
        &["teams", "launch", "peer", "-w", "roleless-lane"],
    );
    assert!(
        rl_two.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rl_two.stderr)
    );
    let added_rl2 = &launch_events()[before_rl2..];
    assert_eq!(added_rl2.len(), 1);
    assert_eq!(
        added_rl2[0].launch.launch_ordinal,
        Some(1),
        "second fill on roleless team must recover missing ordinal 1"
    );

    let wt_cmd = make_wt("cmd-lane");
    seed_live(
        &wt_cmd,
        "withcmd",
        "wc-coder",
        "wc0",
        Some("coder"),
        0,
        "tmux:%11",
    );
    let panes_cmd = [
        pane_line("@0", "%1", "sh", &env.project_root),
        pane_line("@6", "%11", "claude", &wt_cmd),
    ]
    .join("\n");
    let (cmd_fill, trace_cmd) = run_tmux(
        "cmd-fill.log",
        &panes_cmd,
        false,
        &[],
        &["teams", "launch", "withcmd", "-w", "cmd-lane"],
    );
    assert!(
        cmd_fill.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&cmd_fill.stderr)
    );
    assert!(
        !trace_cmd.contains("split-window"),
        "command cell must not be opened on fill (only 1 missing agent cell -> no split):\n{trace_cmd}"
    );
}

#[cfg(unix)]
#[test]
fn team_seat_exit_hint_prints_resume_and_fresh_commands_with_worktree_when_managed() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    write_startup_relaunch_config(&env, "isolation = 'host'\nstartup-relaunch-wait = \"0s\"");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: codex\ncapabilities: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: lead,coder\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: coder, profile: worker}",
        "Complete the work.",
    );
    env.rimz()
        .args(["worktree", "new", "feat-a"])
        .assert()
        .success();
    let worktree =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "feat-a").unwrap();
    let worktree = canonical(&worktree);
    crate::common::trust_codex_project(&env, &worktree);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let idle_shell_marker = env.home_root.join("idle-shell.marker");
    let shim_dir = env.home_root.join("agent-bin");
    crate::common::write_path_shim(
        &shim_dir,
        "codex",
        r#"if [ "${1:-}" = --version ]; then echo 0.163.0; exit 0; fi
exit 0"#,
    );

    let seed_registered = |launch_id: &str,
                           session_id: &str,
                           name: &str,
                           pane: &str,
                           checkout: &std::path::Path,
                           params: LaunchParams| {
        seed_launch(&env, launch_id, name, params.clone());
        let observation = AgentLifecycleObservation {
            pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
            launch_id: Some(launch_id.into()),
            agent_name: Some(name.to_owned()),
            worktree_path: Some(checkout.display().to_string()),
            launch: params,
            ..AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Registered)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "codex",
                "SessionStart",
                &observation,
            ))
            .unwrap();
    };

    // 1. Managed worktree seat prints both commands with `-w feat-a`, and the printed fresh command
    //    re-adds the seat from the project root while lead is live.
    let wt_lane = rimz::worktree::own_lane(&env.project_root, &worktree);
    let wt_params = LaunchParams {
        team: Some("forge".to_owned()),
        role: Some("coder".to_owned()),
        lane: Some(wt_lane.clone()),
        ..LaunchParams::default()
    };
    seed_registered(
        "launch_wt_coder",
        "sess-wt-coder",
        "wt-coder",
        "tmux:%1",
        &worktree,
        wt_params.clone(),
    );
    let mut wt_req = fresh_exec("codex", None);
    wt_req.worktree_path = Some(worktree.clone());
    wt_req.identity = ExecIdentity {
        name: Some("wt-coder".to_owned()),
        launch_id: Some("launch_wt_coder".to_owned()),
        params: wt_params,
        ..ExecIdentity::default()
    };
    let wt_out = env
        .rimz()
        .current_dir(&worktree)
        .args(exec_args(&env, &wt_req))
        .env("SHELL", &shell)
        .env("RIMZ_TEST_IDLE_SHELL_MARKER", &idle_shell_marker)
        .env("PATH", path_with_front(&shim_dir))
        .env("TMUX_PANE", "%1")
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env("RIMZ_WORKSPACE_ID", workspace.workspace_id.as_str())
        .bounded_output()
        .expect("worktree team seat exec settles");
    let wt_stderr = String::from_utf8_lossy(&wt_out.stderr);
    assert_eq!(wt_out.status.code(), Some(0), "stderr={wt_stderr}");
    let wt_hints: Vec<_> = wt_stderr
        .lines()
        .filter(|line| line.starts_with("rimz: agent `codex` exited"))
        .collect();
    assert_eq!(wt_hints.len(), 1, "stderr={wt_stderr}");
    assert!(
        wt_hints[0].contains(
            "resume with `rimz agents forge.coder --continue -w feat-a`, or start fresh with \
             `rimz agents forge.coder -w feat-a --existing`"
        ),
        "hint={:?}",
        wt_hints[0]
    );

    // Feed the printed fresh command back from the project root while lead is live in feat-a.
    let lead_obs = AgentLifecycleObservation {
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        runtime_owner: Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "lead-wt",
            env.agent_owner_pid(),
            None,
        )),
        worktree_path: Some(worktree.display().to_string()),
        launch: LaunchParams {
            lane: Some(wt_lane.clone()),
            team: Some("forge".to_owned()),
            role: Some("lead".to_owned()),
            ..Default::default()
        },
        ..AgentLifecycleObservation::new(Some("lead-wt".into()), LifecycleSignal::Registered)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionStart",
            &lead_obs,
        ))
        .unwrap();
    let printed_fresh = wt_hints[0]
        .split("or start fresh with `")
        .nth(1)
        .and_then(|tail| tail.strip_suffix('`'))
        .expect("printed fresh command");
    let printed_argv = shlex::split(printed_fresh).expect("valid shell argv");
    assert_eq!(printed_argv[0], "rimz");
    let readd = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["--mux", "zellij"])
        .args(&printed_argv[1..])
        .env("PATH", path_with_front(&shim_dir))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.home_root.join("readd-printed.log"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .expect("printed fresh command runs");
    assert!(
        readd.status.success(),
        "printed command failed: stdout={} stderr={}",
        String::from_utf8_lossy(&readd.stdout),
        String::from_utf8_lossy(&readd.stderr)
    );
    assert!(
        String::from_utf8_lossy(&readd.stderr).contains(
            "forge#feat-a is already running without its coder seat; starting a fresh one"
        ),
        "stderr={}",
        String::from_utf8_lossy(&readd.stderr)
    );

    // Feed the exact same printed fresh command back after lead has ended and the worktree holds
    // uncommitted work: `--existing` admits the closed dirty cohort without refusing.
    let lead_ended = AgentLifecycleObservation {
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        worktree_path: Some(worktree.display().to_string()),
        launch: LaunchParams {
            lane: Some(wt_lane.clone()),
            team: Some("forge".to_owned()),
            role: Some("lead".to_owned()),
            ..Default::default()
        },
        ..AgentLifecycleObservation::new(Some("lead-wt".into()), LifecycleSignal::Ended)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionEnd",
            &lead_ended,
        ))
        .unwrap();
    crate::common::fail_starting_launches(&env.store());
    std::fs::write(worktree.join("wip.txt"), "dirty work in closed tree\n").unwrap();
    let closed_relaunch = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["--mux", "zellij"])
        .args(&printed_argv[1..])
        .env("PATH", path_with_front(&shim_dir))
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.home_root.join("relaunch-closed-dirty.log"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .expect("printed fresh command runs against closed dirty cohort");
    assert!(
        closed_relaunch.status.success(),
        "printed fresh command must pass its own gate on a closed dirty worktree: stdout={} stderr={}",
        String::from_utf8_lossy(&closed_relaunch.stdout),
        String::from_utf8_lossy(&closed_relaunch.stderr)
    );
    assert!(
        String::from_utf8_lossy(&closed_relaunch.stdout)
            .contains("launched forge in worktree #feat-a"),
        "stdout={}",
        String::from_utf8_lossy(&closed_relaunch.stdout)
    );

    // 2. Root-lane seat prints both commands without `-w`.
    let root_lane = crate::common::wait::stamped_lane(&env, &env.project_root, "forge");
    let root_params = LaunchParams {
        team: Some("forge".to_owned()),
        role: Some("coder".to_owned()),
        lane: Some(root_lane),
        ..LaunchParams::default()
    };
    seed_registered(
        "launch_root_coder",
        "sess-root-coder",
        "root-coder",
        "tmux:%2",
        &env.project_root,
        root_params.clone(),
    );
    let mut root_req = fresh_exec("codex", None);
    root_req.identity = ExecIdentity {
        name: Some("root-coder".to_owned()),
        launch_id: Some("launch_root_coder".to_owned()),
        params: root_params,
        ..ExecIdentity::default()
    };
    let root_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(exec_args(&env, &root_req))
        .env("SHELL", &shell)
        .env("RIMZ_TEST_IDLE_SHELL_MARKER", &idle_shell_marker)
        .env("PATH", path_with_front(&shim_dir))
        .env("TMUX_PANE", "%2")
        .bounded_output()
        .expect("root team seat exec settles");
    let root_stderr = String::from_utf8_lossy(&root_out.stderr);
    assert_eq!(root_out.status.code(), Some(0), "stderr={root_stderr}");
    let root_hints: Vec<_> = root_stderr
        .lines()
        .filter(|line| line.starts_with("rimz: agent `codex` exited"))
        .collect();
    assert_eq!(root_hints.len(), 1, "stderr={root_stderr}");
    assert!(
        root_hints[0].contains(
            "resume with `rimz agents resume @root-coder`, or start fresh with `rimz agents \
             forge.coder`"
        ),
        "hint={:?}",
        root_hints[0]
    );
    assert!(!root_hints[0].contains("-w"), "hint={:?}", root_hints[0]);
}

#[cfg(unix)]
#[test]
fn live_team_readd_joins_present_members_lane_over_caller_lane() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "layout: lead,coder\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: \
         worker, owns: [Build]}\n  - {role: coder, profile: worker}",
        "Complete the work.",
    );
    env.rimz()
        .args(["worktree", "new", "topic"])
        .assert()
        .success();
    let worktree =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
    let worktree = canonical(&worktree);
    crate::common::trust_claude_project(&env, &worktree);

    let named_lane: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
        "home": "worktree",
        "path": worktree.display().to_string(),
        "name": "review",
    }))
    .unwrap();
    let lead_obs = AgentLifecycleObservation {
        agent_name: Some("lead-review".to_owned()),
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        runtime_owner: Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "lead-review-sess",
            env.agent_owner_pid(),
            None,
        )),
        worktree_path: Some(worktree.display().to_string()),
        launch: LaunchParams {
            lane: Some(named_lane.clone()),
            team: Some("forge".to_owned()),
            role: Some("lead".to_owned()),
            ..Default::default()
        },
        ..AgentLifecycleObservation::new(
            Some("lead-review-sess".into()),
            LifecycleSignal::Registered,
        )
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &lead_obs,
        ))
        .unwrap();

    let log = env.home_root.join("readd-named-lane.log");
    let out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["--mux", "zellij", "agents", "forge.coder", "-w", "topic"])
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    let launches: Vec<AgentLaunchPayload> = env
        .store()
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting => {
                Some(payload.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(launches.len(), 1, "launches={launches:?}");
    assert_eq!(
        launches[0].launch.lane.as_ref(),
        Some(&named_lane),
        "re-added seat must join the live lead's named lane `#review`, not the worktree's own lane"
    );

    // Mirror case: live lead is in a second worktree's own lane (`#topic-own`), and an agent
    // caller sitting at that checkout in a different named lane (`#other`) runs `forge.coder -w
    // topic-own`. The re-added coder must join `#topic-own`, not `#other`.
    env.rimz()
        .args(["worktree", "new", "topic-own"])
        .assert()
        .success();
    let wt_own =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic-own").unwrap();
    let wt_own = canonical(&wt_own);
    crate::common::trust_claude_project(&env, &wt_own);
    let own_lane = rimz::worktree::own_lane(&env.project_root, &wt_own);
    let other_lane: rimz::ids::Lane = serde_json::from_value(serde_json::json!({
        "home": "worktree",
        "path": wt_own.display().to_string(),
        "name": "other",
    }))
    .unwrap();
    for (session_id, name, pane, lane, team, role) in [
        (
            "lead-own-sess",
            "lead-own",
            "zellij:terminal_7",
            own_lane.clone(),
            Some("forge".to_owned()),
            Some("lead".to_owned()),
        ),
        (
            "caller-other-sess",
            "caller-other",
            "zellij:terminal_8",
            other_lane,
            None,
            None,
        ),
    ] {
        let obs = AgentLifecycleObservation {
            agent_name: Some(name.to_owned()),
            pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                session_id,
                env.agent_owner_pid(),
                None,
            )),
            worktree_path: Some(wt_own.display().to_string()),
            launch: LaunchParams {
                lane: Some(lane),
                team,
                role,
                ..Default::default()
            },
            ..AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Registered)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &obs,
            ))
            .unwrap();
    }
    let out = env
        .rimz()
        .current_dir(&wt_own)
        .args([
            "--mux",
            "zellij",
            "agents",
            "forge.coder",
            "-w",
            "topic-own",
        ])
        .env("RIMZ_AGENT_ID", "caller-other-sess")
        .env("RIMZ_AGENT_KIND", "claude")
        .env("ZELLIJ_PANE_ID", "8")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.home_root.join("readd-own-over-caller.log"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    let launches: Vec<AgentLaunchPayload> = env
        .store()
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting => {
                Some(payload.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(launches.len(), 2, "launches={launches:?}");
    assert_eq!(
        launches[1].launch.lane.as_ref(),
        Some(&own_lane),
        "re-added seat must join the live lead's worktree lane `#topic-own`, not the agent \
         caller's `#other` lane"
    );
}

#[cfg(unix)]
#[test]
fn agents_launch_records_shell_and_palette_history_and_skips_agent_callers() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    let bin = env.home_root.join("fake-claude-bin");
    crate::common::write_path_shim(&bin, "claude", "exit 0");

    // Seed a live agent caller in the room for the agent-caller exclusion check.
    let caller_obs = AgentLifecycleObservation {
        agent_name: Some("caller".to_owned()),
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        runtime_owner: Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "caller-sess",
            env.agent_owner_pid(),
            None,
        )),
        worktree_path: Some(env.project_root.display().to_string()),
        ..AgentLifecycleObservation::new(Some("caller-sess".into()), LifecycleSignal::Registered)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &caller_obs,
        ))
        .unwrap();

    let history_path = rimz::disk::paths::launch_history_path_under(&env.rimz_home());
    assert!(!history_path.exists());

    let run_launch = |extra_env: &[(&str, &str)], log_name: &str| {
        let mut command = env.rimz();
        command
            .current_dir(&env.project_root)
            .args(["--mux", "zellij", "agents", "worker"])
            .env("PATH", path_with_front(&bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join(log_name))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            );
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let out = command.bounded_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{log_name}: launch failed\nstdout={stdout}\nstderr={stderr}"
        );
    };
    let starting_launches = || {
        env.store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting
                )
            })
            .count()
    };
    let read_history = || -> serde_json::Value {
        let raw = std::fs::read_to_string(&history_path).unwrap_or_else(|err| {
            panic!("reading {}: {err}", history_path.display());
        });
        serde_json::from_str(&raw).unwrap_or_else(|err| panic!("decoding {raw}: {err}"))
    };

    // 1. Plain shell `rimz agents worker` opens and records one shell hit.
    run_launch(&[], "shell-launch.log");
    assert_eq!(starting_launches(), 1);
    let after_shell = read_history();
    assert_eq!(after_shell["version"], 1, "{after_shell}");
    assert_eq!(
        after_shell["combinations"].as_array().map(Vec::len),
        Some(1),
        "{after_shell}"
    );
    assert_eq!(
        after_shell["combinations"][0]["key"]["profile"], "worker",
        "{after_shell}"
    );
    assert_eq!(after_shell["combinations"][0]["count"], 1, "{after_shell}");
    assert_eq!(
        after_shell["combinations"][0]["by_origin"],
        serde_json::json!({ "palette": 0, "shell": 1 }),
        "{after_shell}"
    );

    // 2. Same launch with `RIMZ_PALETTE_LAUNCH=1` records a palette hit.
    run_launch(
        &[(rimz::launch_history::PALETTE_LAUNCH_ENV, "1")],
        "palette-launch.log",
    );
    assert_eq!(starting_launches(), 2);
    let after_palette = read_history();
    assert_eq!(
        after_palette["combinations"].as_array().map(Vec::len),
        Some(1),
        "{after_palette}"
    );
    assert_eq!(
        after_palette["combinations"][0]["count"], 2,
        "{after_palette}"
    );
    assert_eq!(
        after_palette["combinations"][0]["by_origin"],
        serde_json::json!({ "palette": 1, "shell": 1 }),
        "{after_palette}"
    );

    // 3. Same launch from an agent caller's environment opens cleanly and records nothing.
    run_launch(
        &[
            ("RIMZ_AGENT_ID", "caller-sess"),
            ("RIMZ_AGENT_KIND", "claude"),
        ],
        "agent-caller-launch.log",
    );
    assert_eq!(
        starting_launches(),
        3,
        "agent-caller launch must actually open"
    );
    let after_agent = read_history();
    assert_eq!(
        after_agent["combinations"][0]["count"], 2,
        "agent-caller launch must not increment count: {after_agent}"
    );
    assert_eq!(
        after_agent["combinations"][0]["by_origin"],
        serde_json::json!({ "palette": 1, "shell": 1 }),
        "agent-caller launch must not increment origin counts: {after_agent}"
    );
}

#[cfg(unix)]
#[test]
fn teams_launch_records_shell_and_palette_history_and_skips_agent_and_live_continue() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "duo",
        "layout: lead, helper\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}\n  - {role: helper, profile: worker}",
        "Work together.",
    );
    let bin = env.home_root.join("fake-claude-bin");
    crate::common::write_path_shim(&bin, "claude", "exit 0");

    let caller_obs = AgentLifecycleObservation {
        agent_name: Some("caller".to_owned()),
        pane_id: Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap()),
        runtime_owner: Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "caller-sess",
            env.agent_owner_pid(),
            None,
        )),
        worktree_path: Some(env.project_root.display().to_string()),
        ..AgentLifecycleObservation::new(Some("caller-sess".into()), LifecycleSignal::Registered)
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &caller_obs,
        ))
        .unwrap();

    let teams_history_path = rimz::disk::paths::team_launch_history_path_under(&env.rimz_home());
    let combos_history_path = rimz::disk::paths::launch_history_path_under(&env.rimz_home());
    assert!(!teams_history_path.exists());
    assert!(!combos_history_path.exists());

    let run_cmd = |args: &[&str], extra_env: &[(&str, &str)], panes: &[u64], log_name: &str| {
        let panes_json = serde_json::Value::Array(
            panes
                .iter()
                .map(|id| {
                    serde_json::json!({
                        "id": id,
                        "is_plugin": false,
                        "tab_id": 1,
                        "title": "claude",
                        "pane_command": "claude",
                    })
                })
                .collect(),
        )
        .to_string();
        let mut command = env.rimz();
        command
            .current_dir(&env.project_root)
            .args(["--mux", "zellij"])
            .args(args)
            .env("PATH", path_with_front(&bin))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join(log_name))
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes_json)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            );
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let out = command.bounded_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{log_name}: launch failed\nstdout={stdout}\nstderr={stderr}"
        );
    };
    let starting_launches = || {
        env.store()
            .read_events()
            .unwrap()
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind(),
                    EventKind::AgentLaunch(payload) if payload.state == AgentLaunchState::Starting
                )
            })
            .count()
    };
    let read_teams_history = || -> serde_json::Value {
        let raw = std::fs::read_to_string(&teams_history_path).unwrap_or_else(|err| {
            panic!("reading {}: {err}", teams_history_path.display());
        });
        serde_json::from_str(&raw).unwrap_or_else(|err| panic!("decoding {raw}: {err}"))
    };

    run_cmd(
        &["teams", "launch", "duo", "-w", "alpha"],
        &[],
        &[1],
        "shell-team.log",
    );
    assert_eq!(starting_launches(), 2);
    assert!(!combos_history_path.exists());
    let after_shell = read_teams_history();
    assert_eq!(after_shell["version"], 1, "{after_shell}");
    assert_eq!(
        after_shell["teams"].as_array().map(Vec::len),
        Some(1),
        "{after_shell}"
    );
    assert_eq!(after_shell["teams"][0]["team"], "duo", "{after_shell}");
    assert_eq!(after_shell["teams"][0]["count"], 1, "{after_shell}");
    assert_eq!(
        after_shell["teams"][0]["by_origin"],
        serde_json::json!({ "palette": 0, "shell": 1 }),
        "{after_shell}"
    );

    run_cmd(
        &["teams", "launch", "duo", "-w", "beta"],
        &[(rimz::launch_history::PALETTE_LAUNCH_ENV, "1")],
        &[1],
        "palette-team.log",
    );
    assert_eq!(starting_launches(), 4);
    let after_palette = read_teams_history();
    assert_eq!(after_palette["teams"][0]["count"], 2, "{after_palette}");
    assert_eq!(
        after_palette["teams"][0]["by_origin"],
        serde_json::json!({ "palette": 1, "shell": 1 }),
        "{after_palette}"
    );

    let alpha_worktree = canonical(
        &rimz::worktree::worktree_path(&env.project_root, &Default::default(), "alpha").unwrap(),
    );
    let alpha_lane = rimz::worktree::own_lane(&env.project_root, &alpha_worktree);
    for (session_id, role, pane) in [
        ("alpha-lead", "lead", "zellij:terminal_10"),
        ("alpha-helper", "helper", "zellij:terminal_11"),
    ] {
        let obs = AgentLifecycleObservation {
            pane_id: Some(rimz::ids::PaneId::parse(pane).unwrap()),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                session_id,
                env.agent_owner_pid(),
                None,
            )),
            worktree_path: Some(alpha_worktree.display().to_string()),
            launch: LaunchParams {
                lane: Some(alpha_lane.clone()),
                team: Some("duo".to_owned()),
                role: Some(role.to_owned()),
                ..Default::default()
            },
            ..AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Registered)
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &obs,
            ))
            .unwrap();
    }

    run_cmd(
        &["teams", "launch", "duo", "-w", "alpha"],
        &[],
        &[1, 10, 11],
        "relaunch-live-team.log",
    );
    assert_eq!(starting_launches(), 4);
    let after_live_relaunch = read_teams_history();
    assert_eq!(
        after_live_relaunch["teams"][0]["count"], 2,
        "reconciling a live cohort must not record: {after_live_relaunch}"
    );

    run_cmd(
        &["teams", "launch", "duo", "-w", "gamma"],
        &[
            ("RIMZ_AGENT_ID", "caller-sess"),
            ("RIMZ_AGENT_KIND", "claude"),
        ],
        &[1, 10, 11],
        "agent-caller-team.log",
    );
    assert_eq!(starting_launches(), 6);
    let after_agent = read_teams_history();
    assert_eq!(
        after_agent["teams"][0]["count"], 2,
        "agent-caller team launch must not record: {after_agent}"
    );
    assert_eq!(
        after_agent["teams"][0]["by_origin"],
        serde_json::json!({ "palette": 1, "shell": 1 }),
        "{after_agent}"
    );

    run_cmd(
        &["agents", "duo.lead", "-w", "delta"],
        &[],
        &[1, 10, 11],
        "single-role.log",
    );
    assert_eq!(starting_launches(), 7);
    let after_role = read_teams_history();
    assert_eq!(after_role["teams"][0]["count"], 2, "{after_role}");
    assert!(
        !combos_history_path.exists(),
        "single team role must not record in combinations.json"
    );
}

#[cfg(unix)]
#[test]
fn typed_agents_launch_runs_middleware() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Test worker\nharness: claude\ncapabilities: [read]",
        "Work the task.",
    );
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    let deny_path = mw_dir.join("deny.js");
    std::fs::write(
        &deny_path,
        "export default function (req, ctx) {\n\
         if (ctx.origin !== 'typed' || ctx.caller !== null) {\n\
           return reject('unexpected origin ' + ctx.origin);\n\
         }\n\
         return reject('blocked typed ' + req.profile, ['fix typed']);\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let session_name = workspace.session_name;
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let trace = env.home_root.join("typed-mw-mux.log");
    let events_before = env.store().read_events().unwrap().len();

    for (label, args) in [
        ("layout", &["--mux", "zellij", "agents", "worker"][..]),
        (
            "print",
            &["--mux", "zellij", "agents", "worker", "-p", "hi"][..],
        ),
    ] {
        let out = env
            .rimz()
            .args(args)
            .env("SHELL", &shell)
            .env("ZELLIJ_PANE_ID", "2")
            .env("ZELLIJ_SESSION_NAME", &session_name)
            .env("PATH", path_with_front(&shim))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session_name} [Created 1s ago]\n"),
            )
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{label}: {stderr}"
        );
        assert!(
            stderr.contains(&deny_path.display().to_string())
                && stderr.contains("blocked typed worker")
                && stderr.contains("fix typed"),
            "{label}: {stderr}"
        );
        let events_after = env.store().read_events().unwrap();
        assert_eq!(
            events_after.len(),
            events_before,
            "{label}: refused launch must not write store events: {events_after:?}"
        );
        assert!(
            !trace.exists(),
            "{label}: refused launch must not reach the mux"
        );
    }
}

#[cfg(unix)]
#[test]
fn message_create_runs_middleware() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Test worker\nharness: claude\ncapabilities: [read]",
        "Work the task.",
    );
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    let deny_path = mw_dir.join("deny.js");
    std::fs::write(
        &deny_path,
        "export default function (req, ctx) {\n\
         if (ctx.origin !== 'typed' || ctx.seat.prompt !== 'first task') {\n\
           return reject('unexpected ctx ' + JSON.stringify({ origin: ctx.origin, prompt: ctx.seat.prompt }));\n\
         }\n\
         return reject('blocked message create ' + req.profile, ['fix message create']);\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let shim = write_env_dump_shim(&env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    let session_name = workspace.session_name;
    let panes = r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#;
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &session_name,
        serde_json::from_str(panes).unwrap(),
    );
    let trace = env.home_root.join("msg-create-mw.log");
    let events_before = env.store().read_events().unwrap().len();

    let out = env
        .rimz()
        .args([
            "--mux",
            "zellij",
            "message",
            "--create",
            "@worker",
            "first task",
        ])
        .env("ZELLIJ_PANE_ID", "2")
        .env("ZELLIJ_SESSION_NAME", &session_name)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session_name} [Created 1s ago]\n"),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
        "{stderr}"
    );
    assert!(
        stderr.contains(&deny_path.display().to_string())
            && stderr.contains("blocked message create worker")
            && stderr.contains("fix message create"),
        "{stderr}"
    );
    let events_after = env.store().read_events().unwrap();
    assert_eq!(
        events_after.len(),
        events_before,
        "refused message --create must not write store events: {events_after:?}"
    );
    let runs = rimz::harness::run::list(env.store().paths()).unwrap();
    assert!(runs.is_empty(), "{runs:?}");
    let trace_text = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        !trace_text.contains("new-tab")
            && !trace_text.contains("new-pane")
            && !trace_text.contains("layout-json"),
        "refused message --create must not open a pane or tab:\n{trace_text}"
    );
}

#[cfg(unix)]
#[test]
fn startup_relaunch_does_not_run_middleware() {
    let env = Env::new();
    env.record(&env.project_root);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let launch_log = env.home_root.join("launches.log");
    let shim_dir = write_counting_dead_agent(&env, &launch_log);
    let idle_shell_marker = env.home_root.join("idle-shell.marker");
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('must not run on startup relaunch'); }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nstartup-relaunch-wait = \"0s\"\n[middleware]\nlaunch = [\"deny\"]\n",
    )
    .unwrap();
    let request = startup_death_request(&env, "launch_startup_mw");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_IDLE_SHELL_MARKER", &idle_shell_marker)
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(launch_count(&launch_log), 4, "{stderr}");
    assert_eq!(launch_retries(&env).len(), 3, "{stderr}");
    assert!(
        !stderr.contains("must not run on startup relaunch") && !stderr.contains("deny.js"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn hibernate_wake_does_not_run_middleware() {
    let env = Env::new();
    env.record(&env.project_root);
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('must not run on hibernate wake'); }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let runtime = env.runtime_paths();
    let kind = AgentKind::new_unchecked("claude");
    let session_id = AgentSessionId::from("sess-hibernate-wake-mw");
    let launch_id = AgentSessionId::from("launch_hibernate_wake_mw");
    let transcript = env.home_root.join("hibernate-wake.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    let wake_labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: launch_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: "sleepy".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    record: Some(Box::new(rimz::agents::LaunchRecord {
                        model: Some("sonnet".to_owned()),
                        ..Default::default()
                    })),
                    labels: wake_labels.clone(),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Tmux,
                    "%9",
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some(session_id.clone()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.agent_name = Some("sleepy".to_owned());
    observation.launch_id = Some(launch_id.clone());
    observation.pane_id = Some(rimz::ids::PaneId::from_parts(
        rimz::ids::MuxName::Tmux,
        "%9",
    ));
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.transcript_path = Some(transcript.display().to_string());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let hold_request = rimz::harness::launch::HibernateHoldRequest {
        workspace_id: workspace.workspace_id.clone(),
        session_name: workspace.session_name.clone(),
        project_root: env.project_root.clone(),
        kind,
        agent_id: session_id.clone(),
        launch_id: Some(launch_id),
        name: Some("sleepy".to_owned()),
        handle: Some("sleepy".to_owned()),
        epoch: None,
        cwd: Some(env.project_root.clone()),
        entered_worktree: None,
        close_pane_on_exit: false,
        attach_on_start: false,
        wake_error: None,
        wake_retry: None,
        since: None,
        reclaimed_bytes: 0,
    };
    let hold_argv =
        rimz::harness::launch::hibernate_hold_argv(&env.rimz_bin(), &runtime, &hold_request)
            .unwrap();
    let shim_dir = write_env_dump_shim(&env, "claude");
    let dump = env.home_root.join("hibernate-wake-env.dump");
    let output = env
        .rimz()
        .args(&hold_argv[1..])
        .arg("--root")
        .arg(&env.project_root)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .env("TMUX_PANE", "%9")
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        !stderr.contains("must not run on hibernate wake") && !stderr.contains("deny.js"),
        "{stderr}"
    );
    let dumped = std::fs::read_to_string(&dump).unwrap();
    assert!(
        dumped.contains("--resume") && dumped.contains(session_id.as_str()),
        "{dumped}"
    );
    let attaches: Vec<_> = store
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentAttach(payload)
                if payload.agent_id == session_id =>
            {
                Some(payload)
            }
            _ => None,
        })
        .collect();
    assert!(!attaches.is_empty(), "wake must record agent.attached");
    assert!(
        attaches.iter().all(|payload| payload.labels == wake_labels),
        "wake attaches must carry labels: {attaches:#?}"
    );
    let rows = store.audit_rows().unwrap();
    let row = rows
        .iter()
        .find(|row| row.agent_id == session_id)
        .expect("woken row");
    assert_eq!(row.labels, wake_labels);
}

#[cfg(target_os = "linux")]
#[test]
fn explain_runs_middleware_chain_across_outcomes_and_writes_nothing() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let state = env.state_path_for(&env.project_root);
    let runtime = env.runtime_paths();
    let rimz_home = env.rimz_home();
    let mw_dir = rimz_home.join("middleware");
    let cfg_path = rimz_home.join("config.toml");
    let probe_bin = env.home_root.join("probe-bin");
    crate::common::write_path_shim(
        &probe_bin,
        "bwrap",
        "for arg do last=$arg; done\n[ \"$last\" = /usr/bin/true ]",
    );
    let probe_path = path_with_front(&probe_bin);
    std::fs::create_dir_all(&mw_dir).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work instructions.",
    );

    std::fs::write(
        mw_dir.join("outer.js"),
        r#"
        export default function (req, ctx, next) {
            log("outer start");
            const first = attempt(() => next({ ...req, model: "sonnet" }));
            if (first.plan) {
                log("discarding sonnet");
            }
            const picked = next({
                ...req,
                model: "haiku",
                effort: "low",
                fast: true,
                isolation: "scoped",
            });
            return label(note(picked, "routed by outer"), "heavy");
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("inner.js"),
        r#"
        export default function (req, ctx, next) {
            const _accounts = ctx.accounts;
            log(`inner saw ${req.model}`);
            return label(next(req), "acct:work");
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        r#"
        export default function (req, ctx, next) {
            log("policy deny");
            return reject("no workers in this checkout", ["rimz config set middleware.launch '[]'"]);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("pause.js"),
        r#"
        export default function (req, ctx, next) {
            log("policy hold");
            return hold("waiting on window", { key: "quota" });
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("boom.js"),
        r#"
        export default function (req, ctx, next) {
            throw new Error("boom-sentinel");
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("swallow.js"),
        r#"
        export default function (req, ctx, next) {
            try {
                return next(req);
            } catch (_e) {
                return next({ ...req, model: "haiku" });
            }
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("bad_harness.js"),
        r#"
        export default function (req, ctx, next) {
            return next({ ...req, harness: "droid" });
        }
        "#,
    )
    .unwrap();

    std::fs::write(&cfg_path, "[agents]\nisolation = \"host\"\n").unwrap();
    let no_chain_human = env
        .rimz()
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert!(no_chain_human.status.success());
    let no_chain_stdout = String::from_utf8_lossy(&no_chain_human.stdout);
    assert!(
        !no_chain_stdout.contains("\nMiddleware\n"),
        "no chain must not print Middleware section:\n{no_chain_stdout}"
    );
    let no_chain_json_out = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert!(no_chain_json_out.status.success());
    let no_chain_json: serde_json::Value =
        serde_json::from_slice(&no_chain_json_out.stdout).unwrap();
    assert!(no_chain_json.get("middleware").is_none());
    assert!(no_chain_json.get("labels").is_none());
    assert!(!no_chain_stdout.contains("labels"));

    std::fs::write(
        &cfg_path,
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"outer\", \"inner\"]\n",
    )
    .unwrap();
    let roots = [
        env.home_root.as_path(),
        rimz_home.as_path(),
        state.root.as_path(),
        runtime.root.as_path(),
        env.project_root.as_path(),
    ];
    fn snapshot_tree(
        roots: &[&std::path::Path],
    ) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
        fn walk(
            dir: &std::path::Path,
            out: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
        ) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_dir() {
                    out.insert(path.clone(), None);
                    walk(&path, out);
                } else {
                    out.insert(path.clone(), std::fs::read(&path).ok());
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        for root in roots {
            if root.exists() {
                walk(root, &mut out);
            }
        }
        out
    }

    let before = snapshot_tree(&roots);

    let accept_human = env
        .rimz()
        .env("PATH", &probe_path)
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert!(
        accept_human.status.success(),
        "accept failed: {}",
        String::from_utf8_lossy(&accept_human.stderr)
    );
    let accept_stdout = String::from_utf8_lossy(&accept_human.stdout);
    assert!(accept_stdout.contains("\nMiddleware\n"), "{accept_stdout}");
    assert!(accept_stdout.contains("outer"), "{accept_stdout}");
    assert!(accept_stdout.contains("inner"), "{accept_stdout}");
    assert!(accept_stdout.contains("haiku"), "{accept_stdout}");
    assert!(
        accept_stdout.contains("scoped (middleware)"),
        "{accept_stdout}"
    );
    assert!(
        accept_stdout.contains("low (middleware)"),
        "{accept_stdout}"
    );
    assert!(accept_stdout.contains("on (middleware)"), "{accept_stdout}");
    assert!(accept_stdout.contains("[not returned]"), "{accept_stdout}");
    assert!(accept_stdout.contains("[returned]"), "{accept_stdout}");
    assert!(
        accept_stdout.contains("inner saw sonnet"),
        "{accept_stdout}"
    );
    assert!(accept_stdout.contains("inner saw haiku"), "{accept_stdout}");
    assert!(accept_stdout.contains("ctx.accounts"), "{accept_stdout}");
    assert!(
        accept_stdout.contains(r#""acct:work", "heavy""#),
        "{accept_stdout}"
    );
    assert!(
        accept_stdout.contains(r#"labels: ["acct:work","heavy"]"#),
        "{accept_stdout}"
    );

    let accept_json_out = env
        .rimz()
        .env("PATH", &probe_path)
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert!(accept_json_out.status.success());
    let accept_json: serde_json::Value = serde_json::from_slice(&accept_json_out.stdout).unwrap();
    assert_eq!(accept_json["model"], "haiku");
    assert_eq!(accept_json["effort"], "low");
    assert_eq!(accept_json["effort_source"], "middleware");
    assert_eq!(accept_json["fast"], true);
    assert_eq!(accept_json["fast_source"], "middleware");
    assert_eq!(accept_json["isolation"], "scoped");
    assert_eq!(accept_json["isolation_source"], "middleware");
    assert_eq!(
        accept_json["labels"],
        serde_json::json!(["acct:work", "heavy"])
    );
    let mw = &accept_json["middleware"];
    assert_eq!(mw["chain"][0]["stem"], "outer");
    assert_eq!(mw["chain"][1]["stem"], "inner");
    assert_eq!(mw["result"]["kind"], "plan");
    assert_eq!(mw["result"]["plan"]["model"], "haiku");
    assert_eq!(mw["result"]["plan"]["notes"][0], "routed by outer");
    assert_eq!(
        mw["result"]["plan"]["labels"],
        serde_json::json!(["acct:work", "heavy"])
    );
    assert!(
        mw["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["message"] == "inner saw sonnet" && entry["returned"] == false)
    );
    assert!(
        mw["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["message"] == "inner saw haiku" && entry["returned"] == true)
    );
    assert_eq!(mw["facts"][0]["kind"], "property");
    assert_eq!(mw["facts"][0]["name"], "accounts");

    let prompt_out = env
        .rimz()
        .env("PATH", &probe_path)
        .args(["agents", "explain", "worker", "--prompt"])
        .output()
        .unwrap();
    assert!(prompt_out.status.success());
    let prompt_stdout = String::from_utf8_lossy(&prompt_out.stdout);
    assert!(prompt_stdout.contains("Work instructions."));
    assert!(!prompt_stdout.contains("Middleware"));

    let after_accept = snapshot_tree(&roots);
    assert_eq!(
        before, after_accept,
        "explain with chain must write nothing"
    );
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    let empty_bin = tempfile::tempdir().unwrap();
    let preflight_human = env
        .rimz()
        .env("PATH", empty_bin.path())
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert!(!preflight_human.status.success());
    let preflight_stdout = String::from_utf8_lossy(&preflight_human.stdout);
    let preflight_stderr = String::from_utf8_lossy(&preflight_human.stderr);
    assert!(
        preflight_stderr.contains("bwrap"),
        "expected bwrap preflight error on stderr: {preflight_stderr}"
    );
    assert!(
        preflight_stdout.contains("Middleware"),
        "post-accept error must print middleware trace on stdout: {preflight_stdout}"
    );
    assert!(preflight_stdout.contains("outer"), "{preflight_stdout}");
    assert!(preflight_stdout.contains("scoped"), "{preflight_stdout}");

    let preflight_json_out = env
        .rimz()
        .env("PATH", empty_bin.path())
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert!(!preflight_json_out.status.success());
    let preflight_json: serde_json::Value = serde_json::from_slice(&preflight_json_out.stdout)
        .unwrap_or_else(|err| {
            panic!(
                "post-accept --json error must print failure report: {err}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&preflight_json_out.stdout),
                String::from_utf8_lossy(&preflight_json_out.stderr),
            )
        });
    assert_eq!(preflight_json["target"], "worker");
    assert_eq!(preflight_json["middleware"]["result"]["kind"], "plan");
    assert_eq!(
        preflight_json["middleware"]["result"]["plan"]["isolation"],
        "scoped"
    );
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    std::fs::write(&cfg_path, "[middleware]\nlaunch = [\"missing\"]\n").unwrap();
    let missing = env
        .rimz()
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(122));
    let missing_err = String::from_utf8_lossy(&missing.stderr);
    assert!(
        missing_err.contains("middleware/missing.js"),
        "{missing_err}"
    );
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    std::fs::write(&cfg_path, "[middleware]\nlaunch = [\"deny\"]\n").unwrap();
    let reject_human = env
        .rimz()
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert_eq!(reject_human.status.code(), Some(122));
    let reject_stdout = String::from_utf8_lossy(&reject_human.stdout);
    let reject_stderr = String::from_utf8_lossy(&reject_human.stderr);
    assert!(reject_stdout.contains("Middleware"), "{reject_stdout}");
    assert!(!reject_stdout.contains("Plan\n"), "{reject_stdout}");
    assert!(
        reject_stderr.contains("no workers in this checkout"),
        "{reject_stderr}"
    );
    let reject_json_out = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert_eq!(reject_json_out.status.code(), Some(122));
    let reject_json: serde_json::Value = serde_json::from_slice(&reject_json_out.stdout).unwrap();
    assert_eq!(reject_json["middleware"]["result"]["kind"], "reject");
    assert_eq!(
        reject_json["middleware"]["result"]["reason"],
        "no workers in this checkout"
    );
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    std::fs::write(&cfg_path, "[middleware]\nlaunch = [\"pause\"]\n").unwrap();
    let started = std::time::Instant::now();
    let hold_out = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(hold_out.status.code(), Some(122));
    let hold_json: serde_json::Value = serde_json::from_slice(&hold_out.stdout).unwrap();
    assert_eq!(hold_json["middleware"]["result"]["kind"], "hold");
    assert_eq!(hold_json["middleware"]["result"]["key"], "quota");
    assert!(
        String::from_utf8_lossy(&hold_out.stderr).contains("waiting on window"),
        "{}",
        String::from_utf8_lossy(&hold_out.stderr)
    );
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    std::fs::write(
        &cfg_path,
        "[middleware]\nlaunch = [\"swallow\", \"boom\"]\n",
    )
    .unwrap();
    let fault = env
        .rimz()
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert_eq!(fault.status.code(), Some(122));
    let fault_stdout = String::from_utf8_lossy(&fault.stdout);
    let fault_stderr = String::from_utf8_lossy(&fault.stderr);
    assert!(
        fault_stderr.contains("middleware/boom.js"),
        "{fault_stderr}"
    );
    assert!(fault_stdout.contains("Middleware"), "{fault_stdout}");
    for line in fault_stdout.lines().chain(fault_stderr.lines()) {
        let trimmed = line.trim_start();
        assert!(
            !trimmed.to_ascii_lowercase().starts_with("model:")
                || !trimmed.to_ascii_lowercase().contains("haiku"),
            "fault must not print accepted haiku plan line: {line}"
        );
    }
    assert!(!rimz_home.join("logs/middleware.log.jsonl").exists());

    std::fs::write(&cfg_path, "[middleware]\nlaunch = [\"bad_harness\"]\n").unwrap();
    let refusal = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert_eq!(refusal.status.code(), Some(122));
    let refusal_json: serde_json::Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert_eq!(refusal_json["middleware"]["result"]["kind"], "refusal");
    assert!(
        String::from_utf8_lossy(&refusal.stderr).contains("after middleware"),
        "{}",
        String::from_utf8_lossy(&refusal.stderr)
    );

    std::fs::write(&cfg_path, "this is = = broken\n").unwrap();
    let broken = env
        .rimz()
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert_eq!(broken.status.code(), Some(122));
    let broken_err = String::from_utf8_lossy(&broken.stderr);
    assert!(
        broken_err.contains(&cfg_path.display().to_string()),
        "{broken_err}"
    );
    assert!(!broken_err.contains("rimz: warning:"), "{broken_err}");

    std::fs::write(
        &cfg_path,
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"outer\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
    std::fs::write(
        env.project_root.join(".rimz/config.toml"),
        "[middleware]\nlaunch = [\"deny\"]\n",
    )
    .unwrap();
    let project_mw = env
        .rimz()
        .env("PATH", &probe_path)
        .args(["agents", "explain", "worker"])
        .output()
        .unwrap();
    assert!(
        project_mw.status.success(),
        "{}",
        String::from_utf8_lossy(&project_mw.stderr)
    );
    let project_mw_err = String::from_utf8_lossy(&project_mw.stderr);
    assert!(project_mw_err.contains("middleware"), "{project_mw_err}");
    assert!(
        !project_mw_err.contains("no workers in this checkout"),
        "{project_mw_err}"
    );
    std::fs::remove_file(env.project_root.join(".rimz/config.toml")).unwrap();

    std::fs::write(&cfg_path, "[middleware]\nlaunch = [\"deny\"]\n").unwrap();
    env.record(&env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let mut obs = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-explain-replay".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    obs.agent_name = Some("calm-coder".to_owned());
    obs.launch_id = Some("launch-replay-1".into());
    obs.launch.profile = Some("worker".to_owned());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &obs,
        ))
        .unwrap();
    let replay_out = env
        .rimz()
        .args(["agents", "explain", "@calm-coder", "--json"])
        .output()
        .unwrap();
    assert!(
        replay_out.status.success(),
        "replay must bypass middleware: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let replay_json: serde_json::Value = serde_json::from_slice(&replay_out.stdout).unwrap();
    assert!(replay_json.get("middleware").is_none());

    let replay_ctx = env
        .rimz()
        .args(["agents", "explain", "@calm-coder", "--context", "{}"])
        .output()
        .unwrap();
    assert!(!replay_ctx.status.success());
    assert!(
        String::from_utf8_lossy(&replay_ctx.stderr).contains("--context"),
        "{}",
        String::from_utf8_lossy(&replay_ctx.stderr)
    );
}

#[cfg(unix)]
#[test]
fn explain_context_document_flips_branches_and_refuses_invalid_documents() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let runtime = env.runtime_paths();
    let rimz_home = env.rimz_home();
    let mw_dir = rimz_home.join("middleware");
    let cfg_path = rimz_home.join("config.toml");
    let pressure_root = env.home_root.join("fake-proc");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::create_dir_all(pressure_root.join("proc/pressure")).unwrap();
    std::fs::write(
        pressure_root.join("proc/pressure/cpu"),
        "some avg10=1.00 avg60=2.00 avg300=3.00 total=10\n",
    )
    .unwrap();
    let work_home = env.home_root.join("claude-work");
    std::fs::create_dir_all(&work_home).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work.",
    );

    let now = {
        let current = jiff::Timestamp::now();
        jiff::Timestamp::new(current.as_second(), 231_109_876).unwrap()
    };
    let now_ms = now.as_millisecond() as u64;
    let claude_work: rimz::ids::LoginKey = "claude@work".parse().unwrap();
    let mut accounts = rimz::agents::account::AccountsCache::default();
    accounts.logins.insert(
        claude_work.clone(),
        rimz::agents::account::ProviderRecord {
            ok: true,
            probed_at_ms: now_ms,
            login: Some(rimz::agents::account::RecordedLogin::LoggedIn),
            account: Some(rimz::agents::AgentAccount {
                plan: Some("max_5x".to_owned()),
                plan_name: Some("Max 5x".to_owned()),
                metered: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    std::fs::create_dir_all(runtime.shared_accounts_path().parent().unwrap()).unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(&runtime.shared_accounts_path(), &accounts)
        .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::account::RateLimitsCache::shared_path(&runtime),
        &rimz::agents::account::RateLimitsCache {
            entries: [(
                claude_work.clone().into(),
                rimz::agents::RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            duration_mins: Some(300),
                            used_percentage: Some(100),
                            observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
                            resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    )
    .unwrap();

    std::fs::write(
        mw_dir.join("by_accounts.js"),
        r#"
        export default function (req, ctx, next) {
            const allSpent = ctx.accounts.every(a => a.status === "logged_out");
            return next({ ...req, model: allSpent ? "haiku" : "sonnet" });
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("by_machine.js"),
        r#"
        export default function (req, ctx, next) {
            const hot = ctx.machine.pressure.cpu && ctx.machine.pressure.cpu.avg10 >= 90
                && ctx.machine.disk_free_bytes === 555000;
            return next({ ...req, model: hot ? "haiku" : "sonnet" });
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("by_window.js"),
        r#"
        export default function (req, ctx, next) {
            const room = ctx.reading("window.5h.left", { provider: "claude" });
            const work = ctx.reading("window.5h.left", { provider: "claude", account: "work" });
            return next({ ...req, model: room === "12" && work === "80" ? "haiku" : "sonnet" });
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("by_now.js"),
        r#"
        export default function (req, ctx, next) {
            const left = ctx.reading("window.5h.left", { provider: "claude" });
            const plan = next(req);
            if (left === "100" && plan.ready === "no" && plan.reason === "exhausted") {
                return next({ ...req, model: "haiku" });
            }
            return plan;
        }
        "#,
    )
    .unwrap();

    let write_cfg = |stem: &str| {
        std::fs::write(
            &cfg_path,
            format!(
                "[agents]\nisolation = \"host\"\n[accounts.claude.work]\nhome = {work_home:?}\nhistory = \"standalone\"\n[accounts.use]\nclaude = \"work\"\n[middleware]\nlaunch = [{stem:?}]\n"
            ),
        )
        .unwrap();
    };

    write_cfg("by_accounts");
    let baseline: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args(["agents", "explain", "worker", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(baseline["model"], "sonnet");

    let flipped_accounts: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                r#"{"accounts":[{"kind":"claude","account":"claude@work","status":"logged_out"}]}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(flipped_accounts["model"], "haiku");
    assert_eq!(
        flipped_accounts["middleware"]["facts"][0]["name"],
        "accounts"
    );

    write_cfg("by_machine");
    let ctx_file = env.home_root.join("machine-ctx.json");
    std::fs::write(
        &ctx_file,
        r#"{"machine":{"pressure":{"cpu":{"avg10":95}}}}"#,
    )
    .unwrap();
    let flipped_machine: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .env("RIMZ_TEST_PRESSURE_ROOT", &pressure_root)
            .env("RIMZ_TEST_DISK_SPACE", "555000,1000000")
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                ctx_file.to_str().unwrap(),
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(flipped_machine["model"], "haiku");
    assert_eq!(flipped_machine["middleware"]["facts"][0]["name"], "machine");

    write_cfg("by_window");
    let flipped_window: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                r#"{"reading":{"window.5h.left":{"claude":"12","claude@work":"80"}}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(flipped_window["model"], "haiku");
    assert_eq!(
        flipped_window["middleware"]["facts"][0]["key"],
        "window.5h.left"
    );

    write_cfg("by_now");
    let after_reset = (now + jiff::SignedDuration::from_hours(2)).to_string();
    let flipped_now: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                &format!(r#"{{"now":"{after_reset}"}}"#),
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(flipped_now["model"], "haiku");

    std::fs::write(
        mw_dir.join("parse_timestamps.js"),
        r#"
        export default function (req, ctx, next) {
            const parseBoth = (label, raw) => {
                if (typeof raw !== "string") throw new Error(`missing ${label}`);
                const a = new Date(raw).getTime();
                const b = Date.parse(raw);
                if (!Number.isFinite(a) || a !== b) {
                    throw new Error(`bad ${label}=${raw}: ${a} vs ${b}`);
                }
            };
            parseBoth("ctx.now", ctx.now);
            const plan = next(req);
            parseBoth("plan.readAt", plan.readAt);
            const work = ctx.accounts.find(row => row.account === "claude@work");
            if (!work || !work.windows || work.windows.length === 0) {
                throw new Error("missing window");
            }
            parseBoth("window.observed_at", work.windows[0].observed_at);
            parseBoth("window.resets_at", work.windows[0].resets_at);
            return plan;
        }
        "#,
    )
    .unwrap();
    write_cfg("parse_timestamps");
    let live_explain = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert!(
        live_explain.status.success(),
        "real-clock explain must parse exposed timestamps: {}",
        String::from_utf8_lossy(&live_explain.stderr)
    );
    let offset_now = "2026-12-15T23:36:58.231109876+02:00";
    let override_explain = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--json",
            "--context",
            &format!(r#"{{"now":"{offset_now}"}}"#),
        ])
        .output()
        .unwrap();
    assert!(
        override_explain.status.success(),
        "--context now with 9-digit fraction and offset must parse: {}",
        String::from_utf8_lossy(&override_explain.stderr)
    );

    let unknown_key = env
        .rimz()
        .args(["agents", "explain", "worker", "--context", r#"{"bogus":1}"#])
        .output()
        .unwrap();
    assert_eq!(unknown_key.status.code(), Some(2));
    let unknown_err = String::from_utf8_lossy(&unknown_key.stderr);
    assert!(unknown_err.contains("bogus"), "{unknown_err}");
    assert!(unknown_err.contains("reading"), "{unknown_err}");

    let bad_now = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--context",
            r#"{"now":"not-a-timestamp"}"#,
        ])
        .output()
        .unwrap();
    assert_eq!(bad_now.status.code(), Some(2));

    let bad_json = env
        .rimz()
        .args(["agents", "explain", "worker", "--context", r#"[1,2]"#])
        .output()
        .unwrap();
    assert_eq!(bad_json.status.code(), Some(2));

    let missing_file = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--context",
            "/nonexistent/context.json",
        ])
        .output()
        .unwrap();
    assert_eq!(missing_file.status.code(), Some(2));
}

#[test]
fn explain_context_counts_overrides_live_census_and_refuses_invalid_counts() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let rimz_home = env.rimz_home();
    let mw_dir = rimz_home.join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work.",
    );
    std::fs::write(
        mw_dir.join("by_count.js"),
        r#"
        export default function (req, ctx, next) {
            const heavy = ctx.count("heavy");
            const liveOnly = ctx.count("live-only");
            const resOnly = ctx.count("res-only");
            log(`heavy=${heavy} liveOnly=${liveOnly} resOnly=${resOnly}`);
            if (heavy === 2 && liveOnly === 1 && resOnly === 1) {
                return next({ ...req, model: "haiku" });
            }
            return next({ ...req, model: "sonnet" });
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"by_count\"]\n",
    )
    .unwrap();

    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    env.store()
        .begin_agent_launch_batch(
            &[rimz::store::writer::AgentLaunchRequest {
                kind: AgentKind::new_unchecked("claude"),
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                agent_id: rimz::ids::AgentSessionId::from("live-labeled-1"),
                name: rimz::store::writer::AgentLaunchName::Explicit("live-one".to_owned()),
                launch: LaunchParams {
                    labels: ["live-only"].into_iter().map(str::to_owned).collect(),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            rimz::store::writer::AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();

    let res_dir = rimz_home.join("launch-reservations");
    std::fs::create_dir_all(&res_dir).unwrap();
    std::fs::write(
        res_dir.join("res-only-seat.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "seat_id": "res-only-seat",
            "workspace_id": workspace.workspace_id,
            "owner": { "pid": std::process::id() },
            "labels": ["res-only"],
            "created_ms": 1_700_000_000_000u64,
        }))
        .unwrap(),
    )
    .unwrap();

    let live_text = String::from_utf8(
        env.rimz()
            .args(["agents", "explain", "worker"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(live_text.contains(r#"ctx.count("heavy")"#), "{live_text}");
    assert!(
        live_text.contains(r#"ctx.count("live-only")"#),
        "{live_text}"
    );
    assert!(
        live_text.contains(r#"ctx.count("res-only")"#),
        "{live_text}"
    );
    assert!(
        live_text.contains("heavy=0 liveOnly=1 resOnly=1"),
        "{live_text}"
    );

    let live_json: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args(["agents", "explain", "worker", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(live_json["model"], "sonnet");
    assert_eq!(
        live_json["middleware"]["facts"],
        serde_json::json!([
            { "kind": "count", "key": "heavy" },
            { "kind": "count", "key": "live-only" },
            { "kind": "count", "key": "res-only" },
        ])
    );

    let overridden: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                r#"{"counts":{"heavy":2}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(overridden["model"], "haiku");
    assert_eq!(
        overridden["middleware"]["facts"],
        serde_json::json!([
            { "kind": "count", "key": "heavy" },
            { "kind": "count", "key": "live-only" },
            { "kind": "count", "key": "res-only" },
        ])
    );

    let unknown_key = env
        .rimz()
        .args(["agents", "explain", "worker", "--context", r#"{"bogus":1}"#])
        .output()
        .unwrap();
    assert_eq!(unknown_key.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown_key.stderr).contains("counts"),
        "{}",
        String::from_utf8_lossy(&unknown_key.stderr)
    );

    for bad in [
        r#"{"counts":"bad"}"#,
        r#"{"counts":{"":1}}"#,
        r#"{"counts":{"heavy":-1}}"#,
        r#"{"counts":{"heavy":1.5}}"#,
        r#"{"counts":{"heavy":"2"}}"#,
    ] {
        let out = env
            .rimz()
            .args(["agents", "explain", "worker", "--context", bad])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad}, got {:?}, stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn explain_limit_renders_plan_limits_and_evaluates_hold_and_reject_with_context_counts() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let rimz_home = env.rimz_home();
    let mw_dir = rimz_home.join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work.",
    );
    std::fs::write(
        mw_dir.join("limit_gate.js"),
        r#"
        export default function (req, _ctx, next) {
            let p = next(req);
            p = limit(p, "heavy", 2);
            p = limit(p, "acct:work", 4);
            return p;
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("limit_zero.js"),
        "export default (req, _ctx, next) => limit(next(req), 'heavy', 0);\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"limit_gate\"]\n",
    )
    .unwrap();

    let text_out = String::from_utf8(
        env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--context",
                r#"{"counts":{"heavy":1,"acct:work":0}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        text_out.contains(r#"limits: [{"key":"acct:work","max":4},{"key":"heavy","max":2}]"#),
        "explain text must render plan limits:\n{text_out}"
    );
    assert!(
        text_out.contains(r#"ctx.count("heavy")"#)
            && text_out.contains(r#"ctx.count("acct:work")"#),
        "explain text must render count facts:\n{text_out}"
    );

    let json_out: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                r#"{"counts":{"heavy":1,"acct:work":0}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        json_out["labels"],
        serde_json::json!(["acct:work", "heavy"])
    );
    assert_eq!(
        json_out["middleware"]["result"]["plan"]["limits"],
        serde_json::json!([
            { "key": "acct:work", "max": 4 },
            { "key": "heavy", "max": 2 },
        ])
    );

    let held = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--json",
            "--context",
            r#"{"counts":{"heavy":2}}"#,
        ])
        .output()
        .unwrap();
    assert_eq!(
        held.status.code(),
        Some(122),
        "held explain must exit 122, stderr: {}",
        String::from_utf8_lossy(&held.stderr)
    );
    let held_json: serde_json::Value = serde_json::from_slice(&held.stdout).unwrap();
    assert_eq!(held_json["middleware"]["result"]["kind"], "hold");
    assert_eq!(held_json["middleware"]["result"]["key"], "limit:heavy");
    assert_eq!(
        held_json["middleware"]["result"]["reason"],
        "limit `heavy` reached (2/2 running)"
    );

    std::fs::write(
        rimz_home.join("config.toml"),
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"limit_zero\"]\n",
    )
    .unwrap();
    let rejected = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        rejected.status.code(),
        Some(122),
        "rejected explain must exit 122, stderr: {}",
        String::from_utf8_lossy(&rejected.stderr)
    );
    let rejected_json: serde_json::Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(rejected_json["middleware"]["result"]["kind"], "reject");
    assert!(
        rejected_json["middleware"]["result"]["fixes"][0]
            .as_str()
            .is_some_and(|fix| fix.contains("limit_zero.js") && fix.contains("heavy")),
        "expected U1 fix in rejected explain: {rejected_json}"
    );
}

#[test]
fn explain_windowed_limit_and_count_with_starts_and_now() {
    let env = Env::new();
    assert!(init_launch_repo(&env.project_root));
    let rimz_home = env.rimz_home();
    let mw_dir = rimz_home.join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work.",
    );
    std::fs::write(
        mw_dir.join("win_gate.js"),
        r#"
        export default function (req, ctx, next) {
            let p = next(req);
            const seen = ctx.count("heavy", { per: "60m" });
            p = note(p, `seen=${seen}`);
            p = limit(p, "heavy", 2);
            p = limit(p, "heavy", 5, { per: "60m" });
            p = limit(p, "heavy", 10, { per: "24h" });
            return p;
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("win_zero.js"),
        r#"export default (req, _ctx, next) => limit(next(req), "heavy", 0, { per: "1h" });"#,
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("config.toml"),
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"win_gate\"]\n",
    )
    .unwrap();

    let text_out = String::from_utf8(
        env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--context",
                r#"{"counts":{"heavy":1},"starts":{"heavy":{"60m":3,"24h":8}}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        text_out.contains(
            r#"limits: [{"key":"heavy","max":2},{"key":"heavy","max":5,"per":"1h"},{"key":"heavy","max":10,"per":"1d"}]"#
        ),
        "explain text must render canonical windowed limits:\n{text_out}"
    );
    assert!(
        text_out.contains(r#"ctx.count("heavy")"#)
            && text_out.contains(r#"ctx.count("heavy", per="1h")"#)
            && text_out.contains(r#"ctx.count("heavy", per="1d")"#),
        "explain text must render concurrent and windowed count facts:\n{text_out}"
    );

    let json_out: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                r#"{"counts":{"heavy":1},"starts":{"heavy":{"60m":3,"24h":8}}}"#,
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        json_out["middleware"]["result"]["plan"]["limits"],
        serde_json::json!([
            { "key": "heavy", "max": 2 },
            { "key": "heavy", "max": 5, "per": "1h" },
            { "key": "heavy", "max": 10, "per": "1d" },
        ])
    );
    assert_eq!(
        json_out["middleware"]["facts"],
        serde_json::json!([
            { "kind": "count", "key": "heavy", "per": "1h" },
            { "kind": "count", "key": "heavy" },
            { "kind": "count", "key": "heavy", "per": "1d" },
        ])
    );

    let held = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--json",
            "--context",
            r#"{"counts":{"heavy":0},"starts":{"heavy":{"60m":5,"1d":5}}}"#,
        ])
        .output()
        .unwrap();
    assert_eq!(
        held.status.code(),
        Some(122),
        "held windowed explain must exit 122, stderr: {}",
        String::from_utf8_lossy(&held.stderr)
    );
    let held_json: serde_json::Value = serde_json::from_slice(&held.stdout).unwrap();
    assert_eq!(held_json["middleware"]["result"]["kind"], "hold");
    assert_eq!(held_json["middleware"]["result"]["key"], "limit:heavy/1h");
    assert_eq!(
        held_json["middleware"]["result"]["reason"],
        "limit `heavy` reached (5/5 started in 1h)"
    );

    let starts_path = rimz_home.join("launch-starts").join("starts.jsonl");
    std::fs::create_dir_all(starts_path.parent().unwrap()).unwrap();
    let base_ms: u64 = 1_770_000_000_000;
    let mut lines = String::new();
    for i in 0..5 {
        lines.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "version": 1,
                "seat_id": format!("live-start-{i}"),
                "started_ms": base_ms,
                "labels": ["heavy"],
            })
        ));
    }
    std::fs::write(&starts_path, &lines).unwrap();
    let before_bytes = std::fs::read(&starts_path).unwrap();

    let live_inside = jiff::Timestamp::from_millisecond((base_ms + 1_800_000) as i64)
        .unwrap()
        .to_string();
    let live_held = env
        .rimz()
        .args([
            "agents",
            "explain",
            "worker",
            "--json",
            "--context",
            &format!(r#"{{"now":{live_inside:?}}}"#),
        ])
        .output()
        .unwrap();
    assert_eq!(
        live_held.status.code(),
        Some(122),
        "live starts.jsonl inside 1h window must hold: stderr={}",
        String::from_utf8_lossy(&live_held.stderr)
    );
    let live_held_json: serde_json::Value = serde_json::from_slice(&live_held.stdout).unwrap();
    assert_eq!(
        live_held_json["middleware"]["result"]["key"],
        "limit:heavy/1h"
    );
    assert_eq!(
        live_held_json["middleware"]["result"]["reason"],
        "limit `heavy` reached (5/5 started in 1h)"
    );

    let live_after = jiff::Timestamp::from_millisecond((base_ms + 3_600_000) as i64)
        .unwrap()
        .to_string();
    let live_pass: serde_json::Value = serde_json::from_slice(
        &env.rimz()
            .args([
                "agents",
                "explain",
                "worker",
                "--json",
                "--context",
                &format!(r#"{{"now":{live_after:?}}}"#),
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        live_pass["middleware"]["result"]["plan"]["notes"],
        serde_json::json!(["seen=0"])
    );
    assert_eq!(
        std::fs::read(&starts_path).unwrap(),
        before_bytes,
        "explain must not modify starts.jsonl"
    );

    for bad in [
        r#"{"starts":{"heavy":{"60m":1,"1h":2}}}"#,
        r#"{"starts":{"heavy":{"0s":1}}}"#,
        r#"{"starts":{"heavy":{"31d":1}}}"#,
        r#"{"starts":{"heavy":{"1h":-1}}}"#,
    ] {
        let out = env
            .rimz()
            .args(["agents", "explain", "worker", "--context", bad])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "invalid starts context `{bad}` must exit 2, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    std::fs::write(
        rimz_home.join("config.toml"),
        "[agents]\nisolation = \"host\"\n[middleware]\nlaunch = [\"win_zero\"]\n",
    )
    .unwrap();
    let rejected = env
        .rimz()
        .args(["agents", "explain", "worker", "--json"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(122));
    let rejected_json: serde_json::Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(rejected_json["middleware"]["result"]["kind"], "reject");
    assert!(
        rejected_json["middleware"]["result"]["fixes"][0]
            .as_str()
            .is_some_and(|fix| fix.contains("win_zero.js") && fix.contains("(per 1h)")),
        "expected windowed U1 fix in rejected explain: {rejected_json}"
    );
}
