#![allow(clippy::print_stdout)]

use super::support::*;
use crate::common::git::git_missing;
use rimz::agents::{AgentStatus, LaunchParams};
use rimz::mux::tab_name::TabNameIntent;
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use rimz::store::writer::AgentLifecycleIntent;
#[cfg(target_os = "linux")]
use rimz::testkit::sandbox::{SandboxSpec, sandbox_processes};

/// The scoped park runs one thread the host park does not, the `scoped-binds` bind guard: its
/// 256 KiB stack (16 KiB touched) and a jemalloc arena of its own measured 136 to 172 KiB on
/// a THP `madvise` host, so the scoped wrapper is held to the host budget plus this.
const SCOPED_BIND_GUARD_ALLOWANCE_KIB: u64 = 256;

#[test]
fn parked_wrapper_holds_under_4_mib() {
    parked_wrapper_memory_budget(rimz::config::Isolation::Host);
}

#[test]
fn scoped_parked_wrapper_holds_host_budget_plus_bind_guard() {
    if let Err(error) = rimz::sandbox::preflight(rimz::config::Isolation::Scoped) {
        crate::common::skip(&format!("bubblewrap unusable: {error}"));
        return;
    }
    parked_wrapper_memory_budget(rimz::config::Isolation::Scoped);
}

fn parked_wrapper_memory_budget(isolation: rimz::config::Isolation) {
    if !cfg!(target_os = "linux") {
        crate::common::skip("Linux smaps_rollup not available");
        return;
    }
    require_tmux!();
    if git_missing() {
        return;
    }
    let budget_mib = std::env::var("RIMZ_TEST_PARK_BUDGET_MIB")
        .map_or(crate::common::WRAPPER_BUDGET_MIB, |value| {
            value.parse::<u64>().expect("park budget in MiB")
        });
    let budget_kib = budget_mib * 1024
        + if isolation.is_scoped() {
            SCOPED_BIND_GUARD_ALLOWANCE_KIB
        } else {
            0
        };
    let mut figures = Vec::new();
    for subagent in [false, true] {
        let env = Env::new();
        init_repo(&env.project_root);
        env.record(&env.project_root);
        env.rimz()
            .args(["worktree", "new", "park-budget"])
            .assert_success_within_timeout("create budget worktree");
        let worktree = env.home_root.join("project-worktrees/park-budget");
        env.install_agent_hooks("claude");
        let workspace = env.resolve_workspace(&env.project_root);
        let server = TmuxServer::in_runtime_root(&env.runtime_root);
        server
            .backend
            .ensure_session(&session_opts(
                &workspace.session_name,
                workspace.workspace_id.clone(),
                &workspace.project_root,
                &workspace.worktree_root,
                Some((160, 40)),
            ))
            .expect("ensure budget room");
        let parent_pane = PaneId::from_parts(
            MuxName::Tmux,
            server.display(&workspace.session_name, "#{pane_id}"),
        );
        let agent_bin = write_sleeping_agent_shim(&env, "claude");
        trust_claude_shim_path(&env, &agent_bin);
        let ready = env.home_root.join("budget-ready");
        let probes = env.home_root.join("budget-probes");
        let duties = env.home_root.join("budget-duties");
        let mut command =
            tmux_agent_exec_command(&env, &agent_bin, &ready, "budget-provider", &worktree);
        let request_index = command
            .iter()
            .position(|arg| arg == "--request-file")
            .expect("request flag")
            + 1;
        let mut request = rimz::harness::launch::decode_exec_envelope(
            "claude",
            Some(&worktree),
            &std::fs::read_to_string(&command[request_index]).unwrap(),
        )
        .expect("budget request")
        .request()
        .clone();
        request.isolation_default = Some(isolation);
        request.close_pane_on_exit = false;
        if subagent {
            let store = env.store();
            let kind = AgentKind::new_unchecked("claude");
            let ancestry = LaunchParams {
                parent_agent_kind: Some(kind.clone()),
                parent_agent_id: Some("launch_budget_parent".into()),
                launch_depth: Some(1),
                ..Default::default()
            };
            for (id, name, pane, launch) in [
                (
                    "launch_budget_parent",
                    "budget-parent",
                    Some(parent_pane.clone()),
                    LaunchParams::default(),
                ),
                (
                    "launch_budget_child",
                    "budget-child",
                    None,
                    ancestry.clone(),
                ),
            ] {
                store
                    .append_event(&EventEnvelope::agent_launched(
                        workspace.workspace_id.clone(),
                        &workspace.session_name,
                        &kind,
                        AgentLaunchPayload {
                            system_prompt_digest: None,
                            agent_id: id.into(),
                            launch_id: Some(id.into()),
                            agent_name: name.into(),
                            agent_name_explicit: false,
                            launch: launch.clone(),
                            state: AgentLaunchState::Bound,
                            run_id: None,
                            pane_id: pane.clone(),
                            runtime_owner: None,
                            worktree_path: Some(env.project_root.display().to_string()),
                            worktree_branch: None,
                            prompt: None,
                            description: None,
                        },
                    ))
                    .expect("seed budget launch");
                let mut observation =
                    AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
                observation.launch = launch;
                observation.pane_id = pane;
                store
                    .append_agent_lifecycle(AgentLifecycleIntent {
                        session_name: &workspace.session_name,
                        agent_kind: kind.clone(),
                        event_name: "budget",
                        observation: &observation,
                        spawned_subagents: &[],
                    })
                    .expect("register budget launch");
            }
            let mut record = rimz::store::run::RunRecord::new(
                workspace.workspace_id.clone(),
                kind,
                rimz::agents::PermissionMode::Auto,
                "budget".into(),
                env.project_root.clone(),
            );
            record.subagent = true;
            rimz::harness::run::create(store.paths(), &record).expect("create budget run");
            request.action = rimz::harness::launch::ExecAction::Launch {
                prompt: Some("budget".into()),
                extra_args: Vec::new(),
            };
            request.run_id = Some(record.run_id);
            request.subagent = true;
            request.identity.launch_id = Some("launch_budget_child".into());
            request.identity.name = Some("budget-child".into());
            request.identity.params = ancestry;
        }
        let exec =
            rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
                .expect("encode budget request");
        command[request_index] = exec.last().expect("request file").clone();
        command.splice(
            1..1,
            [
                format!("RIMZ_BIN={}", env.rimz_bin().display()),
                "RIMZ_TEST_SUBAGENT_PARENT_PROBE_INTERVAL_MS=1000".into(),
                format!("RIMZ_TEST_PARENT_PROBE_MARKER={}", probes.display()),
                format!("RIMZ_TEST_SUPERVISE_DUTY_MARKER={}", duties.display()),
            ],
        );
        let (_stub_dir, stub) = sidebar_command_stub();
        server.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
        server
            .backend
            .open_tab(&TabOptions {
                env: Default::default(),
                title: "#park-budget".into(),
                panes: LayoutPanes {
                    columns: vec![tiled_column(vec![PaneCmd {
                        argv: command,
                        name: None,
                    }])],
                    focused_pane: 0,
                },
                focus: false,
                after: None,
                sidebar: SidebarPaneOptions {
                    runtime: env.runtime_paths(),
                    workspace_id: workspace.workspace_id.clone(),
                    project_root: workspace.project_root.clone(),
                    cwd: env.project_root.clone(),
                    ..sidebar_opts(
                        server._tempdir.path(),
                        &workspace.session_name,
                        stub,
                        Some(160),
                    )
                },
            })
            .expect("open parked budget provider");
        let pane = list_session_panes(&server, &workspace.session_name)
            .into_iter()
            .find(|pane| pane.pane_id != parent_pane)
            .expect("budget provider pane");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "budget provider did not start: {}",
                server.stdout(&["capture-pane", "-p", "-t", pane.pane_id.raw(),])
            );
            thread::sleep(Duration::from_millis(25));
        }
        let pane_pid: u32 = server
            .display(pane.pane_id.raw(), "#{pane_pid}")
            .parse()
            .expect("pane pid");
        let deadline = Instant::now() + Duration::from_secs(15);
        let wrapper = loop {
            let mut descendants = vec![pane_pid];
            let mut wrapper = None;
            while let Some(pid) = descendants.pop() {
                if rimz::proc::argv(pid)
                    .is_some_and(|argv| argv.iter().any(|arg| arg == "--supervise"))
                {
                    wrapper = Some(pid);
                    break;
                }
                descendants.extend(rimz::proc::children(pid));
            }
            if let Some(wrapper) = wrapper {
                break wrapper;
            }
            assert!(
                Instant::now() < deadline,
                "wrapper never entered thin image"
            );
            thread::sleep(Duration::from_millis(25));
        };
        if subagent || isolation.is_scoped() {
            let argv = rimz::proc::argv(wrapper).expect("parked argv");
            let state_index = argv.iter().position(|arg| arg == "--supervise").unwrap() + 1;
            let state: serde_json::Value = serde_json::from_reader(
                std::fs::File::open(&argv[state_index]).expect("park state"),
            )
            .expect("park document");
            assert_eq!(!state["watchdog"].is_null(), subagent, "{state}");
            assert_eq!(
                !state["bind_guard"].is_null(),
                isolation.is_scoped(),
                "scoped park must inherit its guard: {state}"
            );
        }
        thread::sleep(Duration::from_secs(5));
        if subagent {
            let deadline = Instant::now() + Duration::from_secs(15);
            while std::fs::read_to_string(&probes).map_or(0, |text| text.lines().count()) < 2 {
                assert!(
                    Instant::now() < deadline,
                    "watchdog must complete at least two real probes"
                );
                thread::sleep(Duration::from_millis(25));
            }
            let store = env.store();
            let mut cache: serde_json::Value = serde_json::from_reader(
                std::fs::File::open(store.paths().rollup_cache().unwrap()).expect("rollup cache"),
            )
            .expect("rollup document");
            cache.as_object_mut().expect("rollup object").insert(
                "budget_padding".into(),
                serde_json::json!("x".repeat(21 * 1024 * 1024)),
            );
            rimz::disk::atomic::write_temp_then_rename_cache_compact(
                &store.paths().rollup_cache().unwrap(),
                &cache,
            )
            .expect("large ignored rollup payload");
            let baseline = std::fs::read_to_string(&probes)
                .expect("completed probes")
                .lines()
                .count();
            let deadline = Instant::now() + Duration::from_secs(60);
            while std::fs::read_to_string(&probes).map_or(0, |text| text.lines().count())
                < baseline + 3
            {
                assert!(
                    Instant::now() < deadline,
                    "watchdog must complete three probes after the large rollup publish"
                );
                thread::sleep(Duration::from_millis(25));
            }
        }
        assert!(
            !duties.exists(),
            "quiet park must spawn no store-owning duty"
        );
        let label = if subagent {
            "parked wrapper watchdog"
        } else {
            "parked wrapper plain"
        };
        figures.push(crate::common::measure_wrapper_memory(
            label, wrapper, budget_kib,
        ));
    }
    for memory in &figures {
        memory.assert_within(budget_kib);
    }
}

fn write_sleeping_agent_shim(env: &Env, agent: &str) -> PathBuf {
    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let path = dir.join(agent);
    std::fs::write(
        &path,
        "#!/bin/bash\n\
         case \"${1:-}\" in\n\
           --version) printf '%s 0.163.0\\n' \"${0##*/}\"; exit 0;;\n\
           auth|login) exit 1;;\n\
         esac\n\
         printf ready > \"$RIMZ_TEST_AGENT_READY\"\n\
         exec -a \"${0##*/}\" sleep 300\n",
    )
    .expect("write agent shim");
    chmod_executable(&path);
    dir
}

fn trust_claude_shim_path(env: &Env, agent_bin: &Path) {
    let config = toml::to_string(&serde_json::json!({
        "agents": [{
            "name": "claude",
            "env": { "PATH": path_with_front(agent_bin) },
        }],
    }))
    .expect("serialize trusted shim PATH");
    env.write_config(&env.project_root, &config);
    env.rimz()
        .args(["trust", "grant"])
        .assert_success_within_timeout("trust fixture provider PATH after shell startup");
}

#[test]
fn exec_wrapper_publishes_kind_on_its_own_pane() {
    assert_exec_wrapper_kind_publication(false);
}

#[test]
fn exec_wrapper_continues_when_kind_publication_hangs() {
    assert_exec_wrapper_kind_publication(true);
}

