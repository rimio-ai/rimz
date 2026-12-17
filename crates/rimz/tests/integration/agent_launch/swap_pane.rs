//! `agents restart` and `agents molt` replace the pane the hosting lookup answers for the
//! agent, read before restart's preflights and again after them, and close that pane only
//! once a read after the replacement bound no longer finds the agent there.

use std::io::Write as _;
use std::process::Stdio;
use std::time::Duration;

use super::*;
use crate::common::DeliveryRendezvous;

/// The zellij panes of `ids` as the room's listing, in JSON.
fn listing(ids: &[u64]) -> String {
    let panes = ids
        .iter()
        .map(|id| serde_json::json!({"id": id, "is_plugin": false, "tab_id": 1, "title": "claude", "pane_command": "claude"}))
        .collect::<Vec<_>>();
    serde_json::Value::Array(panes).to_string()
}

fn mux_log(env: &Env) -> String {
    std::fs::read_to_string(env.home_root.join("mux.log")).unwrap_or_default()
}

fn replacement_recorded(env: &Env) -> bool {
    env.store()
        .audit_rows()
        .unwrap()
        .iter()
        .any(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
}

/// The listing no longer shows `@planner`'s stored pane, so the lookup hosts it nowhere: the
/// restart refuses and opens nothing, before the folder-trust preflight could act on the
/// folder the fixture leaves undecided: no trust notice and no grant.
#[test]
fn restart_of_an_agent_hosted_nowhere_refuses_and_opens_nothing() {
    let (env, mut command) = owed_planner_restart(false, &listing(&[2]));
    let claude_config = env.home_root.join(".claude.json");
    std::fs::remove_file(&claude_config).unwrap();
    let output = command.bounded_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains("error: agent has no bound pane; nothing to restart"),
        "{stderr}"
    );
    assert!(!stderr.contains("has no trust decision for"), "{stderr}");
    assert!(!claude_config.exists(), "a folder-trust grant was written");
    assert!(!mux_log(&env).contains("new-pane"), "{}", mux_log(&env));
    assert!(!replacement_recorded(&env));
}

/// The agent moves to another pane while the restart runs its preflights: the read after
/// them finds it elsewhere, so the restart refuses and opens nothing.
#[test]
fn restart_refuses_when_the_agent_moves_during_its_checks() {
    let (env, mut command) = owed_planner_restart(false, &listing(&[1, 2]));
    let hold = DeliveryRendezvous::new(&env, "before-read");
    let restart = command
        .env("RIMZ_TEST_AGENT_PANE_BEFORE_READ", &hold.path)
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The first read places the agent before the preflights; the second follows them.
    if let Some(mut first) = hold.arrive_timeout(Duration::from_secs(10)) {
        first.write_all(&[0]).unwrap();
        if let Some(mut second) = hold.arrive_timeout(Duration::from_secs(10)) {
            let mut observation = AgentLifecycleObservation::new(
                Some("provider-session".into()),
                LifecycleSignal::Registered,
            );
            observation.agent_name = Some("planner".to_owned());
            observation.launch_id = Some("launch-session".into());
            observation.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_2").unwrap());
            let workspace = env.resolve_workspace(&env.project_root);
            env.store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    "claude",
                    "SessionStart",
                    &observation,
                ))
                .unwrap();
            second.write_all(&[0]).unwrap();
        }
    }
    let output = restart.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains(
            "error: the agent moved from pane zellij:terminal_1 to pane zellij:terminal_2 \
             during the restart's checks; nothing was restarted"
        ),
        "{stderr}"
    );
    assert!(!mux_log(&env).contains("new-pane"), "{}", mux_log(&env));
    assert!(!replacement_recorded(&env));
}

