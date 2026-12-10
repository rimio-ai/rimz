//! Live Zellij test for manual hibernation: the command finds the exec wrapper by the root pid
//! the presence plugin publishes for its pane.

use std::path::Path;
use std::time::{Duration, Instant};

use rimz::agents::AgentStatus;
use rimz::ids::{AgentSessionId, MuxName, PaneId};
use rimz::mux::{LayoutPanes, MuxBackend, PaneCmd, TabOptions, ZellijBackend};

use crate::common::{CommandTimeoutExt, Env, ZellijNamespace, path_with_front, write_path_shim};

use super::support::*;

#[test]
fn manual_hibernate_finds_the_wrapper_by_the_plugins_root_pid() {
    require_zellij!();
    let wasm = super::presence::presence_wasm_artifact();
    if !rimz::mux::zellij::capabilities().is_ok_and(|caps| {
        caps.parsed_version
            .is_some_and(|v| v >= rimz::mux::zellij::MIN_ZELLIJ_VERSION)
    }) {
        crate::common::skip("zellij below the presence-plugin floor");
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n\n[agents.hibernate]\nenabled = true\n",
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    let namespace = ZellijNamespace::new();
    super::presence::seed_presence_permissions(namespace.path(), &wasm);
    let room = LiveZellijSession::from_namespace(namespace, workspace.session_name.clone());
    let _client = AttachedClient::create_and_attach(&room, 160, 40);
    let xdg = room.path();
    let backend = ZellijBackend::with_runtime_dir(xdg);
    let (_stub_dir, stub) = sidebar_stub_alive_for(600);
    let mut sidebar = sidebar_opts(room.name(), &env.project_root, stub, 160);
    sidebar.workspace_id = workspace.workspace_id.clone();
    sidebar.runtime = env.runtime_paths();
    // The plugin's helper names the room's runtime dir from this record, as the CLI does.
    publish_room_bin(xdg, &sidebar);
    backend
        .ensure_presence_plugin(&rimz::mux::PresencePluginOptions {
            session_name: room.name().to_owned(),
            workspace_id: workspace.workspace_id.clone(),
            wasm,
            rimz_bin: env.rimz_bin(),
            keymap: Default::default(),
            project_root: env.project_root.clone(),
            session_options: rimz::mux::zellij::zellij_session_options(
                &rimz::config::MultiplexerConfig::default().zellij,
            ),
        })
        .expect("load the presence plugin");

    let agent_bin = env.home_root.join("hibernate-agent-bin");
    write_path_shim(
        &agent_bin,
        "claude",
        "if [ \"$1\" = --version ]; then printf '2.1.296 (Claude Code)\\n'; exit 0; fi\n\
         printf '%s' \"$$\" > \"$RIMZ_TEST_AGENT_READY\"\n\
         trap 'exit 0' HUP TERM INT\n\
         while :; do sleep 1; done",
    );
    let transcript = env.home_root.join("hibernate-transcript.jsonl");
    std::fs::write(&transcript, "{\"type\":\"assistant\",\"text\":\"ok\"}\n").unwrap();
    let store = env.store();
    let state_paths = env.state_path_for(&env.project_root);
    let runtime = rimz::RuntimePaths::for_state_under(&state_paths, xdg);

    for (unload, session) in [
        (false, "zellij-hibernate-swap"),
        (true, "zellij-hibernate-unload"),
    ] {
        let agent_id = AgentSessionId::from(session);
        let ready = env.home_root.join(format!("{session}.ready"));
        let command = zellij_agent_exec_command(
            &env,
            xdg,
            &agent_bin,
            &ready,
            rimz::harness::launch::ExecAction::Resume {
                session_id: session.to_owned(),
                extra_args: Vec::new(),
            },
        );
        let tab_name = format!("#{session}");
        backend
            .open_tab(&TabOptions {
                env: Default::default(),
                title: tab_name.clone(),
                panes: LayoutPanes {
                    columns: vec![tiled_column(vec![PaneCmd {
                        argv: command,
                        name: None,
                    }])],
                    focused_pane: 0,
                },
                focus: false,
                dock_sidebar: false,
                after: None,
                sidebar: sidebar.clone(),
            })
            .expect("open agent tab");
        let provider_pid = wait_for_pid(&ready);
        let work = wait_for_named_work_pane_count(xdg, room.name(), &tab_name, 1);
        let pane_id = PaneId::from_parts(MuxName::Zellij, format!("terminal_{}", work[0].id));
        wait_for_root_pid(&runtime, room.name(), work[0].id);

        for event in ["UserPromptSubmit", "Stop"] {
            let payload = format!(
                "{{\"hook_event_name\":\"{event}\",\"session_id\":\"{session}\",\"prompt\":\"work\",\"transcript_path\":\"{}\",\"cwd\":\"{}\"}}",
                transcript.display(),
                env.project_root.display()
            );
            let mut feed = env.rimz_in_zellij(room.namespace());
            feed.env("RIMZ_AGENT_PID", provider_pid.to_string())
                .args(["hooks", "feed", "--source", "claude"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let _ = env.spawn_payload(feed, &payload).wait();
        }
        let deadline = Instant::now() + SPAWN_TIMEOUT;
        loop {
            let _ = env
                .rimz_in_zellij(room.namespace())
                .args(["hooks", "drain", "--project-root"])
                .arg(&env.project_root)
                .arg("--once")
                .bounded_output();
            let rested = store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .expect("audit projection")
                .agents
                .into_iter()
                .find(|agent| agent.agent_id == agent_id)
                .is_some_and(|agent| {
                    agent.turn_ended_at.is_some() && agent.status == AgentStatus::Success
                });
            if rested {
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "{session}: the agent never completed its turn"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let target = pane_id.to_string();
        let mut args = vec!["--mux", "zellij", "agents", "hibernate", target.as_str()];
        if unload {
            args.push("--unload");
        }
        let out = env
            .rimz_in_zellij(room.namespace())
            .env("PATH", path_with_front(&agent_bin))
            .args(&args)
            .bounded_output()
            .expect("manual hibernate");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("hibernated ("),
            "{session}: manual hibernate failed: stdout={stdout} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let entries = rimz::store::hibernate::read(&state_paths);
        let entry = entries
            .iter()
            .find(|entry| entry.agent_id == agent_id)
            .unwrap_or_else(|| panic!("{session}: no hibernation entry: {entries:?}"));
        assert_eq!(entry.pane_id, pane_id);
        if unload {
            assert_eq!(
                rimz::proc::process_liveness(provider_pid, None),
                rimz::proc::ProcessLiveness::Dead,
                "{session}: the unload must stop the provider"
            );
            let deadline = Instant::now() + SPAWN_TIMEOUT;
            let rest_screen = loop {
                if let Ok(capture) = backend.capture_pane(&pane_id, room.name(), Some(40), false)
                    && capture.raw_text.contains("is hibernating")
                {
                    break capture.raw_text;
                }
                assert!(
                    Instant::now() <= deadline,
                    "{session}: unloaded Zellij pane never rendered the rest screen"
                );
                std::thread::sleep(Duration::from_millis(50));
            };
            assert!(
                rest_screen.contains("claude is hibernating")
                    && rest_screen.contains("claude session saved")
                    && rest_screen.contains("Focus this pane or press any key to wake it."),
                "{session}: unexpected Zellij rest screen:\n{rest_screen}"
            );
        } else if stdout.contains("(swap") {
            // A frozen scope outlives the room, so thaw it before the room goes.
            let thawed = rimz::harness::hibernate::thaw_pane_at(&state_paths, &pane_id);
            assert!(
                matches!(thawed, Ok(rimz::harness::hibernate::Thawed::Thawed { .. })),
                "{session}: {thawed:?}"
            );
        }
    }
}

/// The listing learns a Zellij pane's root pid only from the plugin's cache, which publishes it
/// some time after the pane opens.
fn wait_for_root_pid(runtime: &rimz::disk::paths::RuntimePaths, session: &str, pane: u64) {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    while rimz::mux::zellij::pane_topology::read_pane_topology_cache(runtime, session)
        .and_then(|cache| {
            cache
                .panes
                .into_iter()
                .find(|entry| entry.id == pane && !entry.is_plugin)
        })
        .and_then(|entry| entry.pane_pid)
        .is_none()
    {
        assert!(
            Instant::now() <= deadline,
            "the presence plugin never published the root pid of terminal_{pane}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        if let Some(pid) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(
            Instant::now() <= deadline,
            "agent shim did not start: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}