/// With `hang_write`, the kind write never returns: the provider still starts
/// inside the 10 s path wait, which tmux's 30 s default deadline would miss.
fn assert_exec_wrapper_kind_publication(hang_write: bool) {
    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .unwrap();
    let parent = PaneId::from_parts(
        MuxName::Tmux,
        server.display(&workspace.session_name, "#{pane_id}"),
    );
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let attempt = agent_bin.join("kind-write");
    if hang_write {
        let real_tmux = which::which("tmux").unwrap();
        let sleep = which::which("sleep").unwrap();
        crate::common::write_path_shim(
            &agent_bin,
            "tmux",
            &format!(
                "for kind_arg do\n\
                   if [ \"$kind_arg\" = @rimz_kind ]; then\n\
                     printf '%s\\n' \"$@\" > {}\nexec {} 347\nfi\ndone\nexec {} \"$@\"",
                shlex::try_quote(attempt.to_str().unwrap()).unwrap(),
                shlex::try_quote(sleep.to_str().unwrap()).unwrap(),
                shlex::try_quote(real_tmux.to_str().unwrap()).unwrap(),
            ),
        );
    }
    trust_claude_shim_path(&env, &agent_bin);
    let ready = env.home_root.join("kind-ready");
    let command = tmux_resume_command(&env, &agent_bin, &ready, "claude", "kind-provider");
    let pane = server
        .backend
        .split_pane(SplitPaneOptions {
            target: SplitTarget::Pane(parent.clone()),
            cwd: Some(env.project_root.display().to_string()),
            command: Some(command),
            ..Default::default()
        })
        .unwrap()
        .expect("tmux returns the new pane");
    wait_for_path(&ready, "provider did not start after kind publication");
    if hang_write {
        let attempt = std::fs::read_to_string(&attempt).unwrap_or_default();
        assert!(
            attempt.contains(&format!("\n-t\n{}\n@rimz_kind\nclaude\n", pane.raw())),
            "wrapper did not attempt kind publication on its own pane: {attempt}",
        );
    }
    assert_eq!(
        server.display(pane.raw(), "#{@rimz_kind}"),
        if hang_write { "" } else { "claude" },
    );
    assert_eq!(server.display(parent.raw(), "#{@rimz_kind}"), "");
}

#[test]
fn in_place_profile_launch_names_the_tab_instead_of_the_wrapper() {
    require_tmux!();
    for isolation in ["host", "scoped"] {
        if isolation == "scoped"
            && let Err(err) = rimz::sandbox::preflight(rimz::config::Isolation::Scoped)
        {
            crate::common::skip(&format!("bubblewrap unusable: {err}"));
            continue;
        }
        let env = Env::new();
        std::fs::write(env.home_root.join(".zshrc"), "").expect("disable zsh first-run menu");
        env.install_agent_hooks("claude");
        let config_dir = env.rimz_home();
        std::fs::create_dir_all(&config_dir).expect("config directory");
        std::fs::write(
            config_dir.join("config.toml"),
            format!("[agents]\nisolation = {isolation:?}\n"),
        )
        .expect("profile config");
        crate::common::write_definition(
            &env,
            "agents",
            "opus",
            "description: Opus\nharness: claude\ntools: []",
            "",
        );
        let agent_bin = write_sleeping_agent_shim(&env, "claude");
        trust_claude_shim_path(&env, &agent_bin);
        let ready = env.home_root.join("agent-ready");
        let workspace = env.resolve_workspace(&env.project_root);
        let server = TmuxServer::in_runtime_root(&env.runtime_root);
        env.rimz()
            .env("PATH", path_with_front(&agent_bin))
            .env("SHELL", "/definitely/not/a/shell")
            .env("RIMZ_TEST_AGENT_READY", &ready)
            .args(["--mux", "tmux", "start", "--no-attach"])
            .assert_success_within_timeout("start profile launch room");
        let anchor = PaneId::from_parts(
            MuxName::Tmux,
            server.display(&workspace.session_name, "#{pane_id}"),
        );
        server
            .backend
            .rename_tab(
                &workspace.session_name,
                &anchor,
                "shell ?",
                TabNameIntent::Status {
                    observed: server.display(anchor.raw(), "#{window_name}"),
                },
            )
            .expect("pending status rename");
        // Write the launch command to a script so the typed line stays short
        // even on a host whose PATH + passwd shell would overflow a canonical
        // tty line buffer.
        let launch_script = env.home_root.join("launch.sh");
        let launch_path = format!("PATH={}", path_with_front(&agent_bin));
        let launch_body = shlex::try_join([
            "exec",
            "/usr/bin/env",
            launch_path.as_str(),
            "SHELL=/definitely/not/a/shell",
            env.rimz_bin().to_str().expect("binary path"),
            "--mux",
            "tmux",
            "agents",
            "opus",
            "--name",
            "brave-fox",
        ])
        .expect("quoted launch");
        std::fs::write(&launch_script, format!("#!/bin/sh\n{launch_body}\n"))
            .expect("write launch script");
        let launch = shlex::try_join(["/bin/sh", launch_script.to_str().expect("script path")])
            .expect("quoted launch script");
        server
            .backend
            .send_keys(&anchor, ANY_SESSION, &launch)
            .expect("type profile launch");
        server
            .backend
            .send_key(&anchor, ANY_SESSION, NamedKey::Enter)
            .expect("launch profile");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "{isolation} profile did not start: {:?}",
                server
                    .backend
                    .capture_pane(&anchor, ANY_SESSION, Some(30), false)
                    .map(|capture| capture.raw_text),
            );
            thread::sleep(Duration::from_millis(50));
        }

        let title = "opus";
        assert_eq!(server.display(anchor.raw(), "#{window_name}"), title);
        assert_eq!(
            server.display(anchor.raw(), "#{@rimz_title}"),
            "opus (@brave-fox)"
        );
        assert_eq!(server.display(anchor.raw(), "#{automatic-rename}"), "0");
        assert_eq!(
            server.display(anchor.raw(), "#{pane_current_command}"),
            "rimz"
        );
        server
            .backend
            .rename_tab(
                &workspace.session_name,
                &anchor,
                &format!("{title} ?"),
                TabNameIntent::Status {
                    observed: title.to_owned(),
                },
            )
            .expect("agent status");
        server
            .backend
            .rename_tab(
                &workspace.session_name,
                &anchor,
                title,
                TabNameIntent::Rest {
                    observed: format!("{title} ?"),
                },
            )
            .expect("idle agent");
        assert_eq!(server.display(anchor.raw(), "#{window_name}"), title);
        assert_eq!(server.display(anchor.raw(), "#{automatic-rename}"), "0");
    }
}

#[test]
fn producer_releases_profile_tab_after_agent_exit() {
    require_tmux!();
    assert_producer_releases_profile_tab(1);
}

#[test]
fn producer_keeps_profile_tab_until_both_agents_exit() {
    require_tmux!();
    assert_producer_releases_profile_tab(2);
}

fn tab_naming_env() -> (Env, PathBuf, PathBuf) {
    let env = Env::new();
    env.install_agent_hooks("claude");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("config directory");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nisolation = \"host\"\n",
    )
    .expect("profile config");
    crate::common::write_definition(
        &env,
        "agents",
        "opus",
        "description: Opus\nharness: claude\ntools: []",
        "",
    );
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    trust_claude_shim_path(&env, &agent_bin);
    let ready = env.home_root.join("tab-name-ready");
    std::fs::create_dir(&ready).expect("readiness directory");
    std::fs::write(
        agent_bin.join("claude"),
        "#!/bin/bash\nset -e\n\
         case \"${1:-}\" in\n\
           --version) printf 'claude 0.0.0\\n'; exit 0;;\n\
           auth) exit 1;;\n\
         esac\n\
         printf '{\"hook_event_name\":\"SessionStart\",\"session_id\":\"tab-name-%s\"}\\n' \"$$\" | \
         RIMZ_AGENT_PID=$$ \"$RIMZ_TEST_RIMZ_BIN\" hooks feed --source claude >/dev/null\n\
         printf '%s' \"$$\" > \"$RIMZ_TEST_AGENT_READY/$TMUX_PANE\"\n\
         exec -a claude sleep 300\n",
    )
    .expect("write registered sleeping agent");
    for args in [vec!["--version"], vec!["auth", "status"]] {
        env.rimz_at(&agent_bin.join("claude"))
            .env("RIMZ_TEST_AGENT_READY", &ready)
            .env("RIMZ_TEST_RIMZ_BIN", env.rimz_bin())
            .env("TMUX_PANE", "%0")
            .args(args)
            .bounded_output()
            .expect("informational probe finishes without launching an agent");
        assert_eq!(
            std::fs::read_dir(&ready)
                .expect("readiness directory")
                .count(),
            0
        );
    }
    (env, agent_bin, ready)
}

struct TabNamingRoom {
    env: Env,
    server: TmuxServer,
    _client: AttachedTmuxClient,
    agent_bin: PathBuf,
    ready: PathBuf,
    session: String,
}

impl TabNamingRoom {
    fn new() -> Self {
        let (env, agent_bin, ready) = tab_naming_env();
        crate::common::write_definition(
            &env,
            "agents",
            "brainstormer",
            "description: Brainstormer\nharness: claude\ntools: []",
            "",
        );
        let session = env.resolve_workspace(&env.project_root).session_name;
        let server = TmuxServer::in_runtime_root(&env.runtime_root);
        env.rimz()
            .env("LC_ALL", "C")
            .env_remove("LANG")
            .env_remove("LC_CTYPE")
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_TEST_AGENT_READY", &ready)
            .env("RIMZ_TEST_RIMZ_BIN", env.rimz_bin())
            .args(["--mux", "tmux", "start", "--no-attach"])
            .assert_success_within_timeout("start real sidebar producer");
        let client = AttachedTmuxClient::attach(&server.socket, &session, 160, 40);
        Self {
            env,
            server,
            _client: client,
            agent_bin,
            ready,
            session,
        }
    }

    fn launch(&self, profile: &str, target: Option<&PaneId>) -> (PaneId, String) {
        let existing = std::fs::read_dir(&self.ready)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        let mut command = self.env.rimz();
        command
            .env("LC_ALL", "C")
            .env_remove("LANG")
            .env_remove("LC_CTYPE")
            .env("PATH", path_with_front(&self.agent_bin))
            .env("RIMZ_TEST_AGENT_READY", &self.ready)
            .env("RIMZ_TEST_RIMZ_BIN", self.env.rimz_bin())
            .args(["--mux", "tmux", "agents", profile]);
        if let Some(target) = target {
            command
                .env("TMUX_PANE", target.raw())
                .args(["--bg", "check tab naming"]);
        } else {
            command.arg("--new-tab");
        }
        command.assert_success_within_timeout("launch tab naming agent");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            for entry in std::fs::read_dir(&self.ready).unwrap().map(Result::unwrap) {
                if existing.contains(&entry.file_name()) {
                    continue;
                }
                let pid = std::fs::read_to_string(entry.path()).unwrap();
                if !pid.is_empty() {
                    return (
                        PaneId::from_parts(MuxName::Tmux, entry.file_name().to_string_lossy()),
                        pid,
                    );
                }
            }
            assert!(Instant::now() < deadline, "agent did not start");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn wait_name(&self, anchor: &PaneId, expected: &str, after_ms: u64) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let frame = rimz::sidebar::cache::read_snapshot_cache(
                &self.env.runtime_paths().pane_frame_path(),
                &self.session,
            );
            if let Some(frame) = frame.as_ref()
                && frame.observed_at_ms > after_ms
                && frame.tabs.iter().any(|tab| {
                    tab.name.as_deref() == Some(expected)
                        && tab.panes.iter().any(|pane| pane.pane_id == *anchor)
                })
                && self.server.display(anchor.raw(), "#{window_name}") == expected
            {
                return frame.observed_at_ms;
            }
            assert!(
                Instant::now() < deadline,
                "producer did not observe {expected:?}: {frame:?}; actual name: {}",
                self.server.display(anchor.raw(), "#{window_name}")
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn end(&self, pid: &str) {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid.parse().unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
        wait_for_agent_end_observation(&self.env, &format!("tab-name-{pid}"));
    }
}

#[test]
fn producer_leaves_an_automatic_window_alone() {
    require_tmux!();
    let room = TabNamingRoom::new();
    let raw = room.server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &room.session,
        "-c",
        room.env.project_root.to_str().unwrap(),
        "sleep",
        "300",
    ]);
    let anchor = PaneId::from_parts(MuxName::Tmux, raw.trim());
    room.server
        .output(&["select-pane", "-t", anchor.raw(), "-T", "sleep"]);
    room.server.output(&[
        "set-option",
        "-w",
        "-t",
        anchor.raw(),
        "automatic-rename",
        "on",
    ]);
    let first = room.wait_name(&anchor, "sleep", 0);
    room.wait_name(&anchor, "sleep", first);
    assert_eq!(room.server.display(anchor.raw(), "#{@rimz_tab_base}"), "");
    assert_eq!(
        room.server.display(anchor.raw(), "#{automatic-rename}"),
        "1"
    );
    assert_eq!(
        room.server.stdout(&[
            "show-options",
            "-wqv",
            "-t",
            anchor.raw(),
            "automatic-rename"
        ]),
        "on",
        "the producer must not unset even the window-local automatic policy"
    );
}