/// The pane a restart replaced is closed only once the lookup no longer finds the agent in
/// it: a replacement bound in that same pane leaves it open with a warning, and a resumed one
/// bound in a listed pane of its own closes the replaced pane alone.
#[test]
fn restart_closes_the_replaced_pane_only_once_the_agent_left_it() {
    let (env, mut command) = owed_planner_restart(false, &listing(&[1]));
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "old")
        .env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "300")
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "warning: the agent is still in pane zellij:terminal_1 after its replacement \
             bound; the pane was not closed"
        ),
        "{stderr}"
    );
    assert!(!mux_log(&env).contains("close-pane"), "{}", mux_log(&env));

    let (env, mut command) = owed_planner_restart(true, &listing(&[1, 9999]));
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let closed = mux_log(&env)
        .lines()
        .filter(|line| line.contains("close-pane"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert!(closed[0].contains("terminal_1"), "{closed:?}");
}

/// A molt whose caller the lookup hosts nowhere, its stored pane no longer listed, refuses
/// before it reserves the swap and opens nothing.
#[test]
fn molt_of_a_caller_hosted_nowhere_refuses_before_reserving_the_swap() {
    let (env, output) = molt_over(&[2], false, LaunchParams::default(), &[], |_| {});
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains("error: molt needs the caller's own pane; nothing was changed"),
        "{stderr}"
    );
    assert!(!mux_log(&env).contains("new-pane"), "{}", mux_log(&env));
    assert!(!replacement_recorded(&env));
}

/// A molt whose caller resolves to a session of its launch other than the one the lookup
/// holds in the launch's pane refuses before it reserves the swap and opens nothing.
#[test]
fn molt_of_a_caller_whose_launch_another_session_holds_refuses() {
    let (env, output) = molt_over(&[1, 2], true, LaunchParams::default(), &[], |_| {});
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains(
            "error: another session of the agent, revived-session, holds its pane \
             zellij:terminal_2; nothing was changed"
        ),
        "{stderr}"
    );
    let log = mux_log(&env);
    assert!(!log.contains("new-pane"), "{log}");
    assert!(!log.contains("close-pane"), "{log}");
    assert!(!replacement_recorded(&env));
}

/// A molt beside its checkout's dead language-server broker, whose lease holder lives, starts a
/// broker that takes the row over.
#[test]
fn molt_revives_its_checkouts_lost_language_server() {
    let mut lost = None;
    let (env, output) = molt_over(&[1], false, LaunchParams::default(), &[], |env| {
        lost = Some(crate::lsp::lost_row_for_relaunch(env));
    });
    assert!(output.status.success(), "{output:?}");
    let (directory, previous) = lost.unwrap();
    crate::lsp::assert_relaunch_revived(&env, &directory, &previous);
}

/// `@planner`'s own `agents molt` over a room listing the zellij panes `ids`, with a revived
/// second session of its launch in `terminal_2` when `revived`, `@planner` launched with
/// `launch`, `extra` after its note, and `prepare` run on the room before it.
fn molt_over(
    ids: &[u64],
    revived: bool,
    launch: LaunchParams,
    extra: &[&str],
    prepare: impl FnOnce(&Env),
) -> (Env, std::process::Output) {
    let env = Env::new();
    env.install_agent_hooks("claude");
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::trust_claude_project(&env, &env.project_root);
    register_paned_planner(&env, launch, None);
    if revived {
        register_revived_planner(&env, "terminal_2");
    }
    prepare(&env);
    let workspace = env.resolve_workspace(&env.project_root);
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "molt-shell", &[]);
    let panes = listing(ids);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(&panes).unwrap(),
    );
    let mut molt = crate::common::wait::agent_wait(&env);
    if revived {
        // Without its launch id the caller resolves by its pane, `terminal_1`, to the
        // session there, which the launch's lookup does not hold.
        molt.env_remove("RIMZ_AGENT_ID");
    }
    let output = molt
        .args(["--mux", "zellij", "agents", "molt", "continue the work"])
        .args(extra)
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .env("PATH", path_with_front(&shim))
        .env("SHELL", &shell)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    (env, output)
}

