//! Live Zellij test for hibernation: the command finds the exec wrapper by the root pid the
//! presence plugin publishes for its pane, a terminal report leaves the pane asleep, and a refused
//! wake returns to rest until the provider accepts it.

use std::path::Path;
use std::time::{Duration, Instant};

use rimz::agents::AgentStatus;
use rimz::ids::{AgentSessionId, MuxName, PaneId};
use rimz::mux::{LayoutPanes, MuxBackend, PaneCmd, TabOptions, ZellijBackend};

use crate::common::{CommandTimeoutExt, Env, ZellijNamespace, path_with_front, write_path_shim};

use super::support::*;

const REFUSAL: &str = "This session is in Code Mode, which isn't available right now: \
                       couldn't read your organization's settings or policy";

#[test]
fn manual_hibernate_finds_the_wrapper_by_the_plugins_root_pid_and_only_a_key_wakes_it() {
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
         if [ -f \"$RIMZ_TEST_AGENT_READY.refuse\" ]; then\n\
           cat \"$RIMZ_TEST_AGENT_READY.refuse\" >&2\n\
           exit 1\n\
         fi\n\
         printf '%s' \"$$\" > \"$RIMZ_TEST_AGENT_READY\"\n\
         trap 'exit 0' HUP TERM INT\n\
         while :; do sleep 1; done",
    );
    let transcript = env.home_root.join("hibernate-transcript.jsonl");
    std::fs::write(&transcript, "{\"type\":\"assistant\",\"text\":\"ok\"}\n").unwrap();
    let store = env.store();
    let state_paths = env.state_path_for(&env.project_root);
    let runtime = rimz::RuntimePaths::for_state_under(&state_paths, xdg);

    let session = "zellij-hibernate";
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
    let out = env
        .rimz_in_zellij(room.namespace())
        .env("PATH", path_with_front(&agent_bin))
        .args(["--mux", "zellij", "agents", "hibernate", target.as_str()])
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
    assert_eq!(
        rimz::proc::process_liveness(provider_pid, None),
        rimz::proc::ProcessLiveness::Dead,
        "{session}: hibernation must stop the provider"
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
            "{session}: hibernating Zellij pane never rendered the rest screen"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        rest_screen.contains("claude is hibernating")
            && rest_screen.contains("claude session saved")
            && rest_screen.contains("Focus this pane or press any key to wake it."),
        "{session}: unexpected Zellij rest screen:\n{rest_screen}"
    );

    let message = rimz::store::message::MessageRecord::new_for_card(
        workspace.workspace_id.clone(),
        rimz::ids::AgentKind::new_unchecked("claude"),
        agent_id.clone(),
        None,
        "hello after wake".to_owned(),
        rimz::store::message::DeliveryGate::Done,
    );
    store.queue_message(&message, room.name()).unwrap();
    let refuse = env.home_root.join(format!("{session}.ready.refuse"));
    std::fs::write(&refuse, format!("{REFUSAL}\n")).unwrap();
    std::fs::remove_file(&ready).unwrap();
    let own_entry = || {
        rimz::store::hibernate::read(&state_paths)
            .into_iter()
            .find(|entry| entry.agent_id == agent_id)
    };

    backend
        .send_keys(&pane_id, room.name(), "\x1b[?997;1n")
        .expect("send a theme report");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        own_entry().is_some_and(|entry| entry.wake_error.is_none()),
        "{session}: a theme report must not wake the agent"
    );

    backend
        .send_keys(&pane_id, room.name(), "x")
        .expect("send a key");
    let refusal = format!("Claude refused: \"{REFUSAL}\"");
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        let error = own_entry().and_then(|entry| entry.wake_error);
        let screen = backend
            .capture_pane(&pane_id, room.name(), Some(40), false)
            .map(|capture| {
                capture
                    .raw_text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        if error.as_deref() == Some(refusal.as_str())
            && screen.contains("claude is hibernating")
            && screen.contains(&refusal)
        {
            break;
        }
        assert!(
            Instant::now() <= deadline,
            "{session}: the refusal never reached the pane: error={error:?}\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        store
            .list_pending_messages()
            .unwrap()
            .iter()
            .any(|pending| pending.message_id == message.message_id),
        "{session}: the queued message must survive a refused wake"
    );

    std::fs::remove_file(&refuse).unwrap();
    backend
        .send_keys(&pane_id, room.name(), "x")
        .expect("send a second key");
    let resumed = wait_for_pid(&ready);
    std::thread::sleep(Duration::from_millis(500));
    assert_ne!(
        rimz::proc::process_liveness(resumed, None),
        rimz::proc::ProcessLiveness::Dead
    );
    assert_eq!(own_entry(), None, "{session}: the wake must stand");
}

#[test]
fn focus_and_a_waiting_message_retry_a_refused_wake_until_the_provider_starts() {
    const GAP: (&str, &str) = ("RIMZ_TEST_WAKE_RETRY_GAP_MS", "1500");
    const SESSION: &str = "zellij-wake-retry";
    require_zellij!();
    let env = Env::new();
    env.install_agent_hooks("claude");
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = \"host\"\n\n[agents.hibernate]\nenabled = true\n",
    )
    .unwrap();
    let file = |name: &str| env.home_root.join(format!("{SESSION}.{name}"));
    let (ready, refuse, inbox) = (file("ready"), file("refuse"), file("inbox"));
    let transcript = file("jsonl");
    std::fs::write(&transcript, "{\"type\":\"assistant\",\"text\":\"ok\"}\n").unwrap();
    let agent_bin = env.home_root.join("wake-retry-agent-bin");
    write_path_shim(
        &agent_bin,
        "claude",
        &format!(
            "case \"${{1:-}}\" in\n\
               --version) printf '2.1.296 (Claude Code)\\n'; exit 0;;\n\
               auth|login) exit 1;;\n\
             esac\n\
             if [ -f '{refuse}' ]; then cat '{refuse}' >&2; exit 1; fi\n\
             hook() {{\n\
               printf '{{\"hook_event_name\":\"%s\",\"session_id\":\"{SESSION}\",\"transcript_path\":\"{transcript}\",\"cwd\":\"{cwd}\"}}' \"$1\" \
               | RIMZ_AGENT_PID=$$ '{rimz}' hooks feed --source claude >/dev/null 2>&1 || true\n\
             }}\n\
             hook SessionStart\n\
             case \" $* \" in *' --resume '*) ;; *) hook UserPromptSubmit; hook Stop;; esac\n\
             printf '%s' \"$$\" > '{ready}'\n\
             while IFS= read -r line; do\n\
               clean=$(printf '%s' \"$line\" | tr -d '\\r')\n\
               [ -z \"$clean\" ] && continue\n\
               hook UserPromptSubmit\n\
               hook Stop\n\
               printf '%s\\n' \"$clean\" >> '{inbox}'\n\
             done",
            refuse = refuse.display(),
            transcript = transcript.display(),
            cwd = env.project_root.display(),
            rimz = env.rimz_bin().display(),
            ready = ready.display(),
            inbox = inbox.display(),
        ),
    );
    let path = path_with_front(&agent_bin);
    env.write_config(
        &env.project_root,
        &toml::to_string(&serde_json::json!({
            "agents": [{"name": "claude", "env": {"PATH": path.to_str().unwrap()}}],
        }))
        .unwrap(),
    );
    env.rimz()
        .args(["trust", "grant"])
        .assert_success_within_timeout("trust fixture provider PATH");

    let session = env.resolve_workspace(&env.project_root).session_name;
    let room = LiveZellijSession::from_namespace(ZellijNamespace::new(), &session);
    let rimz = || {
        let mut command = env.rimz_in_zellij(room.namespace());
        command
            .env("PATH", &path)
            .env(GAP.0, GAP.1)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "3000")
            .args(["--mux", "zellij"]);
        command
    };
    rimz()
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start a room with a real producer");
    let mut client = AttachedClient::attach_with_lineage(&room, "0123456789abcdef", 200, 50);
    wait_for_human_client_count(room.backend(), &session, 1);
    client.send(b" ");
    let paths = env.state_path_for(&env.project_root);
    let runtime = rimz::RuntimePaths::for_state_under(&paths, room.path());
    let produced = |label: &str| {
        crate::backend::shared_view::wait_frame(
            &runtime,
            |frame| !frame.client_views.is_empty(),
            label,
        );
    };
    produced("attached client");
    let home_pane = crate::backend::popup_mouse::focused_pane(room.backend(), &session);
    rimz()
        .args(["agents", "claude", "--new-tab"])
        .assert_success_within_timeout("launch the agent");
    let store = env.store();
    let agent_id = AgentSessionId::from(SESSION);
    let agent_pane = poll_until(
        SPAWN_TIMEOUT,
        || {
            Ok::<_, String>(
                store
                    .runtime_projection(rimz::RuntimeScope::Audit)
                    .unwrap()
                    .agents
                    .into_iter()
                    .find(|agent| {
                        agent.agent_id == agent_id
                            && agent.turn_ended_at.is_some()
                            && agent.status == AgentStatus::Success
                    })
                    .and_then(|agent| agent.pane),
            )
        },
        Option::is_some,
        "the agent's finished turn",
    )
    .unwrap()
    .pane_id;
    let focus = |pane: &PaneId| room.backend().focus_pane(pane, Some(&session)).unwrap();
    let entry = || {
        rimz::store::hibernate::read(&paths)
            .into_iter()
            .find(|entry| entry.agent_id == agent_id)
    };
    let refusals = || {
        entry()
            .and_then(|entry| entry.wake_retry)
            .map_or(0, |retry| retry.refusals)
    };
    let recoveries = || {
        rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
            .into_iter()
            .filter_map(|record| match record.assist {
                rimz::harness::assist_log::Assist::WakeRecovery { refusals, .. } => Some(refusals),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let await_that = |what: &str, ready: &dyn Fn() -> bool| {
        poll_until(
            SPAWN_TIMEOUT,
            || Ok::<_, String>(ready()),
            |ready| *ready,
            what,
        );
    };
    let hibernate = || {
        poll_until(
            SPAWN_TIMEOUT,
            || {
                focus(&home_pane);
                let output = rimz()
                    .args(["agents", "hibernate", &agent_pane.to_string()])
                    .bounded_output()
                    .unwrap();
                Ok::<_, String>((
                    output.status.success(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ))
            },
            |(done, _)| *done,
            "the agent to hibernate",
        );
        std::fs::remove_file(&ready).unwrap();
        std::fs::write(&refuse, format!("{REFUSAL}\n")).unwrap();
    };

    hibernate();
    focus(&agent_pane);
    await_that("a second refusal while focused", &|| refusals() >= 2);
    focus(&home_pane);
    std::thread::sleep(Duration::from_secs(4));
    let refused = refusals();
    std::fs::remove_file(&refuse).unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        refusals(),
        refused,
        "an unfocused pane with no message must not be retried"
    );
    assert_eq!(recoveries(), [] as [u32; 0]);
    focus(&agent_pane);
    wait_for_pid(&ready);
    await_that("the recovery assist", &|| !recoveries().is_empty());
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(recoveries(), [refused]);
    assert_eq!(entry(), None);

    hibernate();
    let token = "zellij-retried-wake-payload";
    rimz()
        .args(["message", &agent_pane.to_string(), token])
        .assert_success_within_timeout("message to a refused agent");
    await_that("a second refusal with a message waiting", &|| {
        refusals() >= 2
    });
    std::fs::remove_file(&refuse).unwrap();
    let received = || std::fs::read_to_string(&inbox).unwrap_or_default();
    await_that("the message to arrive", &|| received().contains(token));
    await_that("the second recovery assist", &|| recoveries().len() == 2);
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(recoveries().len(), 2);
    assert_eq!(received().matches(token).count(), 1, "{}", received());
    assert_eq!(entry(), None);

    let restart = || {
        std::fs::remove_file(&ready).unwrap_or_default();
        rimz()
            .args(["agents", "restart", &agent_pane.to_string()])
            .bounded_output()
            .unwrap()
    };
    std::fs::write(&refuse, format!("{REFUSAL}\n")).unwrap();
    let output = restart();
    assert!(!output.status.success(), "{output:?}");
    let words = crate::backend::restart_room::words(&output);
    assert!(
        words.contains(REFUSAL) && words.contains(&format!("is asleep in its pane {agent_pane}")),
        "{words}"
    );
    assert_eq!(entry().map(|entry| entry.pane_id), Some(agent_pane.clone()));
    std::fs::remove_file(&refuse).unwrap();
    let output = restart();
    assert!(output.status.success(), "{output:?}");
    wait_for_pid(&ready);
    assert_eq!(entry(), None);
    let panes: Vec<_> = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .filter(|agent| !agent.session_over())
        .map(|agent| (agent.agent_id, agent.pane.map(|pane| pane.pane_id)))
        .collect();
    assert_eq!(panes, [(agent_id, Some(agent_pane))]);
}

#[test]
fn a_team_restart_keeps_the_layout_and_a_refused_seat_sleeps_in_its_pane() {
    require_zellij!();
    let seats = crate::backend::restart_room::RestartRoom::new();
    let env = &seats.env;
    let session = env.resolve_workspace(&env.project_root).session_name;
    let room = LiveZellijSession::from_namespace(ZellijNamespace::new(), &session);
    let path = path_with_front(&seats.agent_bin);
    let rimz = || {
        let mut command = env.rimz_in_zellij(room.namespace());
        command.env("PATH", &path).args(["--mux", "zellij"]);
        command
    };
    rimz()
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start the room");
    let _client = AttachedClient::attach_with_lineage(&room, "0123456789abcdef", 200, 50);
    wait_for_human_client_count(room.backend(), &session, 1);
    seats.a_team_restart_keeps_the_layout(&rimz, &|seat| {
        let listed = expect_list_panes(room.path(), &session);
        let mut panes: Vec<_> = listed
            .panes
            .iter()
            .filter(|pane| !pane.is_plugin)
            .map(|pane| (pane.tab_id, pane.id, format!("{:?}", pane.geometry())))
            .collect();
        let tab = panes
            .iter()
            .find(|(_, id, _)| seat.raw() == format!("terminal_{id}"))
            .unwrap()
            .0;
        panes.retain(|pane| pane.0 == tab);
        panes.sort();
        format!("{panes:?}")
    });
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