#[test]
fn producer_holds_the_founder_name_then_follows_the_peer() {
    require_tmux!();
    let room = TabNamingRoom::new();
    let (founder, founder_pid) = room.launch("opus", None);
    let (peer, peer_pid) = room.launch("brainstormer", Some(&founder));
    assert_eq!(
        room.server.display(founder.raw(), "#{window_id}"),
        room.server.display(peer.raw(), "#{window_id}")
    );
    let first = room.wait_name(&peer, "opus", 0);
    room.wait_name(&peer, "opus", first);
    assert_eq!(
        room.server.display(founder.raw(), "#{@rimz_tab_founders}"),
        founder.raw()
    );
    room.end(&founder_pid);
    room.wait_name(&peer, "brainstormer", first);
    assert_eq!(
        room.server.display(peer.raw(), "#{@rimz_tab_base}"),
        "brainstormer"
    );
    room.end(&peer_pid);
    room.wait_name(&peer, "sh", first);
    for pane in [&founder, &peer] {
        assert_eq!(room.server.display(pane.raw(), "#{@rimz_title}"), "");
    }
    assert_eq!(room.server.display(peer.raw(), "#{@rimz_tab_base}"), "");
    assert_eq!(room.server.display(peer.raw(), "#{automatic-rename}"), "1");
}

#[test]
fn producer_clears_a_stale_status_suffix_under_the_c_locale() {
    require_tmux!();
    let room = TabNamingRoom::new();
    let raw = room.server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &room.session,
        "-n",
        "my tab",
        "sh",
    ]);
    let anchor = PaneId::from_parts(MuxName::Tmux, raw.trim());
    room.server
        .tmux(&["rename-window", "-t", anchor.raw(), "my tab ⢿"]);
    room.wait_name(&anchor, "my tab", 0);
}

#[test]
fn producer_keeps_a_user_name_over_an_agent() {
    require_tmux!();
    let room = TabNamingRoom::new();
    let raw = room.server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &room.session,
        "-n",
        "my tab",
        "sh",
    ]);
    let anchor = PaneId::from_parts(MuxName::Tmux, raw.trim());
    let (peer, pid) = room.launch("brainstormer", Some(&anchor));
    let first = room.wait_name(&peer, "my tab", 0);
    room.wait_name(&peer, "my tab", first);
    assert_eq!(room.server.display(peer.raw(), "#{@rimz_tab_base}"), "");
    room.end(&pid);
    room.wait_name(&peer, "my tab", first);
}