/// Registers a second live session of `@planner`'s launch, at its epoch, in `zellij:<pane>`:
/// the state a revival leaves, where the later registration is the launch's occupant.
fn register_revived_planner(env: &Env, pane: &str) {
    crate::common::wait::register_agent(
        env,
        "revived-session",
        "launch-session",
        "planner",
        LaunchParams::default(),
    );
    let mut observation =
        AgentLifecycleObservation::new(Some("revived-session".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("planner".to_owned());
    observation.launch_id = Some("launch-session".into());
    observation.pane_id = Some(rimz::ids::PaneId::parse(&format!("zellij:{pane}")).unwrap());
    let workspace = env.resolve_workspace(&env.project_root);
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

/// Two live sessions of one launch in two listed panes: a restart of the session the lookup
/// does not hold in the launch's pane refuses, and neither splits beside nor closes the
/// pane of the session it does hold.
#[test]
fn restart_of_a_session_whose_launch_another_session_holds_refuses() {
    let (env, mut command) = owed_planner_restart_of("@provider-session", false, &listing(&[1, 2]));
    register_revived_planner(&env, "terminal_2");
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains(
            "error: another session of the agent, revived-session, holds its pane \
             zellij:terminal_2; nothing was restarted"
        ),
        "{stderr}"
    );
    let log = mux_log(&env);
    assert!(!log.contains("new-pane"), "{log}");
    assert!(!log.contains("close-pane"), "{log}");
    assert!(!replacement_recorded(&env));
}

/// Antigravity's harness base `agents/antigravity.md`, and one that fails to load.
const AGY_BASE: &str = "description: antigravity base\ntools: [Read]";
const BROKEN_AGY_BASE: &str = "description: antigravity base\ntier: senior";

/// Installs Antigravity's hooks and writes the trusted repository Markdown profile `seat` with
/// `mcps: []`, which carries no prompt onto Antigravity, and Antigravity's home harness base from
/// `base` when given; without one the seat runs on the built-in base.
fn write_seat(env: &Env, base: Option<&str>) {
    env.install_agent_hooks("antigravity");
    crate::common::write_repo_definition(
        env,
        "agents",
        "seat",
        "description: Seat.\nharness: amp\nmcps: []",
        "",
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    if let Some(base) = base {
        crate::common::write_definition(env, "agents", "antigravity", base, "antigravity base.");
    }
}

fn seat_launch() -> LaunchParams {
    LaunchParams {
        profile: Some("~seat".to_owned()),
        ..LaunchParams::default()
    }
}

/// A molt of the `seat` agent onto Antigravity whose `agents/antigravity.md` fails to load is
/// refused before it reserves the swap or opens a pane; on that harness base, or on the built-in
/// one, it succeeds and records the swap.
#[test]
fn molt_onto_antigravity_with_a_broken_base_refuses_before_swap() {
    let molt = |base: Option<&str>| {
        molt_over(
            &[1],
            false,
            seat_launch(),
            &["--harness", "antigravity", "--model", "neon"],
            |env| {
                write_seat(env, base);
            },
        )
    };
    let (env, output) = molt(Some(BROKEN_AGY_BASE));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stderr.contains(
            "agents/antigravity.md: sets `tier:`, but a harness base runs on its own kind"
        ),
        "{stderr}"
    );
    let log = mux_log(&env);
    assert!(!log.contains("new-pane"), "{log}");
    assert!(!replacement_recorded(&env));

    for base in [Some(AGY_BASE), None] {
        let (env, output) = molt(base);
        assert!(output.status.success(), "{base:?}: {output:?}");
        assert!(replacement_recorded(&env), "{base:?}");
    }
}

/// `agents restart @planner --no-continue` of an Antigravity seat molted from the profile
/// `seat`, its conversation present when `resumed`, in a room listing its pane alone.
fn agy_seat_restart(env: &Env, resumed: bool) -> std::process::Output {
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let transcript = env.home_root.join("planner.jsonl");
    if resumed {
        std::fs::write(&transcript, "{}\n").unwrap();
    }
    let launch = LaunchParams {
        record: Some(Box::new(rimz::agents::LaunchRecord {
            agent: Some("antigravity".into()),
            ..Default::default()
        })),
        ..seat_launch()
    };
    crate::common::wait::register_seat(env, "antigravity", launch, "terminal_1", &transcript);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = listing(&[1]).replace("claude", "agy");
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(&panes).unwrap(),
    );
    let shim = write_env_dump_shim(env, "agy");
    let shell = write_fake_login_shell(env, "swap-shell", &[]);
    env.rimz()
        .args([
            "--mux",
            "zellij",
            "agents",
            "restart",
            "@planner",
            "--no-continue",
        ])
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&shim))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap()
}

/// A restart of an Antigravity seat whose profile `seat` no longer resolves
/// degrades to bare Antigravity (matching a broken Markdown definition) rather than failing the
/// restart, whether fresh or resuming a conversation.
#[test]
fn restart_of_antigravity_whose_profile_is_gone_degrades_to_bare() {
    let env = Env::new();
    env.install_agent_hooks("antigravity");
    let output = agy_seat_restart(&env, false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stderr.contains(
            "rimz: profile `seat` no longer resolves (profile `seat` references unknown \
             base `seat`); launching as bare antigravity"
        ),
        "{stderr}"
    );
    assert!(replacement_recorded(&env));

    let env = Env::new();
    env.install_agent_hooks("antigravity");
    let output = agy_seat_restart(&env, true);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("(resumed session provider-session)"),
        "{output:?}"
    );
}

#[test]
fn molt_reroute_hook_trust_fix_advises_refused_kind() {
    let launch = LaunchParams {
        profile: Some("worker".to_owned()),
        ..LaunchParams::default()
    };
    let (env, output) = molt_over(
        &[1],
        false,
        launch,
        &["--harness", "codex", "--model", "gpt-5.4"],
        |env| {
            env.install_agent_hooks("codex");
            crate::common::trust_codex_project(env, &env.project_root);
            crate::common::write_definition(
                env,
                "agents",
                "claude",
                "description: Claude base\nharness: claude",
                "Base instructions for claude.",
            );
            crate::common::write_definition(
                env,
                "agents",
                "worker",
                "description: Worker\nharness: claude\ntools: []",
                "",
            );
        },
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    for expected in [
        "agent-started launch refused",
        "codex account `default` has untrusted RimZ hooks",
        "ask the user to run `rimz agents codex` once",
        "choose \"Trust all and continue\"",
    ] {
        assert!(
            stderr.contains(expected),
            "missing {expected:?} in:\n{stderr}"
        );
    }
    assert!(
        !stderr.contains("rimz agents worker"),
        "unexpected worker advice in:\n{stderr}"
    );
    assert!(!mux_log(&env).contains("new-pane"), "{}", mux_log(&env));
    assert!(!replacement_recorded(&env));
}

#[test]
fn team_seat_molt_hook_trust_fix_works_from_live_team_lane() {
    if crate::common::git::git_missing() {
        return;
    }
    #[derive(Clone, Copy)]
    enum TeamDef {
        Markdown,
        RepoMarkdown,
    }
    for (label, def, account, expected_fix) in [
        (
            "markdown team seat default",
            TeamDef::Markdown,
            None,
            "rimz agents codex",
        ),
        (
            "markdown team seat named account",
            TeamDef::Markdown,
            Some("work"),
            "rimz agents codex --account work",
        ),
        (
            "repo markdown team seat default",
            TeamDef::RepoMarkdown,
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
        env.install_agent_hooks("codex");
        let default_config = env.agent_config_path("codex");
        crate::common::trust_codex_projects_at(&default_config, &[&env.project_root, &cwd]);

        let mut config = "[agents]\nisolation = 'host'\n".to_owned();
        let target_config = if let Some(name) = account {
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
                    "worker",
                    "description: Worker\nharness: codex\nmode: ask\ntools: []",
                    "Work.",
                );
                crate::common::write_definition(
                    &env,
                    "teams",
                    "forge",
                    "description: Forge\nleader: worker\nlayout: worker\nstages: [Build]\nroles:\n  - {profile: worker, owns: [Build]}",
                    "Work.",
                );
            }
            TeamDef::RepoMarkdown => {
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
                    "description: Forge\nleader: worker\nlayout: worker\nstages: [Build]\nroles:\n  - {profile: worker, owns: [Build]}",
                    "Work.",
                );
                env.rimz().args(["trust", "grant"]).assert().success();
            }
        }

        let workspace = env.resolve_workspace(&env.project_root);
        let store = env.store();
        store.record_workspace(&workspace).unwrap();
        let launch = LaunchParams {
            team: Some("forge".into()),
            role: Some("worker".into()),
            profile: Some(match def {
                TeamDef::Markdown => "forge.worker".into(),
                TeamDef::RepoMarkdown => "~forge.worker".into(),
            }),
            lane: Some(crate::common::wait::stamped_lane(&env, &cwd, lane.as_str())),
            login: account.map(|name| name.parse().unwrap()),
            mode: Some(rimz::agents::PermissionMode::Auto),
            isolation: Some(rimz::config::Isolation::Host),
            ..LaunchParams::default()
        };
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("codex"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "provider-session".into(),
                    launch_id: Some("launch-session".into()),
                    agent_name: "worker".into(),
                    agent_name_explicit: true,
                    launch: launch.clone(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(cwd.display().to_string()),
                    worktree_branch: Some("forge".into()),
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut obs = AgentLifecycleObservation::new(
            Some("provider-session".into()),
            LifecycleSignal::Registered,
        );
        obs.agent_name = Some("worker".into());
        obs.launch_id = Some("launch-session".into());
        obs.launch = launch;
        obs.pane_id = Some(rimz::ids::PaneId::from_parts(
            rimz::ids::MuxName::Zellij,
            "terminal_1",
        ));
        obs.worktree_path = Some(cwd.display().to_string());
        obs.worktree_branch = Some("forge".into());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "codex",
                "SessionStart",
                &obs,
            ))
            .unwrap();
        assert_eq!(
            rimz::address::channel_team(&store.snapshot_cached().unwrap().agents, &lane),
            Some("forge"),
            "{label}: live molting seat must pin the worktree lane to team `forge`"
        );

        let shim = write_env_dump_shim(&env, "codex");
        let shell = write_fake_login_shell(&env, "molt-shell", &[]);
        let panes = listing(&[1]).replace("claude", "codex");
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &workspace.session_name,
            serde_json::from_str(&panes).unwrap(),
        );
        let log = env.home_root.join("mux.log");
        let account_label = account.unwrap_or("default");

        // 1. Same-kind molt on the team seat refuses with a bare-kind fix.
        let refused = env
            .rimz()
            .args(["--mux", "zellij", "agents", "molt", "continue the work"])
            .current_dir(&cwd)
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_ID", "provider-session")
            .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
            .env("PATH", path_with_front(&shim))
            .env("SHELL", &shell)
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let refused_stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success(),
            "{label}: molt unexpectedly succeeded:\n{refused_stderr}"
        );
        assert!(
            refused_stderr.contains(&format!(
                "agent-started launch refused: codex account `{account_label}` has untrusted RimZ hooks, and only the user can trust them."
            )),
            "{label} stderr:\n{refused_stderr}"
        );
        assert!(!mux_log(&env).contains("new-pane"), "{}", mux_log(&env));
        assert!(!replacement_recorded(&env));

        // 2. Running the printed fix from the team's live worktree lane must succeed.
        let printed = crate::common::extract_hook_trust_fix(&refused_stderr);
        let mut fix_args: Vec<&str> = printed
            .strip_prefix("rimz agents ")
            .unwrap_or_else(|| panic!("{label}: expected `rimz agents ...` fix, got `{printed}`"))
            .split_whitespace()
            .collect();
        fix_args.extend(["--bg", "--new-pane"]);
        let watched = env
            .rimz()
            .args(["--mux", "zellij", "agents"])
            .args(&fix_args)
            .current_dir(&cwd)
            .env("PATH", path_with_front(&shim))
            .env("SHELL", &shell)
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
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
            watched_stderr.contains(&format!(
                "rimz: codex account `{account_label}` has untrusted RimZ hooks. Codex will ask you to trust them in the new pane: choose \"Trust all and continue\", or RimZ cannot track this agent."
            )),
            "{label} watched stderr:\n{watched_stderr}"
        );
        assert!(
            !watched_stderr.contains("launch refused"),
            "{label} watched stderr:\n{watched_stderr}"
        );
        assert!(mux_log(&env).contains("new-pane"), "{}", mux_log(&env));

        // 3. Once that account's hooks are trusted, the seat's molt succeeds.
        let _ = std::fs::remove_file(&log);
        rimz::agents::trust_hook_config_for_test(&target_config, &[]).unwrap();
        let molted = env
            .rimz()
            .args(["--mux", "zellij", "agents", "molt", "continue the work"])
            .current_dir(&cwd)
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_ID", "provider-session")
            .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
            .env("PATH", path_with_front(&shim))
            .env("SHELL", &shell)
            .env("ZELLIJ_PANE_ID", "1")
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .bounded_output()
            .unwrap();
        let molted_stderr = String::from_utf8_lossy(&molted.stderr);
        assert!(
            molted.status.success(),
            "{label}: molt after trust failed:\n{molted_stderr}"
        );
        assert!(replacement_recorded(&env), "{label}");
    }
}