fn assert_producer_releases_profile_tab(count: usize) {
    let (env, agent_bin, ready) = tab_naming_env();
    let workspace = env.resolve_workspace(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    env.rimz()
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_TEST_AGENT_READY", &ready)
        .env("RIMZ_TEST_RIMZ_BIN", env.rimz_bin())
        .args(["--mux", "tmux", "start", "--no-attach"])
        .assert_success_within_timeout("start real sidebar producer");
    let _client = AttachedTmuxClient::attach(&server.socket, &workspace.session_name, 160, 40);
    let layout = if count == 1 { "opus" } else { "opus,opus" };
    env.rimz()
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_TEST_AGENT_READY", &ready)
        .env("RIMZ_TEST_RIMZ_BIN", env.rimz_bin())
        .args(["--mux", "tmux", "agents", layout, "--new-tab"])
        .assert_success_within_timeout("launch profile tab");
    let deadline = Instant::now() + Duration::from_secs(15);
    let agents = loop {
        let agents = std::fs::read_dir(&ready)
            .expect("read ready agents")
            .map(|entry| {
                let entry = entry.expect("ready agent");
                let pane = PaneId::from_parts(MuxName::Tmux, entry.file_name().to_string_lossy());
                let pid = std::fs::read_to_string(entry.path()).expect("agent pid");
                (pane, pid)
            })
            .collect::<Vec<_>>();
        if agents.len() == count && agents.iter().all(|(_, pid)| !pid.is_empty()) {
            break agents;
        }
        assert!(
            Instant::now() < deadline,
            "profile agents did not start: {agents:?}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let title = if count == 1 { "opus" } else { "opus+opus" };
    let identities = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let pane_title = |pane: &PaneId| {
        let agent = identities
            .iter()
            .find(|agent| {
                agent.ended_at.is_none()
                    && agent
                        .pane
                        .as_ref()
                        .is_some_and(|bound| bound.pane_id == *pane)
            })
            .expect("launched pane identity");
        format!("opus (@{})", agent.name.as_deref().expect("launch handle"))
    };
    for (pane, _) in &agents {
        assert_eq!(server.display(pane.raw(), "#{window_name}"), title);
        assert_eq!(
            server.display(pane.raw(), "#{@rimz_title}"),
            pane_title(pane)
        );
        assert_eq!(server.display(pane.raw(), "#{@rimz_tab_base}"), title);
        let founders = server.display(pane.raw(), "#{@rimz_tab_founders}");
        for (founder, _) in &agents {
            assert!(
                founders.split_whitespace().any(|id| id == founder.raw()),
                "{founders:?} must include {founder}"
            );
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let frame = rimz::sidebar::cache::read_snapshot_cache(
            &env.runtime_paths().pane_frame_path(),
            &workspace.session_name,
        );
        if frame.as_ref().is_some_and(|frame| {
            frame.tabs.iter().any(|tab| {
                tab.name.as_deref() == Some(title)
                    && agents.iter().all(|(pane, _)| {
                        tab.panes.iter().any(|state| {
                            state.pane_id == *pane
                                && state.title.as_deref() == Some(pane_title(pane).as_str())
                        })
                    })
            })
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "producer did not observe the profile launch: {frame:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    for (index, (pane, pid)) in agents.iter().enumerate() {
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid.parse().expect("numeric agent pid")),
            nix::sys::signal::Signal::SIGTERM,
        )
        .expect("end fixture agent without closing its pane");
        wait_for_agent_end_observation(&env, &format!("tab-name-{pid}"));
        let expected = if index + 1 == count { "sh" } else { title };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let frame = rimz::sidebar::cache::read_snapshot_cache(
                &env.runtime_paths().pane_frame_path(),
                &workspace.session_name,
            );
            let observed = frame.as_ref().is_some_and(|frame| {
                frame.tabs.iter().any(|tab| {
                    tab.name.as_deref() == Some(expected)
                        && tab.panes.iter().any(|state| {
                            state.pane_id == *pane
                                && state.current.command.as_deref() == Some("sh")
                                && state.current.hosted_agent_kind.is_none()
                        })
                })
            });
            if observed && server.display(pane.raw(), "#{window_name}") == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "producer did not observe exit {index} with title {expected:?}: {frame:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
        if index + 1 < count {
            let (remaining, remaining_pid) = &agents[index + 1];
            assert_eq!(
                rimz::proc::process_liveness(remaining_pid.parse().expect("remaining pid"), None),
                rimz::proc::ProcessLiveness::Live
            );
            assert_eq!(
                server.display(remaining.raw(), "#{@rimz_title}"),
                pane_title(remaining)
            );
            assert_eq!(server.display(remaining.raw(), "#{automatic-rename}"), "0");
        }
    }
    for (pane, _) in &agents {
        assert_eq!(server.display(pane.raw(), "#{@rimz_title}"), "");
        assert_eq!(server.display(pane.raw(), "#{automatic-rename}"), "1");
    }
}

fn tmux_agent_exec_command(
    env: &Env,
    agent_bin: &Path,
    ready: &Path,
    agent_id: &str,
    worktree: &Path,
) -> Vec<String> {
    let path = path_with_front(agent_bin);
    let rimz_bin = env.rimz_bin().to_string_lossy().into_owned();
    let request = rimz::harness::launch::ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        action: rimz::harness::launch::ExecAction::Resume {
            session_id: agent_id.to_owned(),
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
        provider_account: rimz::harness::launch::ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: Some(worktree.to_path_buf()),
        close_pane_on_exit: true,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: rimz::harness::launch::ExecIdentity::default(),
        rimz_capabilities: None,
    };
    let exec = rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
        .expect("exec argv");
    let mut argv = vec![
        "/usr/bin/env".to_owned(),
        format!("RIMZ_HOME={}", env.rimz_home().display()),
        format!("XDG_STATE_HOME={}", env.state_root().display()),
        format!("XDG_RUNTIME_DIR={}", env.runtime_root.display()),
        format!("XDG_CONFIG_HOME={}", env.config_root().display()),
        format!("HOME={}", env.home_root.display()),
        "SHELL=/definitely/not/a/shell".to_owned(),
        format!("PATH={path}"),
        format!("RIMZ_TEST_AGENT_READY={}", ready.display()),
        rimz_bin,
    ];
    argv.extend(exec.into_iter().skip(1));
    argv
}

fn tmux_resume_command(
    env: &Env,
    agent_bin: &Path,
    ready: &Path,
    kind: &str,
    agent_id: &str,
) -> Vec<String> {
    let path = path_with_front(agent_bin);
    let request = rimz::harness::launch::ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: rimz::ids::AgentKind::new_unchecked(kind),
        action: rimz::harness::launch::ExecAction::Resume {
            session_id: agent_id.to_owned(),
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
        provider_account: rimz::harness::launch::ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: rimz::harness::launch::ExecIdentity::default(),
        rimz_capabilities: None,
    };
    let exec = rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
        .expect("exec argv");
    let mut argv = vec![
        "/usr/bin/env".to_owned(),
        format!("RIMZ_HOME={}", env.rimz_home().display()),
        format!("XDG_STATE_HOME={}", env.state_root().display()),
        format!("XDG_RUNTIME_DIR={}", env.runtime_root.display()),
        format!("XDG_CONFIG_HOME={}", env.config_root().display()),
        format!("HOME={}", env.home_root.display()),
        "SHELL=/definitely/not/a/shell".to_owned(),
        format!("PATH={path}"),
        format!("RIMZ_TEST_AGENT_READY={}", ready.display()),
        env.rimz_bin().to_string_lossy().into_owned(),
    ];
    argv.extend(exec.into_iter().skip(1));
    argv
}

fn tmux_failing_agent_exec_command(env: &Env, agent_bin: &Path, launch_id: &str) -> Vec<String> {
    let path = path_with_front(agent_bin);
    let rimz_bin = env.rimz_bin().to_string_lossy().into_owned();
    let request = rimz::harness::launch::ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: rimz::ids::AgentKind::new_unchecked("codex"),
        action: rimz::harness::launch::ExecAction::Launch {
            prompt: None,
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
        provider_account: rimz::harness::launch::ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: true,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: rimz::harness::launch::ExecIdentity {
            name: Some("pruner".to_owned()),
            launch_id: Some(launch_id.to_owned()),
            params: rimz::agents::LaunchParams {
                team: Some("trim".to_owned()),
                role: Some("pruner".to_owned()),
                ..rimz::agents::LaunchParams::default()
            },
            ..rimz::harness::launch::ExecIdentity::default()
        },
        rimz_capabilities: None,
    };
    let exec = rimz::harness::launch::exec_argv(&env.rimz_bin(), &env.runtime_paths(), &request)
        .expect("exec argv");
    let mut argv = vec![
        "/usr/bin/env".to_owned(),
        format!("RIMZ_HOME={}", env.rimz_home().display()),
        format!("XDG_STATE_HOME={}", env.state_root().display()),
        format!("XDG_RUNTIME_DIR={}", env.runtime_root.display()),
        format!("XDG_CONFIG_HOME={}", env.config_root().display()),
        format!("HOME={}", env.home_root.display()),
        "SHELL=/definitely/not/a/shell".to_owned(),
        format!("PATH={path}"),
        rimz_bin,
    ];
    argv.extend(exec.into_iter().skip(1));
    argv
}

fn path_with_front(dir: &Path) -> String {
    let original = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(&original));
    std::env::join_paths(paths)
        .expect("join PATH")
        .to_string_lossy()
        .into_owned()
}

fn wait_for_path(path: &Path, message: &str) {
    wait_for_path_state(path, true, message);
}

fn wait_for_path_absent(path: &Path, message: &str) {
    wait_for_path_state(path, false, message);
}

fn wait_for_path_state(path: &Path, exists: bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if path.exists() == exists {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("{message}: {}", path.display());
}

fn wait_for_agent_end_observation(env: &Env, agent_id: &str) {
    let key = (AgentKind::new_unchecked("claude"), agent_id.into());
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let projection = env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("audit projection");
        if projection.ended.contains(&key) {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("agent.ended observation was not recorded for {agent_id}");
}

#[cfg(target_os = "linux")]
fn sandbox_commands(spec: &SandboxSpec, words: [&str; 2]) -> Vec<(u32, Vec<std::ffi::OsString>)> {
    sandbox_processes(spec)
        .into_iter()
        .filter_map(|pid| rimz::proc::argv(pid).map(|argv| (pid, argv)))
        .filter(|(_, argv)| words.iter().all(|word| argv.iter().any(|arg| arg == word)))
        .collect()
}

#[cfg(target_os = "linux")]
fn wait_for_wrapper_cleanup(spec: &SandboxSpec, wrappers: &[u32]) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        // End stamps precede the detached helper spawn, so the wrappers must exit too.
        let live_wrappers = wrappers
            .iter()
            .copied()
            .filter(|pid| {
                rimz::proc::process_liveness(*pid, None) == rimz::proc::ProcessLiveness::Live
            })
            .map(|pid| (pid, rimz::proc::argv(pid)))
            .collect::<Vec<_>>();
        let mut cleanup = sandbox_commands(spec, ["worktree", "cleanup"]);
        cleanup.extend(sandbox_commands(spec, ["agents", "exec"]));
        if live_wrappers.is_empty() && cleanup.is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "wrapper cleanup did not settle: wrappers={live_wrappers:?}, cleanup={cleanup:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn plan_from_env(env: &Env) -> rimz::harness::resume::ResumePlan {
    let projection = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: Some(&env.project_root),
            workspace_id: &env.workspace_id,
            rimz_bin: &env.rimz_bin(),
            runtime: &env.runtime_paths(),
            profiles: &rimz::config::ProfilesConfig::default(),
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: rimz::config::ResumeConfig::default().max,
            accounts: &rimz::config::AccountsConfig::default(),
        },
        |path| path.is_dir(),
        |_| true,
    )
}

fn init_repo(path: &Path) {
    git(path, &["init", "-b", "main"]);
    git(path, &["config", "user.email", "rimz@example.com"]);
    git(path, &["config", "user.name", "RimZ Test"]);
    std::fs::write(path.join("README.md"), "fixture\n").expect("write fixture");
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-m", "initial"]);
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {} failed\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn self_wait_steers_to_live_consumer_when_idle_and_working() {
    require_tmux!();
    for status in [AgentStatus::Idle, AgentStatus::Running] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let workspace = env.resolve_workspace(&env.project_root);
        let server = TmuxServer::in_runtime_root(&env.runtime_root);
        server
            .backend
            .ensure_session(&session_opts(
                &workspace.session_name,
                workspace.workspace_id.clone(),
                &workspace.project_root,
                &workspace.worktree_root,
                Some((160, 40)),
            ))
            .expect("ensure session");
        let agent_id = "self-wait-provider";
        let launch_id = "self-wait-launch";
        let agent_bin = write_sleeping_agent_shim(&env, "claude");
        let ready = env.home_root.join("self-wait-ready");
        let command = tmux_resume_command(&env, &agent_bin, &ready, "claude", agent_id);
        let (_stub_dir, stub) = sidebar_command_stub();
        server
            .backend
            .open_tab(&TabOptions {
                env: Default::default(),
                title: "#self-wait".to_owned(),
                panes: LayoutPanes {
                    columns: vec![tiled_column(vec![PaneCmd {
                        argv: command,
                        name: None,
                    }])],
                    focused_pane: 0,
                },
                focus: false,
                after: None,
                sidebar: SidebarPaneOptions {
                    runtime: env.runtime_paths(),
                    workspace_id: workspace.workspace_id.clone(),
                    project_root: workspace.project_root.clone(),
                    cwd: env.project_root.clone(),
                    ..sidebar_opts(
                        server._tempdir.path(),
                        &workspace.session_name,
                        stub,
                        Some(160),
                    )
                },
            })
            .expect("open live agent pane");
        wait_for_path(&ready, "self-wait agent shim did not start");
        let target = format!("{}:#self-wait", workspace.session_name);
        let pane_id = PaneId::from_parts(MuxName::Tmux, server.display(&target, "#{pane_id}"));
        let store = env.store();
        let kind = AgentKind::new_unchecked("claude");
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: agent_id.into(),
                    launch_id: Some(launch_id.into()),
                    agent_name: "planner".to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(pane_id.clone()),
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .expect("seed bound live target");
        let mut observation =
            AgentLifecycleObservation::new(Some(agent_id.into()), LifecycleSignal::Registered);
        observation.agent_name = Some("planner".to_owned());
        observation.pane_id = Some(pane_id.clone());
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: &workspace.session_name,
                agent_kind: kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .expect("register live target");
        if status == AgentStatus::Running {
            let observation = AgentLifecycleObservation::new(
                Some(agent_id.into()),
                LifecycleSignal::TurnStarted { turn_id: None },
            );
            store
                .append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: &workspace.session_name,
                    agent_kind: kind,
                    event_name: "test",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .expect("start working turn");
        }
        let assert_status = || {
            let projection = store
                .runtime_projection(rimz::RuntimeScope::Runtime)
                .expect("live target projection");
            let agent = projection
                .agents
                .iter()
                .find(|agent| agent.agent_id.as_str() == agent_id)
                .expect("live target remains registered");
            assert_eq!(agent.status, status);
            assert_eq!(
                agent.pane.as_ref().expect("live target pane").pane_id,
                pane_id
            );
        };
        assert_status();
        let output = env
            .rimz()
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", launch_id)
            .env("RIMZ_AGENT_NAME", "planner")
            .args(["--mux", "tmux", "shell", "--", "printf self-wait-marker"])
            .bounded_output()
            .expect("arm live self wait");
        assert!(
            output.status.success(),
            "{status:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let capture = capture_pane_until(
            &server.backend,
            &pane_id,
            "self-wait-marker",
            Duration::from_secs(15),
        );
        assert!(capture.contains("Type: WAIT"), "{status:?}: {capture}");
        assert!(
            capture.contains("self-wait-marker"),
            "{status:?}: {capture}"
        );
        assert_status();
    }
}

#[test]
fn resumed_lazy_agent_is_addressable_before_provider_registration() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let agent_id = "sess-reborn-codex";
    let mut observation =
        AgentLifecycleObservation::new(Some(agent_id.into()), LifecycleSignal::Registered);
    observation.agent_name = Some("reborn-coder".to_owned());
    observation.launch.role = Some("coder".to_owned());
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%99"));
    observation.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        agent_id,
        u32::MAX,
        None,
    ));
    let store = env.store();
    rimz::store::live_roster::publish(
        &store.paths().live_roster,
        [(kind.clone(), agent_id.into())].into_iter().collect(),
    )
    .expect("publish pre-crash live roster");
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            kind.as_str(),
            "SessionStart",
            &observation,
        ))
        .expect("append pre-crash agent");

    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .expect("ensure pre-crash session");
    let server_pid = server
        .stdout(&["display-message", "-p", "#{pid}"])
        .parse::<u32>()
        .expect("pre-crash server pid");
    server.tmux(&["kill-server"]);
    // kill-server sends SIGTERM but does not wait for server shutdown.
    let deadline = Instant::now() + Duration::from_secs(10);
    while rimz::proc::process_liveness(server_pid, None) == rimz::proc::ProcessLiveness::Live {
        assert!(
            Instant::now() < deadline,
            "pre-crash tmux server {server_pid} did not exit"
        );
        thread::sleep(Duration::from_millis(25));
    }
    // The rebirth boundary parks the roster's agents before it deletes the roster.
    std::fs::write(
        &store.paths().pending_recovery,
        serde_json::json!({"version": 1, "agents": [(&kind, agent_id)]}).to_string(),
    )
    .expect("park pre-crash agent");
    store
        .append_event(&rimz::EventEnvelope::session_rebirth(
            workspace.workspace_id.clone(),
            &workspace.session_name,
        ))
        .expect("append rebirth boundary");
    std::fs::remove_file(&store.paths().live_roster).expect("consume pre-crash live roster");
    assert!(
        store
            .runtime_projection(rimz::RuntimeScope::Runtime)
            .expect("pre-attach runtime projection")
            .agents
            .is_empty(),
        "dead pre-crash owner should expel the silent lazy session"
    );

    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .expect("ensure reborn session");
    let agent_bin = write_sleeping_agent_shim(&env, "codex");
    let ready = env.home_root.join("reborn-codex-ready");
    let real_git = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("locate real git");
    assert!(real_git.status.success());
    let real_git = String::from_utf8(real_git.stdout).expect("git path is UTF-8");
    crate::common::write_path_shim(
        &agent_bin,
        "git",
        &format!(
            "sleep 0.2\nexec {} \"$@\"",
            shlex::try_quote(real_git.trim()).expect("quote git path")
        ),
    );
    let command = tmux_resume_command(&env, &agent_bin, &ready, "codex", agent_id);
    let (_stub_dir, stub) = sidebar_command_stub();
    // The recovering settlement takes the resumed agent out of the record.
    std::fs::remove_file(&store.paths().pending_recovery).expect("settle resumed agent");
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "#reborn".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: command,
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            after: None,
            sidebar: SidebarPaneOptions {
                runtime: env.runtime_paths(),
                workspace_id: workspace.workspace_id.clone(),
                project_root: workspace.project_root.clone(),
                cwd: workspace.worktree_root.clone(),
                ..sidebar_opts(
                    server._tempdir.path(),
                    &workspace.session_name,
                    stub,
                    Some(160),
                )
            },
        })
        .expect("open resumed agent tab");
    wait_for_path(&ready, "resumed codex shim did not start");

    let deadline = Instant::now() + Duration::from_secs(10);
    let projection = loop {
        let projection = store
            .runtime_projection(rimz::RuntimeScope::Runtime)
            .expect("post-attach runtime projection");
        let attached = projection
            .agents
            .iter()
            .find(|agent| agent.agent_id == agent_id);
        if let Some(attached) = attached
            && let Some(pane_pid) = attached.pane.as_ref().and_then(|pane| pane.pane_pid)
            && let Some(owner) = attached.runtime_owner.as_ref()
            && owner.pid != pane_pid
            && rimz::proc::argv(owner.pid).is_some_and(|argv| argv == ["codex", "300"])
            // The wrapper spawns the provider, then re-execs itself into its
            // supervisor; mid-exec its cmdline reads empty and the walk abstains.
            && rimz::proc::argv(pane_pid).is_some_and(|argv| argv.iter().any(|arg| arg == "--supervise"))
        {
            break projection;
        }
        assert!(
            Instant::now() < deadline,
            "provider never attached and exec'd: {attached:?}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let attached = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == agent_id)
        .expect("attached session remains runtime-visible");
    let attached_pane = attached
        .pane
        .as_ref()
        .expect("attached pane")
        .pane_id
        .clone();
    let pane_pid = attached
        .pane
        .as_ref()
        .and_then(|pane| pane.pane_pid)
        .expect("attached pane pid");
    let owner_pid = attached
        .runtime_owner
        .as_ref()
        .expect("attached runtime owner")
        .pid;
    let hosted = rimz::proc::hosted_agent_process_for_root(pane_pid)
        .expect("the production wrapper root is a hosted CLI");
    assert_eq!(
        (hosted.pid, &hosted.kind),
        (pane_pid, &kind),
        "the hosted CLI is the pane's wrapper root itself"
    );
    let children = rimz::proc::children(pane_pid);
    assert!(
        children.contains(&owner_pid),
        "the runtime owner is the provider the pane's wrapper spawned: pane_pid={pane_pid}, owner={owner_pid}, children={:?}",
        children
            .iter()
            .map(|pid| (
                pid,
                std::fs::read(format!("/proc/{pid}/cmdline"))
                    .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
            ))
            .collect::<Vec<_>>()
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let panes = loop {
        let panes = server
            .backend
            .list_panes(PaneListOptions {
                session_name: Some(workspace.session_name.clone()),
                ..Default::default()
            })
            .expect("list reborn panes")
            .panes;
        if panes
            .iter()
            .any(|pane| pane.pane_id == attached_pane && pane.pane_pid.is_some())
        {
            break panes;
        }
        assert!(
            Instant::now() < deadline,
            "reborn pane never reported its pid: {panes:?}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(
        attached
            .runtime_owner
            .as_ref()
            .is_some_and(|owner| owner.ancestors.contains(&pane_pid)),
        "the recorded owner's chain holds the pane's root: pane_pid={pane_pid}, owner={:?}",
        attached.runtime_owner
    );
    // The raw listing carries no hosted-process stamp: the chain alone proves the pane.
    let live_pane = panes
        .iter()
        .find(|pane| pane.pane_id == attached_pane)
        .expect("attached live pane");
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        workspace.workspace_id.clone(),
        projection.agents.clone(),
        jiff::Timestamp::now(),
    )
    .with_live_panes(panes.clone(), None);
    let bound = snapshot.agent_bound_to_pane(live_pane).unwrap_or_else(|| {
        panic!("resumed pane classifies as agent: attached={attached:?}, live={live_pane:?}")
    });
    let peers = rimz::address::addressable_agents(&snapshot);
    assert!(
        rimz::address::agent_handle(bound, &peers, true).starts_with("@coder"),
        "resumed session keeps its role address"
    );

    let message = rimz::store::message::MessageRecord::new_for_card(
        workspace.workspace_id,
        kind,
        agent_id.into(),
        bound.name.clone(),
        "anything".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    // A lazy provider reports no start before its first prompt, so queued text waits out the
    // provider-start hold, one prompt delivery window from the resume stamp, then goes in.
    let verdict_at = |now| {
        rimz::message::deliver::explain(
            &message,
            std::slice::from_ref(&message),
            &snapshot,
            now,
            &rimz::harness::CardStatus::from_demotion(rimz::agents::ParkDemotion::default()),
        )
        .verdict()
    };
    let hold_ends = bound.resumed_at.expect("the wrapper stamped the resume")
        + rimz::store::message::MessageBody::Prompt.delivery_window();
    let now = jiff::Timestamp::now();
    assert!(
        now < hold_ends,
        "the check runs inside the hold: {now} vs {hold_ends}"
    );
    assert_eq!(
        (verdict_at(now), verdict_at(hold_ends)),
        (
            rimz::message::deliver::DeliveryVerdict::ProviderStarting,
            rimz::message::deliver::DeliveryVerdict::Ready,
        ),
        "queued text waits out the provider-start hold, then wakes the lazy resumed provider \
         without a human prompt"
    );
}

#[test]
fn restart_unsupported_profile_skills_retains_old_pane_and_state() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .expect("ensure room");
    let old_pane = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &workspace.session_name,
        "/bin/bash -c 'exec -a amp sleep 300'",
    ]);
    let old_pid = server.display(&old_pane, "#{pane_pid}");
    let store = env.store();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("amp"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "amp-session".into(),
                launch_id: Some("launch_amp".into()),
                agent_name: "worker".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some("worker".to_owned()),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, &old_pane)),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "amp-session",
                    old_pid.parse().expect("pane pid"),
                    None,
                )),
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed live agent");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nisolation = \"scoped\"\n",
    )
    .expect("configure unsupported skills after launch");
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: amp\nskills: []",
        "",
    );
    let panes_before = server.stdout(&["list-panes", "-a", "-F", "#{pane_id}"]);
    let events_before = serde_json::to_value(store.read_events().expect("events before"))
        .expect("serialize events");

    let output = env
        .rimz()
        .args(["--mux", "tmux", "agents", "restart", "@worker"])
        .bounded_output()
        .expect("restart refusal");
    assert!(!output.status.success(), "restart must refuse");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("provider amp cannot mark skills user-only; remove the profile skills list"),
        "unexpected refusal: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(server.display(&old_pane, "#{pane_pid}"), old_pid);
    assert_eq!(
        server.stdout(&["list-panes", "-a", "-F", "#{pane_id}"]),
        panes_before,
        "restart refusal must neither open nor close panes",
    );
    assert_eq!(
        serde_json::to_value(store.read_events().expect("events after")).expect("serialize events"),
        events_before,
        "restart refusal must preserve durable agent state",
    );
}

/// The session a first launch of [`write_resumable_claude`] registers.
const RESUMABLE_SESSION: &str = "restart-live-session";

/// Replaces the stand-in `claude` in `agent_bin` with one a restart can
/// resume. It takes its session from its `--resume <id>` argument, which it
/// records with its `--model` argument as `<pane> --resume=<id> --model=<model>`
/// (`-` for none) in `<dir>/launches`, or registers [`RESUMABLE_SESSION`], and
/// saves that conversation where Claude does. A first launch ends its turn on
/// an error, so a message sent to it parks. It writes its pid to
/// `<ready>/<pane>` and appends every line its stdin reads to
/// `<dir>/stdin-<pane>`.
fn write_resumable_claude(env: &Env, agent_bin: &Path, ready: &Path, dir: &Path) {
    let script = r#"#!/bin/bash
set -eu
case "${1:-}" in
  --version) printf 'claude 0.0.0\n'; exit 0;;
  auth) exit 1;;
esac
session='@SESSION@'
source=startup
resumed=-
model=-
while [ "$#" -gt 0 ]; do
  if [ "$1" = --resume ] && [ "$#" -gt 1 ]; then session=$2; source=resume; resumed=$2; fi
  if [ "$1" = --model ] && [ "$#" -gt 1 ]; then model=$2; fi
  shift
done
printf '%s --resume=%s --model=%s\n' "$TMUX_PANE" "$resumed" "$model" >> '@DIR@/launches'
bucket=$(printf '%s' "$PWD" | LC_ALL=C tr -c 'A-Za-z0-9' '-')
project="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$bucket"
mkdir -p "$project"
transcript="$project/$session.jsonl"
[ -s "$transcript" ] || printf '{}\n' > "$transcript"
feed() {
  printf '%s\n' "$1" | RIMZ_AGENT_PID=$$ '@RIMZ@' hooks feed --source claude >/dev/null
}
feed '{"hook_event_name":"SessionStart","session_id":"'"$session"'","source":"'"$source"'","transcript_path":"'"$transcript"'"}'
if [ "$source" = startup ]; then
  feed '{"hook_event_name":"UserPromptSubmit","session_id":"'"$session"'","prompt":"start the work"}'
  feed '{"hook_event_name":"StopFailure","session_id":"'"$session"'","error":"invalid_request"}'
fi
stty -echo
printf '%s' "$$" > '@READY@/'"$TMUX_PANE"
while IFS= read -r line; do
  printf '%s\n' "$line" >> '@DIR@/stdin-'"$TMUX_PANE"
done
"#
    .replace("@DIR@", &dir.display().to_string())
    .replace("@READY@", &ready.display().to_string())
    .replace("@RIMZ@", &env.rimz_bin().display().to_string())
    .replace("@SESSION@", RESUMABLE_SESSION);
    std::fs::write(agent_bin.join("claude"), script).expect("write resumable claude");
}

/// Polls `probe` until it answers, failing with `what` and the state it
/// last saw once `timeout` passes.
fn poll_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Result<T, String>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        match probe() {
            Ok(value) => return value,
            Err(last) if Instant::now() >= deadline => panic!("{what}; last seen: {last}"),
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// The pane and pid a stand-in wrote to `ready`, other than `except`.
fn ready_pane(ready: &Path, except: Option<&PaneId>) -> Result<(PaneId, u32), String> {
    let mut seen = Vec::new();
    for entry in std::fs::read_dir(ready).unwrap().map(Result::unwrap) {
        let pane = PaneId::from_parts(MuxName::Tmux, entry.file_name().to_string_lossy());
        let pid = std::fs::read_to_string(entry.path()).unwrap();
        if Some(&pane) != except
            && let Ok(pid) = pid.parse()
        {
            return Ok((pane, pid));
        }
        seen.push(format!("{pane}={pid:?}"));
    }
    Err(format!("ready files {seen:?}"))
}

/// One line per row of `launch`: what a swap's assertions read.
fn launch_rows_summary(rows: &rimz::store::runtime::AuditRows, launch: &str) -> String {
    let holders = rimz::agents::state::LaunchHolders::new(rows.iter());
    rows.iter()
        .filter(|row| row.launch_key().as_str() == launch)
        .map(|row| {
            format!(
                "\n  {} epoch={} name={:?} status={:?} ended={:?} stands={} replaced={} pane={:?}",
                row.agent_id,
                row.epoch,
                row.name,
                row.status,
                row.ended_at,
                row.stands(),
                holders.replaced(row),
                row.pane.as_ref().map(|pane| pane.pane_id.to_string()),
            )
        })
        .collect()
}

#[test]
fn default_restart_resumes_the_agent_through_the_real_wrapper() {
    require_tmux!();
    let (env, agent_bin, ready) = tab_naming_env();
    let dir = env.home_root.join("restart-live");
    std::fs::create_dir(&dir).expect("stand-in record directory");
    write_resumable_claude(&env, &agent_bin, &ready, &dir);
    crate::common::trust_claude_project(&env, &env.project_root);
    let shell = crate::common::write_fake_login_shell(&env, "restart-shell", &[]);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    env.rimz()
        .env("PATH", path_with_front(&agent_bin))
        .args(["--mux", "tmux", "start", "--no-attach"])
        .assert_success_within_timeout("start the room");
    let _client = AttachedTmuxClient::attach(&server.socket, &session, 160, 40);
    let rimz = |args: &[&str]| {
        let mut command = env.rimz();
        command
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .args(args);
        command
    };
    rimz(&["--mux", "tmux", "agents", "opus", "--new-tab"])
        .assert_success_within_timeout("launch the agent");
    let (old_pane, old_pid) = poll_for(
        "the first stand-in did not start",
        Duration::from_secs(15),
        || ready_pane(&ready, None),
    );
    let agent = poll_for(
        "the agent did not register with a failed first turn",
        Duration::from_secs(15),
        || {
            let agents = env
                .store()
                .runtime_projection(rimz::RuntimeScope::Runtime)
                .expect("runtime projection")
                .agents;
            agents
                .iter()
                .find(|agent| {
                    agent.agent_id.as_str() == RESUMABLE_SESSION
                        && agent.status == AgentStatus::Failed
                        && agent.launch_id.is_some()
                })
                .cloned()
                .ok_or_else(|| {
                    let rows = agents.iter().map(|agent| {
                        (
                            agent.agent_id.to_string(),
                            agent.launch_id.clone(),
                            agent.status,
                        )
                    });
                    format!("{:?}", rows.collect::<Vec<_>>())
                })
        },
    );
    let handle = agent.name.clone().expect("launched agent has a handle");
    let launch = agent
        .launch_id
        .clone()
        .expect("launched agent has a launch id");
    let old_wrapper: u32 = server
        .display(old_pane.raw(), "#{pane_pid}")
        .parse()
        .expect("old wrapper pid");

    let output = env
        .rimz()
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", launch.as_str())
        .env("RIMZ_AGENT_NAME", &handle)
        .args(["--mux", "tmux", "watch", "pr=merged"])
        .bounded_output()
        .expect("arm the agent's self wait");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let note = "restart-live-parked-note";
    let output = rimz(&["--mux", "tmux", "message", &format!("@{handle}"), note])
        .bounded_output()
        .expect("park a message");
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && receipt.starts_with("queued for"),
        "the message must park behind the failed turn: {receipt}{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = rimz(&["--mux", "tmux", "agents", "restart", &format!("@{handle}")])
        .bounded_output_within(Duration::from_secs(90))
        .expect("restart the agent");
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && receipt.contains(&format!("(resumed session {RESUMABLE_SESSION})")),
        "the default restart must resume the session: stdout: {receipt}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (new_pane, _) = poll_for(
        "the resumed stand-in did not start",
        Duration::from_secs(15),
        || ready_pane(&ready, Some(&old_pane)),
    );
    let launches = std::fs::read_to_string(dir.join("launches")).expect("stand-in launches");
    assert_eq!(
        launches.lines().collect::<Vec<_>>(),
        [
            format!("{} --resume=- --model=-", old_pane.raw()),
            format!("{} --resume={RESUMABLE_SESSION} --model=-", new_pane.raw()),
        ],
        "the wrapper in the new pane must resume the original session, and a \
         definition that names no model launches and relaunches with none"
    );
    poll_for(
        "the old wrapper did not exit",
        Duration::from_secs(15),
        || match rimz::proc::process_liveness(old_wrapper, None) {
            rimz::proc::ProcessLiveness::Dead => Ok(()),
            _ => Err(format!("{old_wrapper} {:?}", rimz::proc::argv(old_wrapper))),
        },
    );
    assert_eq!(
        rimz::proc::process_liveness(old_pid, None),
        rimz::proc::ProcessLiveness::Dead,
        "the old stand-in outlived its pane: {old_pid}"
    );

    let holder = poll_for(
        "the launch did not settle on one holder at the new epoch",
        Duration::from_secs(15),
        || {
            let rows = env.store().audit_rows().expect("audit rows");
            let holders = rimz::agents::state::LaunchHolders::new(rows.iter());
            let standing = rows
                .iter()
                .filter(|row| row.launch_key() == &launch && !holders.replaced(row))
                .collect::<Vec<_>>();
            match standing.as_slice() {
                [holder]
                    if holder.agent_id.as_str() == RESUMABLE_SESSION
                        && holder.epoch == 1
                        && holder.ended_at.is_none()
                        && holder.name.as_deref() == Some(handle.as_str()) =>
                {
                    Ok((*holder).clone())
                }
                _ => Err(launch_rows_summary(&rows, launch.as_str())),
            }
        },
    );
    assert_eq!(
        holder.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&new_pane)
    );
    // A resume keeps the session id, so the old session is the holder's own
    // row moved off epoch 0, and the reservation is absorbed into it: any
    // other row of the launch is a second holder or a survivor of the swap.
    let rows = env.store().audit_rows().expect("audit rows");
    assert_eq!(
        rows.iter()
            .filter(|row| row.launch_key() == &launch)
            .count(),
        1,
        "the old session and the reservation must fold into the holder: {}",
        launch_rows_summary(&rows, launch.as_str())
    );
    let cards = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .expect("runtime projection")
        .agents
        .into_iter()
        .filter(|agent| agent.name.as_deref() == Some(handle.as_str()))
        .map(|agent| (agent.agent_id.to_string(), agent.epoch))
        .collect::<Vec<_>>();
    assert_eq!(cards, [(RESUMABLE_SESSION.to_owned(), 1)], "one card");
    let waits = crate::common::wait::wait_instances(&env);
    assert_eq!(waits.0.len(), 1, "the self wait is still armed: {waits:?}");

    let received = dir.join(format!("stdin-{}", new_pane.raw()));
    poll_for(
        "the parked message did not reach the resumed session",
        Duration::from_secs(30),
        || match std::fs::read_to_string(&received) {
            Ok(text) if text.contains(note) => Ok(()),
            read => Err(format!(
                "{read:?}; queue: {:?}",
                env.store().list_pending_messages().map(|pending| pending
                    .into_iter()
                    .map(|message| (message.message_id, message.status))
                    .collect::<Vec<_>>())
            )),
        },
    );
    let old_received = std::fs::read_to_string(dir.join(format!("stdin-{}", old_pane.raw())));
    assert!(
        old_received
            .as_deref()
            .map_or(true, |text| !text.contains(note)),
        "the old session must not receive the parked message: {old_received:?}"
    );
}