#[test]
fn restart_does_not_run_middleware() {
    let (env, mut command) = owed_planner_restart(true, &listing(&[1, 9999]));
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('must not run on restart'); }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "restart must skip middleware:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(replacement_recorded(&env));
}

#[test]
fn restart_fresh_fallback_does_not_run_middleware() {
    let (env, mut command) = owed_planner_restart(false, &listing(&[1, 9999]));
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("deny.js"),
        "export default function () { return reject('must not run on fresh-fallback restart'); }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
    )
    .unwrap();
    let output = command
        .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
        .bounded_output()
        .unwrap();
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "fresh-fallback restart must skip middleware:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        receipt.starts_with("restarted @planner") && receipt.contains(" fresh — "),
        "{receipt}"
    );
    assert!(replacement_recorded(&env));
}

#[cfg(unix)]
#[test]
fn override_molt_keeps_launch_reservation_until_swap_replace_returns() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    env.record(&env.project_root);
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("cap-gpu.js"),
        "export default (req, _ctx, next) => limit(next(req), 'gpu', 1);\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['cap-gpu']\n",
    )
    .unwrap();
    crate::common::trust_claude_project(&env, &env.project_root);
    register_paned_planner(&env, LaunchParams::default(), None);

    let workspace = env.resolve_workspace(&env.project_root);
    let shim = write_env_dump_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "molt-shell", &[]);
    let panes = listing(&[1, 9999]);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(&panes).unwrap(),
    );

    let mut molt = crate::common::wait::agent_wait(&env);
    molt.args([
        "--mux",
        "zellij",
        "agents",
        "molt",
        "continue the work",
        "--model",
        "sonnet",
    ])
    .env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "20000")
    .env("PATH", path_with_front(&shim))
    .env("SHELL", &shell)
    .env("ZELLIJ_PANE_ID", "1")
    .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
    .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
    .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
    .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
    .env(
        "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
        format!("{} [Created 1s ago]\n", workspace.session_name),
    );
    let handle = std::thread::spawn(move || molt.bounded_output().unwrap());

    let deadline = std::time::Instant::now() + crate::common::COMMAND_TIMEOUT;
    let replacement = loop {
        let rows = env.store().audit_rows().unwrap();
        let row = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("launch-session") && row.epoch == 1)
            .cloned();
        if let Some(row) = row
            && mux_log(&env).contains("new-pane")
        {
            break row;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "molt never entered swap::replace wait: log={} rows={rows:#?}",
            mux_log(&env)
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    let reservations_dir = env.rimz_home().join("launch-reservations");
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(&reservations_dir)
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert_eq!(
        files.len(),
        1,
        "launch reservation must stay live while swap::replace is waiting to bind: {files:?}"
    );
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
    assert_eq!(record["seat_id"], replacement.agent_id.as_str());
    assert_eq!(record["labels"], serde_json::json!(["gpu"]));

    let starts_path = env.rimz_home().join("launch-starts/starts.jsonl");
    assert!(
        !starts_path.exists(),
        "launch start record must not exist while swap::replace is waiting to bind"
    );

    let explain = env
        .rimz()
        .args(["agents", "explain", "claude", "--json"])
        .env("PATH", path_with_front(&shim))
        .bounded_output()
        .unwrap();
    assert_eq!(
        explain.status.code(),
        Some(122),
        "concurrent explain during swap::replace must observe limit:gpu hold:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&explain.stdout),
        String::from_utf8_lossy(&explain.stderr),
    );
    let explain_json: serde_json::Value = serde_json::from_slice(&explain.stdout).unwrap();
    assert_eq!(explain_json["middleware"]["result"]["kind"], "hold");
    assert_eq!(explain_json["middleware"]["result"]["key"], "limit:gpu");

    let mut params = LaunchParams {
        epoch: Some(replacement.epoch),
        labels: replacement.labels.clone(),
        ..LaunchParams::default()
    };
    params.model.clone_from(&replacement.model);
    let identity = rimz::store::writer::AgentLaunchIdentity {
        kind: replacement.kind.clone(),
        agent_id: replacement.agent_id.clone(),
        launch_id: replacement.launch_id.clone(),
        name: replacement
            .name
            .clone()
            .unwrap_or_else(|| "planner".to_owned()),
        name_explicit: replacement.name_explicit,
        launch: params,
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

    let output = handle.join().unwrap();
    assert!(
        output.status.success(),
        "override molt must finish cleanly after bind:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let remaining: Vec<std::path::PathBuf> = std::fs::read_dir(&reservations_dir)
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(
        remaining.is_empty(),
        "launch reservation must be released after swap::replace returns: {remaining:?}"
    );
    let starts_raw = std::fs::read_to_string(&starts_path)
        .expect("successful override molt must write launch start record");
    let starts: Vec<serde_json::Value> = starts_raw
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(starts.len(), 1, "expected 1 start record: {starts_raw}");
    assert_eq!(starts[0]["seat_id"], replacement.agent_id.as_str());
    assert_eq!(starts[0]["labels"], serde_json::json!(["gpu"]));

    let fail_env = Env::new();
    fail_env.install_agent_hooks("claude");
    fail_env.record(&fail_env.project_root);
    let fail_mw = fail_env.rimz_home().join("middleware");
    std::fs::create_dir_all(&fail_mw).unwrap();
    std::fs::write(
        fail_mw.join("cap-gpu.js"),
        "export default (req, _ctx, next) => label(next(req), 'gpu');\n",
    )
    .unwrap();
    std::fs::write(
        fail_env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['cap-gpu']\n",
    )
    .unwrap();
    crate::common::trust_claude_project(&fail_env, &fail_env.project_root);
    register_paned_planner(&fail_env, LaunchParams::default(), None);
    let fail_ws = fail_env.resolve_workspace(&fail_env.project_root);
    let fail_shim = write_env_dump_shim(&fail_env, "claude");
    let fail_shell = write_fake_login_shell(&fail_env, "molt-shell", &[]);
    crate::common::room::seed_live_zellij_room(
        &fail_env.runtime_paths(),
        &fail_ws.session_name,
        serde_json::from_str(&panes).unwrap(),
    );
    let failed_molt = crate::common::wait::agent_wait(&fail_env)
        .args([
            "--mux",
            "zellij",
            "agents",
            "molt",
            "continue the work",
            "--model",
            "sonnet",
        ])
        .env("RIMZ_TEST_SWAP_BIND_WAIT_MS", "50")
        .env("PATH", path_with_front(&fail_shim))
        .env("SHELL", &fail_shell)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &fail_ws.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", fail_env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", &panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", fail_ws.session_name),
        )
        .bounded_output()
        .unwrap();
    assert!(
        !failed_molt.status.success(),
        "unbound override molt swap must fail:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&failed_molt.stdout),
        String::from_utf8_lossy(&failed_molt.stderr),
    );
    let fail_remaining: Vec<std::path::PathBuf> =
        std::fs::read_dir(fail_env.rimz_home().join("launch-reservations"))
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
    assert!(
        fail_remaining.is_empty(),
        "failed override molt must drop reservation: {fail_remaining:?}"
    );
    assert!(
        !fail_env
            .rimz_home()
            .join("launch-starts/starts.jsonl")
            .exists(),
        "failed override molt swap must not write a launch start record"
    );
}

#[cfg(unix)]
#[test]
fn override_molt_returns_receipt_and_warns_when_start_append_fails_after_swap() {
    let (env, output) = molt_over(
        &[1],
        false,
        LaunchParams::default(),
        &["--model", "sonnet"],
        |env| {
            let mw_dir = env.rimz_home().join("middleware");
            std::fs::create_dir_all(&mw_dir).unwrap();
            std::fs::write(
                mw_dir.join("cap-gpu.js"),
                "export default (req, _ctx, next) => label(next(req), 'gpu');\n",
            )
            .unwrap();
            std::fs::write(
                env.rimz_home().join("config.toml"),
                "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['cap-gpu']\n",
            )
            .unwrap();
            std::fs::write(env.rimz_home().join("launch-starts"), b"blocker").unwrap();
        },
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let blocked = env.rimz_home().join("launch-starts");
    assert!(
        output.status.success(),
        "override molt must return Ok after swap even when start append fails:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("molted @planner#root into a fresh session beside this one; this session closes when this turn ends"),
        "expected molt receipt on stdout:\nstdout={stdout}\nstderr={stderr}"
    );
    let expected_prefix = format!(
        "warning: the replacement's start may be missing from the start record, so windowed limits may undercount it: writing launch start record: cannot access {}:",
        blocked.display()
    );
    assert!(
        stderr.contains(&expected_prefix),
        "expected warning naming {} on stderr:\nexpected prefix={expected_prefix}\nstderr={stderr}",
        blocked.display()
    );
    assert!(
        std::fs::metadata(&blocked).unwrap().is_file(),
        "blocker file at {} must remain untouched",
        blocked.display()
    );
    assert_eq!(std::fs::read(&blocked).unwrap(), b"blocker");
    let reservations_dir = env.rimz_home().join("launch-reservations");
    assert!(
        reservations_dir.is_dir(),
        "override molt should have written a launch reservation before swap"
    );
    let remaining: Vec<std::path::PathBuf> = std::fs::read_dir(&reservations_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert!(
        remaining.is_empty(),
        "guard drop must unlink launch reservation after failed commit: {remaining:?}"
    );
    let bookings = rimz::store::idle_stop::read(env.store().paths());
    assert_eq!(
        bookings.len(),
        1,
        "replaced session's close must be booked after swap: {bookings:?}"
    );
    let assists = std::fs::read_to_string(env.rimz_home().join("logs/assists.log.jsonl"))
        .expect("molt assist log must be written");
    assert!(
        assists.contains("\"assist\":\"molt\""),
        "expected molt assist record: {assists}"
    );
}