#[test]
fn cohort_resume_selects_closed_profile_parent_over_live_child_and_dead_placeholder() {
    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.install_agent_hooks("codex");
    crate::common::trust_codex_preflight_hooks(&env);
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let worktree = env.home_root.join("project-worktrees/resume");
    git(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "resume",
            worktree.to_str().expect("worktree path"),
        ],
    );
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    crate::common::write_definition(
        &env,
        "agents",
        "astra",
        "description: Astra\nharness: codex\ntools: []",
        "",
    );
    let agent_bin = write_sleeping_agent_shim(&env, "codex");
    let argv_path = env.home_root.join("resume-argv");
    let ready = env.home_root.join("resume-ready");
    std::fs::write(
        agent_bin.join("codex"),
        "#!/bin/bash\n\
         case \"$1\" in --version) printf 'codex 0.163.0\\n'; exit 0;; app-server) exit 0;; esac\n\
         printf '%s\\n' \"$@\" >> \"$RIMZ_TEST_AGENT_ARGV\"\n\
         printf ready > \"$RIMZ_TEST_AGENT_READY\"\n\
         exec -a codex sleep 300\n",
    )
    .expect("write argv-recording codex shim");
    let launch_command = || {
        let mut command = env.rimz();
        command
            .current_dir(&worktree)
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_USER_SHELL", "/definitely/not/a/shell")
            .env("RIMZ_TEST_AGENT_ARGV", &argv_path)
            .env("RIMZ_TEST_AGENT_READY", &ready)
            .args(["--mux", "tmux", "agents", "astra", "--continue"])
            .stdin(std::process::Stdio::null());
        command
    };
    let workspace = env.resolve_workspace(&worktree);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(launch_command().get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server
        .backend
        .ensure_session(&options)
        .expect("ensure room");
    let child_pane = server.stdout(&[
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &workspace.session_name,
        "-n",
        "child",
        "/bin/bash -c 'exec -a codex sleep 300'",
    ]);
    let child_pid = server
        .display(&child_pane, "#{pane_pid}")
        .parse()
        .expect("child pid");
    let parent_id = "cohort-parent-session";
    let child_id = "cohort-child-session";
    let placeholder_id = "launch_019f2cecea067320b667c5946d266e64";
    let store = env.store();
    let kind = AgentKind::new_unchecked("codex");
    for (index, (agent_id, profile)) in [
        (parent_id, "astra"),
        (child_id, "general"),
        (placeholder_id, "astra"),
    ]
    .into_iter()
    .enumerate()
    {
        let is_child = agent_id == child_id;
        let mut event = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: agent_id.into(),
                launch_id: Some(agent_id.into()),
                agent_name: if agent_id == placeholder_id {
                    "empty-launch".to_owned()
                } else {
                    profile.to_owned()
                },
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some(profile.to_owned()),
                    parent_agent_id: is_child.then(|| parent_id.into()),
                    launch_depth: Some(if is_child { 2 } else { 1 }),
                    ..LaunchParams::default()
                },
                state: if agent_id == placeholder_id {
                    AgentLaunchState::Starting
                } else {
                    AgentLaunchState::Bound
                },
                run_id: None,
                pane_id: is_child.then(|| PaneId::from_parts(MuxName::Tmux, &child_pane)),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    agent_id,
                    if is_child { child_pid } else { u32::MAX },
                    None,
                )),
                worktree_path: Some(worktree.display().to_string()),
                worktree_branch: Some("resume".to_owned()),
                prompt: None,
                description: None,
            },
        );
        event.timestamp = jiff::Timestamp::from_second(1_700_000_000 + index as i64 * 10).unwrap();
        store.append_event(&event).expect("seed cohort member");
        if agent_id == parent_id {
            let transcript = env.home_root.join("parent.jsonl");
            std::fs::write(&transcript, "{}\n").expect("write parent conversation");
            let mut observation =
                AgentLifecycleObservation::new(Some(parent_id.into()), LifecycleSignal::Ended);
            observation.transcript_path = Some(transcript.display().to_string());
            let mut ended = EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "codex",
                "SessionEnd",
                &observation,
            );
            ended.timestamp = jiff::Timestamp::from_second(1_700_000_001).unwrap();
            store
                .append_event(&ended)
                .expect("close parent conversation");
        }
    }
    let projection = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("seeded cohort");
    let child = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == child_id)
        .expect("child");
    assert!(child.is_launched_child());
    assert!(matches!(
        rimz::store::runtime::agent_liveness(child),
        rimz::store::runtime::AgentLiveness::Live { .. }
    ));
    let parent = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == parent_id)
        .expect("closed parent");
    assert!(parent.parent_agent_id.is_none() && parent.ended_at.is_some());
    let placeholder = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == placeholder_id)
        .expect("dead placeholder");
    assert!(placeholder.agent_id.is_provisional());
    assert_eq!(
        rimz::store::runtime::agent_liveness(placeholder),
        rimz::store::runtime::AgentLiveness::Dead
    );
    assert!(parent.last_activity < child.last_activity);
    assert!(child.last_activity < placeholder.last_activity);

    let output = launch_command()
        .bounded_output()
        .expect("resume astra cohort");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    wait_for_path(&ready, "resumed provider did not start");
    let argv = std::fs::read_to_string(&argv_path).expect("provider argv");
    let args = argv.lines().collect::<Vec<_>>();
    assert!(args.starts_with(&["resume", parent_id]), "{argv}");
    assert!(!args.contains(&child_id));
    assert!(!args.contains(&placeholder_id));

    let output = launch_command()
        .bounded_output()
        .expect("refuse live parent resume");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("still live") && stderr.contains(parent_id),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&argv_path).expect("provider argv"),
        argv
    );
}

#[cfg(target_os = "linux")]
#[test]
fn fresh_cohort_relaunch_preserves_dirty_checkout_and_does_not_duplicate_live_agents() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.install_agent_hooks("claude");
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let ready = env.home_root.join("cohort-ready");
    std::fs::create_dir(&ready).expect("mkdir readiness records");
    std::fs::write(
        agent_bin.join("claude"),
        format!(
            "#!/bin/bash\nset -e\n\
             printf '{{\"hook_event_name\":\"SessionStart\",\"session_id\":\"cohort-%s\"}}\\n' \"$$\" | \
             RIMZ_AGENT_PID=$$ \"$RIMZ_TEST_RIMZ_BIN\" hooks feed --source claude >/dev/null\n\
             printf ready > '{}/'$$\nexec -a claude sleep 300\n",
            ready.display()
        ),
    )
    .expect("write cohort sleeping shim");
    let launch_command = || {
        let mut command = env.rimz();
        command
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_USER_SHELL", "/definitely/not/a/shell")
            .env("RIMZ_TEST_RIMZ_BIN", env.rimz_bin())
            .args(["--mux", "tmux", "agents", "claude,claude", "-w", "fresh"]);
        command
    };
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(launch_command().get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server
        .backend
        .ensure_session(&options)
        .expect("ensure room");
    let run_launch = |existing: bool, success: bool| {
        let mut command = launch_command();
        if existing {
            command.arg("--existing");
        }
        let output = command
            .stdin(std::process::Stdio::null())
            .bounded_output()
            .expect("run cohort launch");
        assert_eq!(
            output.status.success(),
            success,
            "cohort launch status: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let run_prompt = |answer: &str, success: bool| {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open launch PTY");
        let command = launch_command();
        let mut cmd = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut cmd);
        cmd.args(command.get_args());
        cmd.cwd(&env.project_root);
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            }
        }
        let mut child = pair.slave.spawn_command(cmd).expect("spawn launch prompt");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("prompt reader");
        let output = thread::spawn(move || {
            let mut output = Vec::new();
            let _ = reader.read_to_end(&mut output);
            output
        });
        let mut writer = pair.master.take_writer().expect("prompt writer");
        writer.write_all(answer.as_bytes()).expect("answer prompt");
        writer.flush().expect("flush answer");
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll prompt") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(25));
        };
        drop(pair.master);
        let output =
            String::from_utf8_lossy(&output.join().expect("join prompt reader")).into_owned();
        assert_eq!(
            status.map(|status| status.success()),
            Some(success),
            "{output}"
        );
        output
    };
    let agents = || {
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("audit cohort")
            .agents
    };
    let spec = SandboxSpec {
        home_root: env.home_root.clone(),
        runtime_root: env.runtime_root.clone(),
    };
    let wrapper_pids = || {
        let wrappers = sandbox_commands(&spec, ["agents", "exec"]);
        assert_eq!(
            wrappers.len(),
            2,
            "expected two exec wrappers: {wrappers:?}"
        );
        wrappers.into_iter().map(|(pid, _)| pid).collect::<Vec<_>>()
    };
    let wait_for_launch = |count: usize| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows = agents();
            let ready_count = std::fs::read_dir(&ready)
                .expect("read readiness records")
                .count();
            let live_count = rows.iter().filter(|agent| agent.ended_at.is_none()).count();
            let provisional = rows.iter().any(|agent| agent.agent_id.is_provisional());
            if ready_count == count && live_count == 2 && !provisional {
                return rows;
            }
            assert!(
                Instant::now() < deadline,
                "cohort did not launch: ready={ready_count}, expected={count}, live={live_count}, provisional={provisional}, windows={:?}, panes={:?}",
                server.try_stdout(&[
                    "list-windows",
                    "-t",
                    &workspace.session_name,
                    "-F",
                    "#{window_name}"
                ]),
                server.try_stdout(&[
                    "capture-pane",
                    "-p",
                    "-t",
                    &format!("{}:#fresh", workspace.session_name)
                ])
            );
            thread::sleep(Duration::from_millis(25));
        }
    };

    run_launch(false, true);
    let original = wait_for_launch(2);
    assert_eq!(original.len(), 2);
    let worktree = env.home_root.join("project-worktrees/fresh");
    let assert_checkout_preserved = || {
        assert!(
            worktree.exists(),
            "wrapper cleanup removed the dirty checkout"
        );
        assert!(
            rimz::worktree::read_marker_for_worktree(&worktree)
                .expect("read preserved checkout marker")
                .is_some(),
            "wrapper cleanup removed the dirty checkout marker"
        );
    };
    std::fs::write(worktree.join("README.md"), "unfinished work\n").expect("dirty checkout");
    std::fs::write(worktree.join("board.md"), "keep this scratch memory\n").expect("write scratch");
    let checkout_inode = std::fs::metadata(&worktree)
        .expect("checkout metadata")
        .ino();
    let git_file = std::fs::read(worktree.join(".git")).expect("checkout git pointer");
    let target = format!("{}:#fresh", workspace.session_name);
    let wrappers = wrapper_pids();
    server.tmux(&["kill-window", "-t", &target]);
    for agent in &original {
        wait_for_agent_end_observation(&env, agent.agent_id.as_str());
    }
    wait_for_wrapper_cleanup(&spec, &wrappers);
    assert_checkout_preserved();
    let closed = agents();
    assert!(closed.iter().all(|agent| agent.ended_at.is_some()));
    let windows = server.window_names(&workspace.session_name);

    let hint = run_launch(false, false);
    assert!(hint.contains("has work in progress"), "{hint}");
    assert!(
        hint.contains("rimz agents 'claude,claude' -w fresh --continue"),
        "{hint}"
    );
    assert!(
        hint.contains("rimz agents 'claude,claude' -w fresh --existing"),
        "{hint}"
    );
    assert_eq!(agents().len(), closed.len(), "hint must not launch agents");
    assert_eq!(server.window_names(&workspace.session_name), windows);

    // At a terminal, a closed cohort in a tree holding work refuses the same way without asking.
    let tty_refusal = run_prompt("", false);
    assert!(
        tty_refusal.contains("has work in progress")
            && tty_refusal.contains("rimz agents 'claude,claude' -w fresh --continue")
            && tty_refusal.contains("rimz agents 'claude,claude' -w fresh --existing")
            && !tty_refusal.contains("(resume/fresh/cancel)")
            && !tty_refusal.contains("canceled; nothing launched"),
        "{tty_refusal}"
    );
    assert_eq!(agents().len(), closed.len());
    assert_eq!(server.window_names(&workspace.session_name), windows);

    let fresh = run_launch(true, true);
    assert!(fresh.contains("fresh in worktree `fresh`"), "{fresh}");
    let relaunched = wait_for_launch(4);
    let live: Vec<_> = relaunched
        .iter()
        .filter(|agent| agent.ended_at.is_none())
        .collect();
    assert_eq!(relaunched.len(), 4, "closed identities remain in the store");
    for agent in &live {
        assert!(!agent.agent_id.is_empty());
        assert!(agent.name.is_some());
        assert!(
            original
                .iter()
                .all(|old| old.agent_id != agent.agent_id && old.name != agent.name)
        );
        let cwd = Path::new(agent.worktree_path.as_deref().expect("agent checkout"));
        assert_eq!(
            cwd.canonicalize().expect("agent cwd"),
            worktree.canonicalize().expect("checkout")
        );
    }
    for old in &closed {
        let retained = relaunched
            .iter()
            .find(|agent| agent.agent_id == old.agent_id)
            .expect("retained closed identity");
        assert_eq!(retained.ended_at, old.ended_at);
    }
    assert_eq!(
        std::fs::metadata(&worktree)
            .expect("checkout metadata")
            .ino(),
        checkout_inode
    );
    assert_eq!(
        std::fs::read(worktree.join(".git")).expect("git pointer"),
        git_file
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("README.md")).expect("dirty file"),
        "unfinished work\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("board.md")).expect("scratch file"),
        "keep this scratch memory\n"
    );

    let panes_before = server.stdout(&[
        "list-panes",
        "-s",
        "-t",
        &workspace.session_name,
        "-F",
        "#{pane_id}",
    ]);
    let already_live = run_launch(true, true);
    assert!(
        already_live.contains("is already running in worktree `fresh`"),
        "{already_live}"
    );
    assert_eq!(
        server.stdout(&[
            "list-panes",
            "-s",
            "-t",
            &workspace.session_name,
            "-F",
            "#{pane_id}"
        ]),
        panes_before
    );
    let identities = |rows: &[rimz::agents::AgentState]| {
        rows.iter()
            .map(|agent| (agent.agent_id.clone(), agent.ended_at))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(identities(&agents()), identities(&relaunched));

    let wrappers = wrapper_pids();
    server.tmux(&["kill-window", "-t", &target]);
    for agent in live {
        wait_for_agent_end_observation(&env, agent.agent_id.as_str());
    }
    wait_for_wrapper_cleanup(&spec, &wrappers);
    assert_checkout_preserved();
    let fresh = run_launch(true, true);
    assert!(fresh.contains("fresh in worktree `fresh`"), "{fresh}");
    let relaunched = wait_for_launch(6);
    assert_eq!(relaunched.len(), 6);

    let wrappers = wrapper_pids();
    server.tmux(&["kill-window", "-t", &target]);
    for agent in relaunched.iter().filter(|agent| agent.ended_at.is_none()) {
        wait_for_agent_end_observation(&env, agent.agent_id.as_str());
    }
    wait_for_wrapper_cleanup(&spec, &wrappers);
    assert_checkout_preserved();
    std::fs::copy(
        env.project_root.join("README.md"),
        worktree.join("README.md"),
    )
    .expect("restore clean checkout");
    std::fs::remove_file(worktree.join("board.md")).expect("remove test scratch");
    // A closed cohort in a clean landed tree enters without asking and without `--existing`.
    let fresh = run_prompt("", true);
    assert!(
        fresh.contains("fresh in worktree `fresh`")
            && !fresh.contains("(remove/fresh/cancel)")
            && !fresh.contains("canceled; nothing launched"),
        "{fresh}"
    );
    assert_eq!(wait_for_launch(8).len(), 8);
    assert_eq!(
        std::fs::metadata(&worktree)
            .expect("checkout metadata")
            .ino(),
        checkout_inode
    );
}

#[test]
fn agents_existing_unmanaged_worktree_requires_consent_and_preserves_checkout() {
    require_tmux!();
    if git_missing() {
        return;
    }
    existing_unmanaged_worktree_launch("agents", "claude,claude");
}

#[test]
fn existing_managed_dirty_worktree_refuses_at_terminal_without_prompting() {
    require_tmux!();
    if !git_missing() {
        managed_worktree_prompt(true, "", false, false);
    }
}

#[test]
fn existing_managed_clean_worktree_enters_without_asking() {
    require_tmux!();
    if !git_missing() {
        managed_worktree_prompt(false, "", true, false);
    }
}

#[test]
fn existing_managed_clean_worktree_beside_a_shell_pane_enters_without_asking() {
    require_tmux!();
    if !git_missing() {
        managed_worktree_prompt(false, "", true, true);
    }
}

/// A clean tree another room's repository owns is entered once the cross-repository launch is
/// confirmed, with no entry question, though a pane in the owning room sits in it.
#[test]
fn existing_managed_cross_repo_clean_worktree_enters_after_consent() {
    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    let current_root = env.home_root.join("current");
    std::fs::create_dir_all(&current_root).unwrap();
    for root in [&env.project_root, &current_root] {
        init_repo(root);
        env.record(root);
    }
    env.install_agent_hooks("claude");
    env.rimz()
        .current_dir(&current_root)
        .args(["worktree", "new", "demo"])
        .assert_success_within_timeout("create cross-repo tree");
    let tree = env.home_root.join("current-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    let created_at = rimz::worktree::read_marker_for_worktree(&tree)
        .unwrap()
        .unwrap()
        .created_at;
    let room = env.resolve_workspace(&env.project_root);
    let owning_room = env.resolve_workspace(&current_root);
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let mut command = env.rimz();
    command
        .current_dir(&current_root)
        .args(["--mux", "tmux", "agents", "claude", "-w", "demo"])
        .env("PATH", path_with_front(&agent_bin))
        .env(
            "RIMZ_USER_SHELL",
            crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
        );
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    for workspace in [&room, &owning_room] {
        let mut options = session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        );
        options
            .extra_env
            .extend(command.get_envs().filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
            }));
        server.backend.ensure_session(&options).unwrap();
    }
    server.tmux(&[
        "new-window",
        "-d",
        "-t",
        &owning_room.session_name,
        "-n",
        "holder",
        "-c",
        tree.to_str().unwrap(),
        "sleep 60",
    ]);
    command
        .env(
            rimz::workspace::ENV_WORKSPACE_ID,
            room.workspace_id.as_str(),
        )
        .env(rimz::workspace::ENV_PROJECT_ROOT, &room.project_root);
    let nonterminal = command
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .expect("run nonterminal cross-repo launch");
    let nonterminal_stderr = String::from_utf8_lossy(&nonterminal.stderr);
    assert_eq!(
        nonterminal.status.code(),
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        "{nonterminal_stderr}"
    );
    assert!(
        nonterminal_stderr.contains(&format!("--root {}", current_root.display())),
        "{nonterminal_stderr}"
    );
    let (status, output) = worktree_prompt_output(&env, &command, "y\n");
    let marker = rimz::worktree::read_marker_for_worktree(&tree).unwrap();
    assert!(
        status == Some(true)
            && !output.contains("/fresh/cancel)")
            && output.contains("launching `claude` fresh in worktree `demo`")
            && marker.as_ref().map(|marker| marker.created_at) == Some(created_at),
        "status: {status:?}, original created_at: {created_at}, \
         marker: {marker:?}, output: {output}"
    );
}

#[test]
fn supervised_existing_enters_existing_worktree() {
    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert_success_within_timeout("create tree");
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
    let marker = rimz::worktree::read_marker_for_worktree(&tree)
        .unwrap()
        .unwrap();
    let created_at = marker.created_at;
    let workspace = env.resolve_workspace(&env.project_root);
    let bin = write_failing_agent_shim(&env, "claude", 7);
    let mut command = env.rimz();
    command
        .args([
            "--mux",
            "tmux",
            "agents",
            "claude",
            "ship",
            "-p",
            "-w",
            "demo",
            "--existing",
            "--output-format",
            "json",
            "--timeout",
            "5s",
        ])
        .env("PATH", path_with_front(&bin))
        .env(
            "RIMZ_USER_SHELL",
            crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
        );
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(command.get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server.backend.ensure_session(&options).unwrap();
    let output = command
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let record = serde_json::from_slice::<rimz::store::run::RunRecord>(&output.stdout).ok();
    assert!(
        record.is_some_and(
            |record| Path::new(&record.worktree_path).canonicalize().unwrap()
                == tree.canonicalize().unwrap()
        ) && stderr.contains("launching `claude` fresh in worktree `demo`"),
        "{output:?}"
    );
    assert_eq!(
        rimz::worktree::read_marker_for_worktree(&tree)
            .unwrap()
            .unwrap()
            .created_at,
        created_at
    );
}

fn managed_worktree_prompt(dirty: bool, answer: &str, success: bool, held: bool) {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert_success_within_timeout("create tree");
    let tree = env.home_root.join("project-worktrees/demo");
    crate::common::trust_claude_project(&env, &tree);
    if dirty {
        std::fs::write(tree.join("unfinished.txt"), "keep this\n").unwrap();
    }
    let created_at = rimz::worktree::read_marker_for_worktree(&tree)
        .unwrap()
        .unwrap()
        .created_at;
    let workspace = env.resolve_workspace(&env.project_root);
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let mut command = env.rimz();
    command
        .args(["--mux", "tmux", "agents", "claude", "-w", "demo"])
        .env("PATH", path_with_front(&agent_bin))
        .env(
            "RIMZ_USER_SHELL",
            crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
        );
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(command.get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server.backend.ensure_session(&options).unwrap();
    if held {
        server.tmux(&[
            "new-window",
            "-d",
            "-t",
            &workspace.session_name,
            "-n",
            "holder",
            "-c",
            tree.to_str().unwrap(),
            "sleep 60",
        ]);
    }
    let (status, output) = worktree_prompt_output(&env, &command, answer);
    let marker = rimz::worktree::read_marker_for_worktree(&tree)
        .unwrap()
        .unwrap();
    let rows = env.store().snapshot_cached().unwrap().agents;
    assert!(
        status == Some(success)
            && !output.contains("(fresh/cancel)")
            && !output.contains("(remove/fresh/cancel)")
            && output.contains(if success {
                "launching `claude` fresh in worktree `demo`"
            } else {
                "worktree `demo` has work in progress; launch fresh with `rimz agents claude -w demo --existing`"
            })
            && marker.created_at == created_at
            && rows.is_empty() != success,
        "status: {status:?}, marker: {marker:?}, rows: {rows:?}, output: {output}"
    );
    if dirty {
        assert_eq!(
            std::fs::read_to_string(tree.join("unfinished.txt")).unwrap(),
            "keep this\n"
        );
    }
}

fn worktree_prompt_output(env: &Env, command: &Command, answer: &str) -> (Option<bool>, String) {
    use std::io::{Read, Write};

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 160,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut cmd);
    cmd.args(command.get_args());
    cmd.cwd(command.get_current_dir().unwrap());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        }
    }
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        bytes
    });
    let mut writer = pair.master.take_writer().unwrap();
    writer.write_all(answer.as_bytes()).unwrap();
    writer.flush().unwrap();
    drop(writer);
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(25));
    };
    drop(pair.master);
    let output = String::from_utf8_lossy(&output.join().unwrap()).into_owned();
    (status, output)
}

#[test]
fn teams_existing_unmanaged_worktree_requires_consent_and_preserves_checkout() {
    require_tmux!();
    if git_missing() {
        return;
    }
    existing_unmanaged_worktree_launch("teams", "duo");
}

fn existing_unmanaged_worktree_launch(doorway: &str, spec: &str) {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    let env = Env::new();
    env.install_agent_hooks("claude");
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let worktree = env.home_root.join("project-worktrees/existing");
    git(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "user-owned",
            worktree.to_str().expect("checkout path"),
        ],
    );
    std::fs::write(worktree.join("README.md"), "unfinished work\n").expect("dirty checkout");
    std::fs::write(worktree.join("notes.txt"), "user scratch\n").expect("write scratch");
    let checkout_inode = std::fs::metadata(&worktree)
        .expect("checkout metadata")
        .ino();
    let git_file = std::fs::read(worktree.join(".git")).expect("checkout git pointer");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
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
        "duo",
        "layout: lead+helper\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}\n  - {role: helper, profile: worker}",
        "Complete the work.",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let ready = env.home_root.join("existing-ready");
    std::fs::create_dir(&ready).expect("mkdir readiness records");
    std::fs::write(
        agent_bin.join("claude"),
        format!(
            "#!/bin/bash\nprintf ready > '{}/'$$\nexec -a claude sleep 300\n",
            ready.display()
        ),
    )
    .expect("write cohort sleeping shim");
    let launch_command = || {
        let mut command = env.rimz();
        command
            .env("PATH", path_with_front(&agent_bin))
            .env("RIMZ_USER_SHELL", "/definitely/not/a/shell")
            .args(["--mux", "tmux", doorway, spec, "-w", "existing"]);
        command
    };
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(launch_command().get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server
        .backend
        .ensure_session(&options)
        .expect("ensure room");
    let agents = || {
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("audit agents")
            .agents
    };
    let pane_ids = || {
        server.stdout(&[
            "list-panes",
            "-s",
            "-t",
            &workspace.session_name,
            "-F",
            "#{pane_id}",
        ])
    };
    let original_panes = pane_ids();
    let assert_unmanaged = || {
        assert_eq!(
            std::fs::metadata(&worktree)
                .expect("checkout metadata")
                .ino(),
            checkout_inode
        );
        assert_eq!(
            std::fs::read(worktree.join(".git")).expect("git pointer"),
            git_file
        );
        assert!(
            rimz::worktree::read_marker_for_worktree(&worktree)
                .expect("read marker")
                .is_none()
        );
        git(
            &worktree,
            &["show-ref", "--verify", "refs/heads/user-owned"],
        );
    };
    let assert_dirty_files = || {
        assert_eq!(
            std::fs::read_to_string(worktree.join("README.md")).expect("dirty file"),
            "unfinished work\n"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).expect("scratch file"),
            "user scratch\n"
        );
    };
    let output = launch_command()
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .expect("run nonterminal launch");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        "{stderr}"
    );
    assert!(stderr.contains("rerun in a terminal"), "{stderr}");
    assert!(agents().is_empty());
    assert_eq!(pane_ids(), original_panes);
    assert_unmanaged();
    assert_dirty_files();

    let run_prompt = |answer: &str, expected_code: u32| {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open launch PTY");
        let command = launch_command();
        let mut cmd = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut cmd);
        cmd.args(command.get_args());
        cmd.cwd(&env.project_root);
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            }
        }
        let mut child = pair.slave.spawn_command(cmd).expect("spawn launch prompt");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("prompt reader");
        let output = thread::spawn(move || {
            let mut output = Vec::new();
            let _ = reader.read_to_end(&mut output);
            output
        });
        let mut writer = pair.master.take_writer().expect("prompt writer");
        writer.write_all(answer.as_bytes()).expect("answer prompt");
        writer.flush().expect("flush answer");
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll prompt") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(25));
        };
        drop(pair.master);
        let output =
            String::from_utf8_lossy(&output.join().expect("join prompt reader")).into_owned();
        assert_eq!(
            status
                .as_ref()
                .map(|status| (status.signal(), status.exit_code())),
            Some((None, expected_code)),
            "{output}"
        );
        assert!(output.contains("not RimZ-managed"), "{output}");
        assert!(output.contains("[y/N]"), "{output}");
        output
    };
    let declined_code = u32::from(rimz::launcher::LaunchOutcome::DECLINED_EXIT_CODE);
    for answer in ["no\n", "\n"] {
        let output = run_prompt(answer, declined_code);
        assert!(
            output.contains("Launch aborted; nothing changed."),
            "{output}"
        );
        assert!(agents().is_empty());
        assert_eq!(pane_ids(), original_panes);
        assert_eq!(
            std::fs::read_dir(&ready).expect("read readiness").count(),
            0
        );
        assert_unmanaged();
        assert_dirty_files();
    }

    run_prompt("yes\n", 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let launched = loop {
        let rows = agents();
        if rows.len() == 2 && std::fs::read_dir(&ready).expect("read readiness").count() == 2 {
            break rows;
        }
        assert!(
            Instant::now() < deadline,
            "{doorway} did not launch both agents: {rows:?}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    for agent in &launched {
        assert!(agent.ended_at.is_none());
        if doorway == "teams" {
            assert_eq!(agent.team.as_deref(), Some("duo"));
        }
        let pane = &agent.pane.as_ref().expect("agent pane").pane_id;
        let cwd = server.display(pane.raw(), "#{pane_current_path}");
        assert_eq!(
            Path::new(&cwd).canonicalize().expect("pane cwd"),
            worktree.canonicalize().expect("checkout")
        );
    }
    assert_unmanaged();
    assert_dirty_files();

    let live_panes = pane_ids();
    let relaunch = launch_command()
        .stdin(std::process::Stdio::null())
        .bounded_output()
        .expect("relaunch live unmanaged cohort");
    let stderr = String::from_utf8_lossy(&relaunch.stderr);
    assert!(relaunch.status.success(), "{stderr}");
    let running = if doorway == "teams" {
        format!("{spec}#existing is already running")
    } else {
        "is already running in worktree `existing`".to_owned()
    };
    assert!(stderr.contains(&running), "{stderr}");
    assert_eq!(
        agents().len(),
        launched.len(),
        "must not duplicate the cohort"
    );
    assert_eq!(pane_ids(), live_panes, "must focus the existing panes");

    // Make the checkout clean so dirtiness cannot mask accidental ownership and cleanup.
    std::fs::copy(
        env.project_root.join("README.md"),
        worktree.join("README.md"),
    )
    .expect("restore clean checkout");
    std::fs::remove_file(worktree.join("notes.txt")).expect("remove test scratch");
    server.tmux(&[
        "kill-window",
        "-t",
        &format!("{}:#existing", workspace.session_name),
    ]);
    for agent in &launched {
        wait_for_agent_end_observation(&env, agent.agent_id.as_str());
    }
    let cleanup = env
        .rimz()
        .args(["--mux", "tmux", "worktree", "cleanup"])
        .arg(&worktree)
        .arg("--non-interactive")
        .bounded_output()
        .expect("run cleanup against clean unmanaged checkout");
    assert!(
        cleanup.status.success(),
        "{}",
        String::from_utf8_lossy(&cleanup.stderr)
    );
    assert_unmanaged();
    assert_eq!(
        std::fs::read_to_string(worktree.join("README.md")).expect("retained clean file"),
        "fixture\n"
    );
}

#[test]
fn closing_agent_tab_records_end_and_disposes_clean_worktree() {
    require_tmux!();
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let created = env
        .rimz()
        .args(["worktree", "new", "rimz-clean"])
        .output()
        .expect("spawn worktree new");
    assert!(
        created.status.success(),
        "worktree new failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr),
    );
    let worktree = env.home_root.join("project-worktrees").join("rimz-clean");
    assert!(
        worktree.is_dir(),
        "worktree should exist before agent close"
    );
    let agent_id = "sess-clean-worktree";
    let mut observation =
        AgentLifecycleObservation::new(Some(agent_id.into()), LifecycleSignal::Registered);
    observation.agent_name = Some("rimz-clean".to_owned());
    observation.worktree_path = Some(worktree.display().to_string());
    observation.worktree_branch = Some("rimz-clean".to_owned());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%99"));
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .expect("append registered agent");
    assert_eq!(
        plan_from_env(&env).tabs.len(),
        1,
        "seeded agent should be recoverable",
    );
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .expect("ensure session");
    let agent_bin = write_sleeping_agent_shim(&env, "claude");
    let ready = env.home_root.join("agent-ready-clean");
    let command = tmux_agent_exec_command(&env, &agent_bin, &ready, agent_id, &worktree);
    let (_stub_dir, stub) = sidebar_command_stub();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "#rimz-clean".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: command,
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            after: None,
            sidebar: SidebarPaneOptions {
                runtime: env.runtime_paths(),
                workspace_id: workspace.workspace_id.clone(),
                project_root: workspace.project_root.clone(),
                cwd: worktree.clone(),
                ..sidebar_opts(
                    server._tempdir.path(),
                    &workspace.session_name,
                    stub,
                    Some(160),
                )
            },
        })
        .expect("open agent tab");
    wait_for_path(&ready, "agent shim did not start");
    let target = format!("{}:#rimz-clean", workspace.session_name);
    server.tmux(&["kill-window", "-t", target.as_str()]);
    assert!(
        server
            .backend
            .list_sessions()
            .expect("list sessions")
            .contains(&workspace.session_name),
        "closing one tab must leave the room alive"
    );
    wait_for_agent_end_observation(&env, agent_id);
    assert!(
        plan_from_env(&env).tabs.is_empty(),
        "closed agent is removed from resume plan",
    );
    wait_for_path_absent(
        &worktree,
        "clean worktree was not removed after agent tab close",
    );
}

#[test]
fn failing_close_pane_agent_drops_to_shell() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("config directory");
    std::fs::write(
        config_dir.join("config.toml"),
        "[agents]\nstartup-relaunch-wait = \"0s\"\n",
    )
    .expect("relaunch without delay before checking the dropped shell");
    let workspace = env.resolve_workspace(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    server
        .backend
        .ensure_session(&session_opts(
            &workspace.session_name,
            workspace.workspace_id.clone(),
            &workspace.project_root,
            &workspace.worktree_root,
            Some((160, 40)),
        ))
        .expect("ensure session");
    let agent_bin = write_failing_agent_shim(&env, "codex", 7);
    let command = tmux_failing_agent_exec_command(&env, &agent_bin, "launch_tmux_failure");
    let shell_marker = env.home_root.join("tmux-failure-shell.marker");
    let (_stub_dir, stub) = sidebar_command_stub();
    server
        .backend
        .open_tab(&TabOptions {
            env: Default::default(),
            title: "#rimz-fail".to_owned(),
            panes: LayoutPanes {
                columns: vec![tiled_column(vec![PaneCmd {
                    argv: command,
                    name: None,
                }])],
                focused_pane: 0,
            },
            focus: false,
            after: None,
            sidebar: SidebarPaneOptions {
                runtime: env.runtime_paths(),
                workspace_id: workspace.workspace_id.clone(),
                project_root: workspace.project_root.clone(),
                cwd: workspace.worktree_root.clone(),
                ..sidebar_opts(
                    server._tempdir.path(),
                    &workspace.session_name,
                    stub,
                    Some(160),
                )
            },
        })
        .expect("open agent tab");
    let panes = server.wait_for_panes(&format!("{}:#rimz-fail", workspace.session_name), 1);
    let pane_ids: Vec<PaneId> = panes
        .iter()
        .map(|pane| PaneId::from_parts(MuxName::Tmux, pane.id.clone()))
        .collect();
    assert!(!pane_ids.is_empty(), "expected an agent pane: {panes:?}");
    let (pane_id, capture) = find_pane_with_capture_until(
        &server.backend,
        &pane_ids,
        "rimz agents trim.pruner",
        Duration::from_secs(5),
    );
    assert!(capture.contains("failed to start"), "{capture:?}");
    assert!(capture.contains("rimz agents trim.pruner"), "{capture:?}");
    server
        .backend
        .send_keys(
            &pane_id,
            ANY_SESSION,
            &format!("printf rimz-shell-ready > {}\n", shell_marker.display()),
        )
        .expect("send shell marker command");
    wait_for_path(&shell_marker, "dropped shell did not run marker command");
    let live_pane = list_session_panes(&server, &workspace.session_name)
        .into_iter()
        .find(|pane| pane.pane_id == pane_id)
        .expect("clean startup failure should leave the pane open as a shell");
    assert!(
        live_pane
            .spawn_command
            .as_deref()
            .is_some_and(|command| command.contains("agents exec codex")),
        "tmux should retain the agent wrapper as immutable birth argv: {live_pane:?}",
    );
    let mut snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        workspace.workspace_id,
        Vec::new(),
        jiff::Timestamp::now(),
    );
    snapshot.wired_kinds = vec!["codex".to_owned()];
    let snapshot = snapshot.with_live_panes(vec![live_pane.clone()], None);
    let row = snapshot.rows().next().expect("shell process row");
    assert!(
        row.is_process(),
        "stale birth argv must not synthesize an agent: {row:?}"
    );
    assert_eq!(
        row.name,
        live_pane.command.as_deref().expect("live shell command")
    );
}
