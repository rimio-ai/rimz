//! Standing of a workflow `shell` step command: identity stripping across starters and wakes,
//! ancestry suppression under a live agent owner, `MessageSender::System` messages, focus-keeping
//! non-in-place launches carrying the run's workflow automation stamp, nested runs inheriting
//! standing and depth without owing reports, and fail-fast on an unreadable `RIMZ_WORKFLOW_RUN`.

use super::*;
use crate::common::wait::{
    read_loop_run_records, register_agent, register_agent_with_owner, register_calling_agent,
};
use crate::loop_schedule::{run_mark, wait_for_loop_report_after};
use rimz::agents::LaunchParams;
use rimz::harness::schedule::run_log::LoopRunResult;
use rimz::ids::MuxName;
use rimz::pane::{RuntimeOwner, RuntimeOwnerKind};
use rimz::store::message::{HarnessNotice, MessageSender};
use std::time::{Duration, Instant};

const FOREIGN_FIRE: &str = "fire_0190b8172c0070008000000000000009";
const FOREIGN_WORKTREE: &str = "/foreign/waker-checkout";

const DIRTY_IDENTITY: &[(&str, &str)] = &[
    ("RIMZ_CHANNEL", "stale-channel"),
    ("RIMZ_WORKTREE_PATH", FOREIGN_WORKTREE),
    ("RIMZ_AGENT_ID", "launch-session"),
    ("RIMZ_AGENT_KIND", "claude"),
    ("RIMZ_AGENT_NAME", "planner"),
    ("RIMZ_AGENT_PROFILE", "reviewer"),
    ("RIMZ_AGENT_ROLE", "lead"),
    ("RIMZ_AGENT_MODEL", "sonnet"),
    ("RIMZ_AGENT_EFFORT", "high"),
    ("RIMZ_AGENT_BUDGET", "5"),
    ("RIMZ_AGENT_PID", "4242"),
    ("RIMZ_RUN_ID", "run_stale"),
    ("RIMZ_TEAM", "forge"),
    ("RIMZ_LAUNCH_GROUP", "group-1"),
    ("RIMZ_LAUNCH_ORDINAL", "2"),
    ("RIMZ_WORKFLOW_STEP", "9.1"),
    ("RIMZ_ISOLATION", "scoped"),
    ("RIMZ_SANDBOX_HOST_PATHS", "[]"),
    ("RIMZ_HOST_RELAY", "/tmp/fake-relay.sock"),
    ("ZELLIJ_PANE_ID", "7"),
    ("TMUX_PANE", "%7"),
];

const NON_AGENT_DIRTY_IDENTITY: &[(&str, &str)] = &[
    ("RIMZ_CHANNEL", "stale-channel"),
    ("RIMZ_WORKTREE_PATH", FOREIGN_WORKTREE),
    ("RIMZ_RUN_ID", "run_stale"),
    ("RIMZ_TEAM", "forge"),
    ("RIMZ_LAUNCH_GROUP", "group-1"),
    ("RIMZ_LAUNCH_ORDINAL", "2"),
    ("RIMZ_WORKFLOW_STEP", "9.1"),
    ("RIMZ_ISOLATION", "scoped"),
    ("RIMZ_SANDBOX_HOST_PATHS", "[]"),
    ("RIMZ_HOST_RELAY", "/tmp/fake-relay.sock"),
    ("ZELLIJ_PANE_ID", "7"),
    ("TMUX_PANE", "%7"),
];

const FOREIGN_LOOP_WAKER_ENV: &[(&str, &str)] = &[
    ("RIMZ_LOOP_TASK", "foreign-task"),
    ("RIMZ_LOOP_FIRE", FOREIGN_FIRE),
    ("RIMZ_LOOP_TRIGGER", "foreign trigger"),
    ("RIMZ_LOOP_BOOKED_BY", "[{\"kind\":\"claude\"}]"),
    ("RIMZ_LOOP_ON", "{\"when\":\"always\"}"),
    ("RIMZ_WORKFLOW_RUN", "wf_0190b8172c0070008000000000000009"),
];

fn host_mount_ns() -> String {
    rimz::config::Isolation::current_mount_namespace().unwrap_or_else(|| "0:0".to_owned())
}

const AGENT_CALLER_ENV: &[(&str, &str)] = &[
    ("RIMZ_AGENT_ID", "launch-session"),
    ("RIMZ_AGENT_KIND", "claude"),
    ("RIMZ_AGENT_NAME", "planner"),
];

fn live_room() -> Env {
    let env = room();
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "standing",
    );
    env
}

fn write_board(env: &Env, stage: &str) {
    let board = env.project_root.join(".rimz/team/blackboard.md");
    fs::create_dir_all(board.parent().unwrap()).unwrap();
    fs::write(&board, format!("Stage: {stage}\n")).unwrap();
}

fn extract_run_id(text: &str) -> String {
    text.split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("expected a workflow run id in output:\n{text}"))
        .trim_end_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .to_owned()
}

fn wait_until_open_watch(env: &Env, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        let shown = show(env, id);
        let record = &shown["record"];
        if !record["ended"].is_null() {
            panic!("run {id} ended before reaching watch step:\n{shown:#}");
        }
        let open_watch = record["open"]
            .as_object()
            .is_some_and(|open| open.values().any(|step| step["block"] == "watch"));
        if open_watch {
            #[cfg(target_os = "linux")]
            crate::common::wait::wait_for_workflow_run_to_exit(env, id);
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("run {id} did not reach its watch step within 60s");
}

fn wait_for_open_run_of(env: &Env, name: &str, seen: &[String]) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        let output = command(env, &["workflow", "list", "--all", "--json"]);
        assert!(output.status.success(), "{}", text(&output));
        let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
        if let Some(runs) = listed.as_array() {
            for run in runs {
                let Some(id) = run["id"].as_str() else {
                    continue;
                };
                if seen.iter().any(|old| old == id) {
                    continue;
                }
                if run["origin"]["name"] == name {
                    return id.to_owned();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("workflow run for `{name}` did not appear within 60s");
}

#[cfg(unix)]
#[test]
fn a_step_command_drops_inherited_identity_across_starters_and_wakes() {
    let env = live_room();
    register_calling_agent(&env);
    let host_ns = host_mount_ns();

    let probe_cmd = concat!(
        "leaked=''; ",
        "for k in RIMZ_CHANNEL RIMZ_AGENT_ID RIMZ_AGENT_KIND RIMZ_AGENT_NAME ",
        "RIMZ_AGENT_PROFILE RIMZ_AGENT_ROLE RIMZ_AGENT_MODEL RIMZ_AGENT_EFFORT ",
        "RIMZ_AGENT_BUDGET RIMZ_AGENT_PID RIMZ_RUN_ID RIMZ_TEAM RIMZ_LAUNCH_GROUP ",
        "RIMZ_LAUNCH_ORDINAL RIMZ_WORKFLOW_STEP RIMZ_ISOLATION RIMZ_SANDBOX_HOST_PATHS ",
        "RIMZ_HOST_MNT_NS RIMZ_HOST_RELAY ZELLIJ_PANE_ID TMUX_PANE; do ",
        "  eval \"is_set=\\${$k+set}\"; ",
        "  if [ -n \"$is_set\" ]; then leaked=\"$leaked $k\"; fi; ",
        "done; ",
        "loop_extra=''; ",
        "for k in RIMZ_LOOP_TRIGGER RIMZ_LOOP_BOOKED_BY RIMZ_LOOP_ON; do ",
        "  eval \"is_set=\\${$k+set}\"; ",
        "  if [ -n \"$is_set\" ]; then loop_extra=\"$loop_extra $k\"; fi; ",
        "done; ",
        "printf 'leaked=%s|loop_extra=%s|loop_task=%s|loop_fire=%s|wt=%s|run=%s|keep=%s' ",
        "\"$leaked\" \"$loop_extra\" \"${RIMZ_LOOP_TASK-unset}\" \"${RIMZ_LOOP_FIRE-unset}\" ",
        "\"${RIMZ_WORKTREE_PATH-unset}\" \"${RIMZ_WORKFLOW_RUN-}\" \"${RIMZ_USER_KEEP-}\""
    );
    install(
        &env,
        "probe",
        &format!(
            "const first = await shell({{ command: {probe_cmd:?}, timeout: '1m' }})\n\
             await watch({{ when: 'team.stage=Done' }})\n\
             const second = await shell({{ command: {probe_cmd:?}, timeout: '1m' }})\n\
             return {{ first: first.stdout, second: second.stdout }}"
        ),
    );

    let expected_wt = env.project_root.display().to_string();
    let assert_clean_pair = |label: &str,
                             id: &str,
                             expect_task: Option<&str>,
                             expect_start_keep: Option<&str>| {
        let (code, waited) = wait(&env, id, "60s");
        let shown = show(&env, id);
        assert_eq!(code, Some(0), "{label}: {waited}\n{shown:#}");
        let result = &shown["record"]["ended"]["ending"]["result"];
        let first = result["first"].as_str().unwrap_or_default();
        let second = result["second"].as_str().unwrap_or_default();
        let (expected_task, expected_fire) = match expect_task {
            Some(task) => {
                let fire = shown["record"]["starter"]["fire"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{label}: missing starter fire: {shown:#}"));
                assert_ne!(
                    fire, FOREIGN_FIRE,
                    "{label}: task run must keep its own fire, not the waker's"
                );
                (task, fire)
            }
            None => ("unset", "unset"),
        };
        let prefix = format!(
            "leaked=|loop_extra=|loop_task={expected_task}|loop_fire={expected_fire}|wt={expected_wt}|run={id}|"
        );
        assert!(
            first.starts_with(&prefix),
            "{label} start step leaked identity/waker env or wrong worktree:\nexpected prefix: {prefix:?}\nactual:          {first:?}"
        );
        if let Some(expected) = expect_start_keep {
            assert!(
                first.ends_with(&format!("|keep={expected}")),
                "{label} start step lost user env: {first:?}"
            );
        }
        assert_eq!(
            second,
            format!("{prefix}keep=kept-on-wake"),
            "{label} woken step leaked identity/waker env or lost env"
        );
    };

    // 1. Hand starter, started with dirty non-agent env + foreign worktree/view markers and woken
    //    by a callerless waker carrying a foreign loop fire, foreign worktree, and view markers.
    write_board(&env, "Review");
    let hand_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "probe"])
        .envs(NON_AGENT_DIRTY_IDENTITY.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_LOOP_TASK", "foreign-task")
        .env("RIMZ_LOOP_FIRE", FOREIGN_FIRE)
        .env("RIMZ_LOOP_TRIGGER", "foreign trigger")
        .env("RIMZ_LOOP_BOOKED_BY", "[{\"kind\":\"claude\"}]")
        .env("RIMZ_LOOP_ON", "{\"when\":\"always\"}")
        .env("RIMZ_USER_KEEP", "kept-on-start")
        .output()
        .unwrap();
    assert!(hand_out.status.success(), "{}", text(&hand_out));
    let hand_id = extract_run_id(&text(&hand_out));
    wait_until_open_watch(&env, &hand_id);
    write_board(&env, "Done");
    let wake = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "advance", &hand_id])
        .envs(NON_AGENT_DIRTY_IDENTITY.iter().copied())
        .envs(FOREIGN_LOOP_WAKER_ENV.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_USER_KEEP", "kept-on-wake")
        .output()
        .unwrap();
    assert!(wake.status.success(), "{}", text(&wake));
    assert_clean_pair("hand", &hand_id, None, Some("kept-on-start"));

    // 2. Agent starter, started and woken with full dirty identity, foreign fire, and view markers.
    write_board(&env, "Review");
    let agent_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "probe", "--detach"])
        .envs(DIRTY_IDENTITY.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_LOOP_TASK", "foreign-task")
        .env("RIMZ_LOOP_FIRE", FOREIGN_FIRE)
        .env("RIMZ_LOOP_TRIGGER", "foreign trigger")
        .env("RIMZ_LOOP_BOOKED_BY", "[{\"kind\":\"claude\"}]")
        .env("RIMZ_LOOP_ON", "{\"when\":\"always\"}")
        .env("RIMZ_USER_KEEP", "kept-on-start")
        .output()
        .unwrap();
    assert!(agent_out.status.success(), "{}", text(&agent_out));
    let agent_id = extract_run_id(&text(&agent_out));
    wait_until_open_watch(&env, &agent_id);
    write_board(&env, "Done");
    let wake = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "advance", &agent_id])
        .envs(DIRTY_IDENTITY.iter().copied())
        .envs(FOREIGN_LOOP_WAKER_ENV.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_USER_KEEP", "kept-on-wake")
        .output()
        .unwrap();
    assert!(wake.status.success(), "{}", text(&wake));
    assert_clean_pair("agent", &agent_id, None, Some("kept-on-start"));

    // 3. Task starter, fired and woken by a foreign fire carrying extra trigger/booked_by/on keys.
    write_board(&env, "Review");
    let add = command(
        &env,
        &[
            "loop",
            "add",
            "probe-task",
            "--workflow",
            "probe",
            "--cron",
            "0 0 1 1 *",
        ],
    );
    assert!(add.status.success(), "{}", text(&add));
    let fire = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["loop", "run", "probe-task"])
        .envs(DIRTY_IDENTITY.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_LOOP_TRIGGER", "foreign trigger")
        .env("RIMZ_LOOP_BOOKED_BY", "[{\"kind\":\"claude\"}]")
        .env("RIMZ_LOOP_ON", "{\"when\":\"always\"}")
        .output()
        .unwrap();
    assert!(fire.status.success(), "{}", text(&fire));
    let task_id = wait_for_open_run_of(&env, "probe", &[hand_id, agent_id]);
    wait_until_open_watch(&env, &task_id);
    write_board(&env, "Done");
    let wake = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "advance", &task_id])
        .envs(DIRTY_IDENTITY.iter().copied())
        .envs(FOREIGN_LOOP_WAKER_ENV.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns)
        .env("RIMZ_USER_KEEP", "kept-on-wake")
        .output()
        .unwrap();
    assert!(wake.status.success(), "{}", text(&wake));
    assert_clean_pair("task", &task_id, Some("probe-task"), None);
}

#[cfg(unix)]
#[test]
fn a_step_command_under_a_live_agent_owner_resolves_no_caller_and_sends_as_system_while_a_step_agent_resolves_itself()
 {
    let env = room();
    env.install_agent_hooks("claude");
    let pid = std::process::id();
    let owner = RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "owner-session",
        pid,
        rimz::proc::process_start_token(pid),
    );
    register_agent_with_owner(
        &env,
        "owner-session",
        "owner-launch",
        "owner",
        LaunchParams::default(),
        Some(owner),
    );
    let recipient_pane = rimz::ids::PaneId::from_parts(MuxName::Zellij, "terminal_5");
    register_agent(
        &env,
        "recipient-session",
        "recipient-launch",
        "recipient",
        LaunchParams::default(),
    );
    let mut turn_obs = rimz::agents::AgentLifecycleObservation::new(
        Some("recipient-session".into()),
        rimz::agents::LifecycleSignal::TurnStarted { turn_id: None },
    );
    turn_obs.pane_id = Some(recipient_pane.clone());
    env.store()
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: rimz::ids::AgentKind::new_unchecked("claude"),
            event_name: "UserPromptSubmit",
            observation: &turn_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    let pane_fixture = env.write_pane_fixture(&[rimz::pane::PaneRef {
        pane_id: recipient_pane,
        session_name: "rimz-test".to_owned(),
        view_id: Some("tab_1".to_owned()),
        view_kind: Some(rimz::ids::ViewKind::Tab),
        view_name: Some("project".to_owned()),
        title: None,
        is_floating: false,
        command: Some("claude".to_owned()),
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
    }]);
    register_agent(
        &env,
        "step-session",
        "step-launch",
        "step-agent",
        LaunchParams::default(),
    );

    install(
        &env,
        "messenger",
        &format!(
            "await shell({{ command: '{rimz} message @recipient \"from real shell step\"', timeout: '1m' }})\n\
             return 'sent'",
            rimz = env.rimz_bin().display()
        ),
    );

    // Start the run as `@owner` so the real shell step must drop `@owner`'s env and send as System.
    let started = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "messenger", "--detach"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .envs([
            ("RIMZ_AGENT_ID", "owner-launch"),
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_NAME", "owner"),
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started));
    let run_id = extract_run_id(&text(&started));
    let (code, waited) = wait(&env, &run_id, "60s");
    assert_eq!(code, Some(0), "{waited}\n{:#}", show(&env, &run_id));

    // Direct child of the live `@owner` pid with `RIMZ_WORKFLOW_RUN` and no `RIMZ_AGENT_KIND`:
    // ancestry must be suppressed and the message must queue as `MessageSender::System`.
    let step_msg = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["message", "@recipient", "from step under live owner"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_WORKFLOW_RUN", &run_id)
        .output()
        .unwrap();
    assert!(step_msg.status.success(), "{}", text(&step_msg));

    // Direct child with both `RIMZ_WORKFLOW_RUN` and `RIMZ_AGENT_*`: a step agent resolves itself.
    let step_agent_msg = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["message", "@recipient", "from step agent under live owner"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .envs([
            ("RIMZ_WORKFLOW_RUN", run_id.as_str()),
            ("RIMZ_AGENT_ID", "step-launch"),
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_NAME", "step-agent"),
        ])
        .output()
        .unwrap();
    assert!(step_agent_msg.status.success(), "{}", text(&step_agent_msg));

    // Control: a bare child of `@owner` (neither `RIMZ_WORKFLOW_RUN` nor `RIMZ_AGENT_*`) still
    // resolves `@owner` by process ancestry, proving the owner row is live and reachable.
    let bare_msg = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["message", "@recipient", "from bare owner child"])
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .output()
        .unwrap();
    assert!(bare_msg.status.success(), "{}", text(&bare_msg));

    let messages = env.store().list_messages().unwrap();
    let sender_of = |body: &str| -> MessageSender {
        messages
            .iter()
            .find(|message| message.text == body)
            .unwrap_or_else(|| panic!("missing queued message {body:?}; queued={messages:#?}"))
            .sender
            .clone()
    };

    assert_eq!(
        sender_of("from real shell step"),
        MessageSender::System,
        "a real workflow shell step must send as System"
    );
    assert_eq!(
        sender_of("from step under live owner"),
        MessageSender::System,
        "a step command under a live agent owner must suppress ancestry and send as System"
    );
    assert!(
        matches!(
            sender_of("from step agent under live owner"),
            MessageSender::Agent {
                ref agent_id,
                ref name,
                ..
            } if agent_id.as_deref() == Some("step-launch")
                && name.as_deref() == Some("step-agent")
        ),
        "a step agent carrying both RIMZ_WORKFLOW_RUN and RIMZ_AGENT_* must still resolve itself: {:?}",
        sender_of("from step agent under live owner")
    );
    assert!(
        matches!(
            sender_of("from bare owner child"),
            MessageSender::Agent {
                ref agent_id,
                ref name,
                ..
            } if agent_id.as_deref() == Some("owner-launch")
                && name.as_deref() == Some("owner")
        ),
        "control: bare process descending from `@owner` should resolve `@owner` by ancestry: {:?}",
        sender_of("from bare owner child")
    );
}

#[cfg(unix)]
#[test]
fn a_step_command_launch_keeps_focus_and_never_execs_in_place() {
    let env = room();
    register_calling_agent(&env);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);

    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        env.store().runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .unwrap(),
    );

    let shims = env.home_root.join("step-launch-shims");
    let in_place_marker = env.home_root.join("execd-in-place");
    crate::common::write_path_shim(
        &shims,
        "claude",
        &format!(
            "if [ \"$1\" = --version ]; then echo 'claude 9.0.0'; exit 0; fi\n\
             printf 'in-place' > {:?}\n",
            in_place_marker.display().to_string()
        ),
    );
    let shell = crate::common::write_fake_login_shell(&env, "rimz-step-launch-sh", &[]);
    let presence = env.project_root.join("presence.wasm");
    fs::write(&presence, b"test-presence").unwrap();

    install(
        &env,
        "launcher",
        &format!(
            "const step = await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"work from step\" && printf step-continued', timeout: '1m' }})\n\
             return step.stdout",
            shims = shims.display().to_string(),
            rimz = env.rimz_bin().display().to_string(),
        ),
    );

    for (label, as_agent) in [("hand", false), ("agent", true)] {
        let log = env.home_root.join(format!("mux-{label}.log"));
        let _ = fs::remove_file(&log);
        let _ = fs::remove_file(&in_place_marker);

        let mut cmd = env.rimz();
        cmd.current_dir(&env.project_root)
            .args(if as_agent {
                &["workflow", "run", "launcher", "--detach"][..]
            } else {
                &["workflow", "run", "launcher"][..]
            })
            .env("SHELL", &shell)
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_TEST_ZELLIJ_LOG", &log)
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
        if as_agent {
            cmd.envs(AGENT_CALLER_ENV.iter().copied());
        }
        let started = cmd.output().unwrap();
        assert!(started.status.success(), "{label}: {}", text(&started));
        let id = extract_run_id(&text(&started));
        let (code, waited) = wait(&env, &id, "60s");
        let shown = show(&env, &id);
        assert_eq!(code, Some(0), "{label}: {waited}\n{shown:#}");
        let stdout = shown["record"]["ended"]["ending"]["result"]
            .as_str()
            .unwrap_or_default();
        assert!(
            stdout.contains("step-continued"),
            "{label}: step command did not continue after launch (exec'd in place?): {stdout:?}"
        );
        assert!(
            !in_place_marker.exists(),
            "{label}: agent wrapper was exec'd in place of the step command"
        );
        let trace = fs::read_to_string(&log).unwrap_or_default();
        let new_tab = trace
            .lines()
            .find(|line| line.split('\t').any(|arg| arg == "new-tab"));
        assert!(
            new_tab.is_some(),
            "{label}: expected new-tab placement with no launching pane, got trace:\n{trace}"
        );
        assert!(
            new_tab.unwrap().split('\t').any(|arg| arg == "--no-focus"),
            "{label}: step command launch must keep user focus (--no-focus), got trace:\n{trace}"
        );
        assert!(
            !trace.split_whitespace().any(|arg| matches!(
                arg,
                "new-pane" | "go-to-tab" | "focus-pane-id" | "move-focus"
            )),
            "{label}: step command launch must neither split a pane nor move focus:\n{trace}"
        );
    }
    let launched: Vec<_> = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .filter(|agent| agent.launch_id.as_deref() != Some("launch-session"))
        .collect();
    assert_eq!(
        launched.len(),
        2,
        "expected one launched agent per starter: {launched:#?}"
    );
    let expected_stamp = Some(rimz::agents::Automation::Workflow {
        workflow: "launcher".to_owned(),
        step: "shell".to_owned(),
        depth: Some(0),
    });
    for agent in &launched {
        assert_eq!(
            agent.automation, expected_stamp,
            "step command launch must carry the run's workflow automation stamp: {agent:#?}"
        );
        assert_eq!(
            agent.launched_by, None,
            "step command launch must resolve no calling agent: {agent:#?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_step_command_launch_carries_workflow_automation_and_bounds_depth_chain() {
    let env = room();
    let workspace = env.resolve_workspace(&env.project_root);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\nmax-workflow-depth = 2\n",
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
        "squad",
        "layout: lead\nleader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::room::seed_live_zellij_room(
        env.store().runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .unwrap(),
    );

    let shims = env.home_root.join("depth-chain-shims");
    crate::common::write_path_shim(
        &shims,
        "claude",
        "if [ \"$1\" = --version ]; then echo 'claude 9.0.0'; exit 0; fi\nexit 0\n",
    );
    let shell = crate::common::write_fake_login_shell(&env, "rimz-depth-chain-sh", &[]);
    let presence = env.project_root.join("presence.wasm");
    fs::write(&presence, b"test-presence").unwrap();
    let mux_log = env.home_root.join("depth-chain-mux.log");
    let zellij_bin = crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace"));
    let sessions_list = format!("{} [Created 1s ago]\n", workspace.session_name);
    let apply_mux_env = |cmd: &mut std::process::Command| {
        cmd.env("SHELL", &shell)
            .env("RIMZ_ZELLIJ_BIN", &zellij_bin)
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_TEST_ZELLIJ_LOG", &mux_log)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &sessions_list)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            );
    };

    let shims_str = shims.display().to_string();
    let rimz_str = env.rimz_bin().display().to_string();
    install(&env, "leaf", "return 'leaf-ok'");
    install(
        &env,
        "doors",
        &format!(
            "await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"supervised\" --stay false', timeout: '1m' }})\n\
             await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"layout\"', timeout: '1m' }})\n\
             await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij teams launch squad', timeout: '1m' }})\n\
             return 'doors-ok'",
            shims = shims_str,
            rimz = rimz_str,
        ),
    );
    install(
        &env,
        "chain-step",
        &format!(
            "await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"chain\" --stay false', timeout: '1m' }})\n\
             return 'chain-ok'",
            shims = shims_str,
            rimz = rimz_str,
        ),
    );
    install(
        &env,
        "woken-chain",
        &format!(
            "await watch({{ when: 'team.stage=Done', timeout: '1m' }})\n\
             await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"woken\" --stay false', timeout: '1m' }})\n\
             return 'woken-ok'",
            shims = shims_str,
            rimz = rimz_str,
        ),
    );
    install(
        &env,
        "task-chain",
        &format!(
            "await shell({{ command: 'PATH={shims:?}:$PATH {rimz:?} --mux zellij agents claude \"from-task\" --stay false', timeout: '1m' }})\n\
             return 'task-ok'",
            shims = shims_str,
            rimz = rimz_str,
        ),
    );

    let audit_agents = |env: &Env| {
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
    };

    // 1. All three launch doors (supervised `--stay false`, layout `agents`, team `teams launch`)
    //    stamp `Automation::Workflow` for the calling run.
    let mut cmd = env.rimz();
    cmd.current_dir(&env.project_root)
        .args(["workflow", "run", "doors"]);
    apply_mux_env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "doors start: {}", text(&out));
    let doors_run = extract_run_id(&text(&out));
    let (code, waited) = wait(&env, &doors_run, "60s");
    let doors_shown = show(&env, &doors_run);
    let doors_step_log = doors_shown["steps"][0]["failure"]["output"]
        .as_str()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    assert_eq!(
        code,
        Some(0),
        "doors wait: {waited}\nstep log:\n{doors_step_log}\n{doors_shown:#}"
    );
    let door_agents = audit_agents(&env);
    assert_eq!(
        door_agents.len(),
        3,
        "expected supervised, layout, and team launches: {door_agents:#?}"
    );
    let expected_doors = Some(rimz::agents::Automation::Workflow {
        workflow: "doors".to_owned(),
        step: "shell".to_owned(),
        depth: Some(0),
    });
    for agent in &door_agents {
        assert_eq!(
            agent.automation, expected_doors,
            "every launch door from a step command must stamp Workflow automation: {agent:#?}"
        );
        assert_eq!(agent.launched_by, None, "{agent:#?}");
        assert_eq!(agent.parent_agent_id, None, "{agent:#?}");
    }
    assert!(
        door_agents
            .iter()
            .any(|agent| agent.team.as_deref() == Some("squad")),
        "expected team seat row for `squad`: {door_agents:#?}"
    );

    // 2. Full depth chain: step (depth 0) -> agent -> workflow (depth 1) -> agent -> workflow
    //    (depth 2) -> agent -> workflow (depth 3 REFUSED at max-workflow-depth = 2).
    let mut seen_ids: std::collections::HashSet<String> = door_agents
        .iter()
        .filter_map(|agent| agent.launch_id.as_ref().map(|id| id.as_str().to_owned()))
        .collect();
    let newest_launch = |env: &Env, seen: &mut std::collections::HashSet<String>| {
        let added: Vec<_> = audit_agents(env)
            .into_iter()
            .filter(|agent| {
                agent
                    .launch_id
                    .as_ref()
                    .is_some_and(|id| !seen.contains(id.as_str()))
            })
            .collect();
        assert_eq!(
            added.len(),
            1,
            "expected one new launched agent: {added:#?}"
        );
        let agent = added.into_iter().next().unwrap();
        seen.insert(agent.launch_id.as_ref().unwrap().as_str().to_owned());
        agent
    };

    let mut cmd = env.rimz();
    cmd.current_dir(&env.project_root)
        .args(["workflow", "run", "chain-step"]);
    apply_mux_env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "chain depth 0: {}", text(&out));
    let depth0_run = extract_run_id(&text(&out));
    let (code, waited) = wait(&env, &depth0_run, "60s");
    assert_eq!(code, Some(0), "chain depth 0 wait: {waited}");
    assert_eq!(show(&env, &depth0_run)["record"]["depth"], json!(0));
    let agent0 = newest_launch(&env, &mut seen_ids);
    assert_eq!(
        agent0.automation,
        Some(rimz::agents::Automation::Workflow {
            workflow: "chain-step".to_owned(),
            step: "shell".to_owned(),
            depth: Some(0),
        })
    );

    let mut cmd = env.rimz();
    cmd.current_dir(&env.project_root)
        .args(["workflow", "run", "chain-step", "--detach"])
        .env("RIMZ_AGENT_ID", agent0.launch_id.as_ref().unwrap().as_str())
        .env("RIMZ_AGENT_KIND", "claude");
    apply_mux_env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "depth 1 below max-workflow-depth=2 must succeed: {}",
        text(&out)
    );
    let depth1_run = extract_run_id(&text(&out));
    let (code, waited) = wait(&env, &depth1_run, "60s");
    assert_eq!(code, Some(0), "chain depth 1 wait: {waited}");
    assert_eq!(show(&env, &depth1_run)["record"]["depth"], json!(1));
    let agent1 = newest_launch(&env, &mut seen_ids);
    assert_eq!(
        agent1.automation,
        Some(rimz::agents::Automation::Workflow {
            workflow: "chain-step".to_owned(),
            step: "shell".to_owned(),
            depth: Some(1),
        })
    );

    let mut cmd = env.rimz();
    cmd.current_dir(&env.project_root)
        .args(["workflow", "run", "chain-step", "--detach"])
        .env("RIMZ_AGENT_ID", agent1.launch_id.as_ref().unwrap().as_str())
        .env("RIMZ_AGENT_KIND", "claude");
    apply_mux_env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "depth 2 at max-workflow-depth=2 must succeed: {}",
        text(&out)
    );
    let depth2_run = extract_run_id(&text(&out));
    let (code, waited) = wait(&env, &depth2_run, "60s");
    assert_eq!(code, Some(0), "chain depth 2 wait: {waited}");
    assert_eq!(show(&env, &depth2_run)["record"]["depth"], json!(2));
    let agent2 = newest_launch(&env, &mut seen_ids);
    assert_eq!(
        agent2.automation,
        Some(rimz::agents::Automation::Workflow {
            workflow: "chain-step".to_owned(),
            step: "shell".to_owned(),
            depth: Some(2),
        })
    );

    let runs_before_refusal = homes(&env);
    let refused = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "leaf", "--detach"])
        .env("RIMZ_AGENT_ID", agent2.launch_id.as_ref().unwrap().as_str())
        .env("RIMZ_AGENT_KIND", "claude")
        .output()
        .unwrap();
    let refused_text = text(&refused);
    assert!(
        !refused.status.success()
            && refused_text.contains(
                "this run would sit 3 deep, past [agents] max-workflow-depth = 2; nothing was started"
            ),
        "depth 3 past max-workflow-depth=2 must refuse with exact depth error:\n{refused_text}"
    );
    assert_eq!(
        homes(&env),
        runs_before_refusal,
        "refused depth-3 start must create no workflow run"
    );

    // 3. A woken step command (after watch wake with dirty waker env) stamps identically.
    write_board(&env, "Todo");
    let woken_run = start(&env, "woken-chain");
    wait_until_open_watch(&env, &woken_run);
    write_board(&env, "Done");
    let host_ns = host_mount_ns();
    let mut wake_cmd = env.rimz();
    wake_cmd
        .current_dir(&env.project_root)
        .args(["workflow", "advance", &woken_run])
        .envs(NON_AGENT_DIRTY_IDENTITY.iter().copied())
        .envs(FOREIGN_LOOP_WAKER_ENV.iter().copied())
        .env("RIMZ_HOST_MNT_NS", &host_ns);
    apply_mux_env(&mut wake_cmd);
    let wake_out = wake_cmd.output().unwrap();
    assert!(
        wake_out.status.success(),
        "woken advance: {}",
        text(&wake_out)
    );
    let (code, waited) = wait(&env, &woken_run, "60s");
    assert_eq!(code, Some(0), "woken wait: {waited}");
    let woken_agent = newest_launch(&env, &mut seen_ids);
    assert_eq!(
        woken_agent.automation,
        Some(rimz::agents::Automation::Workflow {
            workflow: "woken-chain".to_owned(),
            step: "shell".to_owned(),
            depth: Some(0),
        })
    );

    // 4. A task-started workflow's step command carries both RIMZ_WORKFLOW_RUN and RIMZ_LOOP_FIRE;
    //    its launched agent must stamp Automation::Workflow (not Automation::Loop) so depth holds.
    let add = command(
        &env,
        &[
            "loop",
            "add",
            "task-stamp",
            "--workflow",
            "task-chain",
            "--cron",
            "0 0 1 1 *",
        ],
    );
    assert!(add.status.success(), "{}", text(&add));
    let before_task = run_mark(&env, "task-stamp");
    let mut fire_cmd = env.rimz();
    fire_cmd
        .current_dir(&env.project_root)
        .args(["loop", "run", "task-stamp"]);
    apply_mux_env(&mut fire_cmd);
    let fire_out = fire_cmd.output().unwrap();
    assert!(
        fire_out.status.success(),
        "loop run task-stamp: {}",
        text(&fire_out)
    );
    let report = wait_for_loop_report_after(&env, "task-stamp", before_task);
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
    let task_agent = newest_launch(&env, &mut seen_ids);
    assert_eq!(
        task_agent.automation,
        Some(rimz::agents::Automation::Workflow {
            workflow: "task-chain".to_owned(),
            step: "shell".to_owned(),
            depth: Some(0),
        }),
        "task-started workflow step command must stamp Workflow, not Loop: {task_agent:#?}"
    );
    let task_child_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "leaf", "--detach"])
        .env(
            "RIMZ_AGENT_ID",
            task_agent.launch_id.as_ref().unwrap().as_str(),
        )
        .env("RIMZ_AGENT_KIND", "claude")
        .output()
        .unwrap();
    assert!(task_child_out.status.success(), "{}", text(&task_child_out));
    let task_child_id = extract_run_id(&text(&task_child_out));
    assert_eq!(
        show(&env, &task_child_id)["record"]["depth"],
        json!(1),
        "workflow started by agent from task-started workflow step must sit at depth 1"
    );

    // 5. Fail-fast when RIMZ_WORKFLOW_RUN is malformed or names no readable run on both launch
    //    doors.
    let agents_before_fail = audit_agents(&env).len();
    let unknown_id = "wf_0190b8172c0070008000000000000099";
    for (door, args) in [
        (
            "layout",
            vec!["--mux", "zellij", "agents", "claude", "should fail"],
        ),
        (
            "supervised",
            vec![
                "--mux",
                "zellij",
                "agents",
                "claude",
                "should fail",
                "--stay",
                "false",
            ],
        ),
    ] {
        for (kind, value, expected) in [
            ("malformed", "not-a-run-id", "RIMZ_WORKFLOW_RUN"),
            ("unknown", unknown_id, unknown_id),
        ] {
            let mut fail_cmd = env.rimz();
            fail_cmd
                .current_dir(&env.project_root)
                .args(&args)
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        shims.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .env("RIMZ_WORKFLOW_RUN", value);
            apply_mux_env(&mut fail_cmd);
            let output = fail_cmd.output().unwrap();
            let combined = text(&output);
            assert!(
                !output.status.success() && combined.contains(expected),
                "{door}/{kind}: unreadable RIMZ_WORKFLOW_RUN must fail fast naming {expected}:\n{combined}"
            );
        }
    }
    assert_eq!(
        audit_agents(&env).len(),
        agents_before_fail,
        "fail-fast launch refusals must record no agent row"
    );
}

#[cfg(unix)]
#[test]
fn a_nested_run_from_a_step_command_inherits_standing_depth_and_owes_no_report() {
    let env = live_room();
    register_calling_agent(&env);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nmax-workflow-depth = 1\n",
    )
    .unwrap();

    // A path-only workflow outside `~/.rimz/workflows/`: only a Hand-started chain may start it.
    let local_dir = env.project_root.join("local-flow");
    fs::create_dir_all(&local_dir).unwrap();
    fs::write(
        local_dir.join("workflow.js"),
        "export const meta = { name: 'local-flow', description: 'path workflow' }\nexport default async function () { return 'local-ok' }\n",
    )
    .unwrap();

    install(&env, "leaf", "return 'leaf-ok'");

    let rimz_bin = env.rimz_bin().display().to_string();
    install(
        &env,
        "middle",
        &format!(
            "const attempt = await shell({{ command: '{rimz} workflow run leaf 2>&1; printf \"\\nEXIT=%s|FIRE=%s\" \"$?\" \"${{RIMZ_LOOP_FIRE-}}\"', timeout: '1m' }})\n\
             return attempt.stdout",
            rimz = rimz_bin
        ),
    );

    let parent_script = format!(
        r#"const pathAttempt = await shell({{
  command: 'out=$({rimz} workflow run {local} 2>&1); rc=$?; printf "RC=%s|OUT=%s" "$rc" "$out"',
  timeout: '1m'
}})
const childStart = await shell({{
  command: '{rimz} workflow run middle',
  timeout: '1m'
}})
const childId = childStart.stdout.split(/\s+/).find((w) => w.startsWith('wf_'))
if (!childId) throw new Error('missing child id: ' + childStart.stdout)
await shell({{
  command: '{rimz} workflow wait ' + childId + ' --timeout 60s',
  timeout: '1m'
}})
return {{ path: pathAttempt.stdout, child: childId }}"#,
        rimz = rimz_bin,
        local = local_dir.display(),
    );
    install(&env, "parent", &parent_script);

    // 1. Hand chain: path start allowed, depth 1, parent_run set, report false, depth 2 refused.
    let hand_parent = start(&env, "parent");
    let (code, waited) = wait(&env, &hand_parent, "60s");
    let hand_shown = show(&env, &hand_parent);
    assert_eq!(code, Some(0), "hand chain: {waited}\n{hand_shown:#}");
    let hand_res = &hand_shown["record"]["ended"]["ending"]["result"];
    let path_out = hand_res["path"].as_str().unwrap_or_default();
    assert!(
        path_out.starts_with("RC=0|"),
        "hand chain must allow path start: {path_out}"
    );
    let hand_local_child = extract_run_id(path_out);
    let (code, waited) = wait(&env, &hand_local_child, "60s");
    assert_eq!(code, Some(0), "hand local child: {waited}");
    let hand_local_record = &show(&env, &hand_local_child)["record"];
    assert_eq!(hand_local_record["starter"], json!({"by": "hand"}));
    assert_eq!(hand_local_record["parent_run"], json!(hand_parent));
    assert_eq!(hand_local_record["depth"], json!(1));
    assert_eq!(hand_local_record["report"], json!(false));

    let hand_middle = hand_res["child"].as_str().unwrap().to_owned();
    let hand_middle_record = &show(&env, &hand_middle)["record"];
    assert_eq!(hand_middle_record["starter"], json!({"by": "hand"}));
    assert_eq!(hand_middle_record["parent_run"], json!(hand_parent));
    assert_eq!(hand_middle_record["depth"], json!(1));
    assert_eq!(hand_middle_record["report"], json!(false));
    let hand_middle_out = hand_middle_record["ended"]["ending"]["result"]
        .as_str()
        .unwrap_or_default();
    assert!(
        hand_middle_out.contains("past [agents] max-workflow-depth = 1")
            && hand_middle_out.contains("EXIT=1|"),
        "hand chain depth 2 must be refused: {hand_middle_out}"
    );

    // 2. Agent chain: path start refused, copied Starter::Agent, depth 1, parent_run set, report
    //    false, depth 2 refused, only parent's WORKFLOW_REPORT delivered to `@planner`.
    let agent_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "parent"])
        .envs(AGENT_CALLER_ENV.iter().copied())
        .output()
        .unwrap();
    assert!(agent_out.status.success(), "{}", text(&agent_out));
    let agent_parent = extract_run_id(&text(&agent_out));
    let (code, waited) = wait(&env, &agent_parent, "60s");
    let agent_shown = show(&env, &agent_parent);
    assert_eq!(code, Some(0), "agent chain: {waited}\n{agent_shown:#}");
    let agent_parent_record = &agent_shown["record"];
    let agent_res = &agent_parent_record["ended"]["ending"]["result"];
    let agent_path_out = agent_res["path"].as_str().unwrap_or_default();
    assert!(
        !agent_path_out.starts_with("RC=0|") && agent_path_out.contains("installed"),
        "agent chain must refuse path start: {agent_path_out}"
    );
    let agent_middle = agent_res["child"].as_str().unwrap().to_owned();
    let agent_middle_record = &show(&env, &agent_middle)["record"];
    assert_eq!(
        agent_middle_record["starter"], agent_parent_record["starter"],
        "nested run must copy calling run's Agent starter"
    );
    assert_eq!(agent_middle_record["parent_run"], json!(agent_parent));
    assert_eq!(agent_middle_record["depth"], json!(1));
    assert_eq!(agent_middle_record["report"], json!(false));
    let agent_middle_out = agent_middle_record["ended"]["ending"]["result"]
        .as_str()
        .unwrap_or_default();
    assert!(
        agent_middle_out.contains("past [agents] max-workflow-depth = 1")
            && agent_middle_out.contains("EXIT=1|"),
        "agent chain depth 2 must be refused: {agent_middle_out}"
    );

    #[cfg(target_os = "linux")]
    {
        crate::common::wait::wait_for_workflow_run_to_exit(&env, &agent_parent);
        crate::common::wait::wait_for_workflow_run_to_exit(&env, &agent_middle);
    }

    // Resume of a nested Agent-chain run must still report to nobody.
    let release = env.home_root.join("resume-release");
    install(
        &env,
        "fail-once",
        &format!(
            "await shell({{ command: 'test -e {release:?}', timeout: '1m' }})\nreturn 'recovered'",
            release = release.display().to_string()
        ),
    );
    install(
        &env,
        "parent-resume",
        &format!(
            "const s = await shell({{ command: '{rimz} workflow run fail-once', timeout: '1m' }})\n\
             const id = s.stdout.split(/\\s+/).find((w) => w.startsWith('wf_'))\n\
             await shell({{ command: '{rimz} workflow wait ' + id + ' --timeout 60s || true', timeout: '1m' }})\n\
             return id",
            rimz = rimz_bin
        ),
    );
    let pr_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "parent-resume"])
        .envs(AGENT_CALLER_ENV.iter().copied())
        .output()
        .unwrap();
    assert!(pr_out.status.success(), "{}", text(&pr_out));
    let pr_parent = extract_run_id(&text(&pr_out));
    let (code, waited) = wait(&env, &pr_parent, "60s");
    assert_eq!(code, Some(0), "parent-resume: {waited}");
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &pr_parent);
    let pr_child = show(&env, &pr_parent)["record"]["ended"]["ending"]["result"]
        .as_str()
        .unwrap()
        .to_owned();
    let pr_child_failed = &show(&env, &pr_child)["record"];
    assert_eq!(pr_child_failed["ended"]["ending"]["state"], "failed");
    assert_eq!(
        pr_child_failed["starter"]["detach"],
        json!(false),
        "attached parent-resume must pass Starter::Agent {{ detach: false }} to nested child: {pr_child_failed:#}"
    );
    fs::write(&release, "go").unwrap();
    let resumed = command(&env, &["workflow", "resume", &pr_child]);
    assert!(resumed.status.success(), "{}", text(&resumed));
    let (code, waited) = wait(&env, &pr_child, "60s");
    assert_eq!(code, Some(0), "resumed child: {waited}");
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &pr_child);
    assert_eq!(show(&env, &pr_child)["record"]["report"], json!(false));

    let reports: Vec<String> = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .filter(|message| {
            matches!(
                message.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::WorkflowReport
                }
            )
        })
        .map(|message| message.text)
        .collect();
    assert_eq!(
        reports.len(),
        2,
        "only the two attached parent runs owe WORKFLOW_REPORTs; nested and resumed-nested runs owe none: {reports:#?}"
    );
    assert!(
        reports
            .iter()
            .any(|text| text.starts_with(&format!("workflow run {agent_parent} ")))
            && reports
                .iter()
                .any(|text| text.starts_with(&format!("workflow run {pr_parent} "))),
        "expected reports for {agent_parent} and {pr_parent} alone: {reports:#?}"
    );
    assert!(
        reports.iter().all(|text| {
            !text.starts_with(&format!("workflow run {agent_middle} "))
                && !text.starts_with(&format!("workflow run {pr_child} "))
        }),
        "nested or resumed-nested run must never send a WORKFLOW_REPORT: {reports:#?}"
    );

    // 3. Task chain: path start refused, copied Starter::Task (including fire vars), depth 1,
    //    parent_run set, report false, depth 2 refused, and child neither settles nor
    //    double-reports the calling run's fire.
    let add = command(
        &env,
        &[
            "loop",
            "add",
            "nested-task",
            "--workflow",
            "parent",
            "--cron",
            "0 0 1 1 *",
        ],
    );
    assert!(add.status.success(), "{}", text(&add));
    let before = run_mark(&env, "nested-task");
    let fire = command(&env, &["loop", "run", "nested-task"]);
    assert!(fire.status.success(), "{}", text(&fire));
    let report = wait_for_loop_report_after(&env, "nested-task", before);
    assert_eq!(report.result, LoopRunResult::Completed, "{report:?}");
    let task_parent = report
        .run_id
        .clone()
        .unwrap_or_else(|| panic!("task report must name parent run: {report:?}"));
    let task_parent_record = &show(&env, &task_parent)["record"];
    assert_eq!(
        task_parent_record["origin"],
        json!({"name": "parent"}),
        "fire report must name the parent run, not the nested child: {task_parent_record:#}"
    );
    assert!(
        task_parent_record["parent_run"].is_null(),
        "parent run must have no parent_run: {task_parent_record:#}"
    );
    let task_res = &task_parent_record["ended"]["ending"]["result"];
    let task_path_out = task_res["path"].as_str().unwrap_or_default();
    assert!(
        !task_path_out.starts_with("RC=0|") && task_path_out.contains("installed"),
        "task chain must refuse path start: {task_path_out}"
    );
    let task_middle = task_res["child"].as_str().unwrap().to_owned();
    let task_middle_record = &show(&env, &task_middle)["record"];
    assert_eq!(
        task_middle_record["starter"], task_parent_record["starter"],
        "nested run must copy calling run's Task starter"
    );
    assert_eq!(task_middle_record["parent_run"], json!(task_parent));
    assert_eq!(task_middle_record["depth"], json!(1));
    assert_eq!(task_middle_record["report"], json!(false));
    let task_fire_id = task_parent_record["starter"]["fire"].as_str().unwrap();
    let task_middle_out = task_middle_record["ended"]["ending"]["result"]
        .as_str()
        .unwrap_or_default();
    assert!(
        task_middle_out.contains("past [agents] max-workflow-depth = 1")
            && task_middle_out.contains("EXIT=1|")
            && task_middle_out.contains(&format!("FIRE={task_fire_id}")),
        "task chain child must inherit fire env and refuse depth 2: {task_middle_out}"
    );

    #[cfg(target_os = "linux")]
    {
        crate::common::wait::wait_for_workflow_run_to_exit(&env, &task_parent);
        crate::common::wait::wait_for_workflow_run_to_exit(&env, &task_middle);
    }
    let task_rows: Vec<_> = read_loop_run_records(&env)
        .into_iter()
        .filter(|row| row.task == "nested-task")
        .collect();
    assert_eq!(
        task_rows.len(),
        1,
        "nested child must not double-report parent's fire: {task_rows:#?}"
    );
    assert_eq!(
        task_rows[0].run_id.as_deref(),
        Some(task_parent.as_str()),
        "fire report row must name parent run: {task_rows:#?}"
    );
}

#[cfg(unix)]
#[test]
fn a_step_command_with_an_unreadable_workflow_run_fails_fast() {
    let env = room();
    install(&env, "leaf", "return 'ok'");

    // 1. Malformed run id.
    let malformed = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "leaf"])
        .env("RIMZ_WORKFLOW_RUN", "not-a-run-id")
        .output()
        .unwrap();
    let malformed_text = text(&malformed);
    assert!(
        !malformed.status.success() && malformed_text.contains("RIMZ_WORKFLOW_RUN"),
        "malformed RIMZ_WORKFLOW_RUN must fail fast instead of starting by hand:\n{malformed_text}"
    );
    assert_eq!(homes(&env), 0, "malformed start must create no run home");

    // 2. Well-formed but unknown run id.
    let missing_id = "wf_0190b8172c0070008000000000000009";
    let missing = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "leaf"])
        .env("RIMZ_WORKFLOW_RUN", missing_id)
        .output()
        .unwrap();
    let missing_text = text(&missing);
    assert!(
        !missing.status.success() && missing_text.contains(missing_id),
        "unknown RIMZ_WORKFLOW_RUN must fail fast naming the run id:\n{missing_text}"
    );
    assert_eq!(homes(&env), 0, "unknown start must create no run home");

    // 3. Corrupt record.json for an existing run id.
    let real_id = start(&env, "leaf");
    let (code, waited) = wait(&env, &real_id, "60s");
    assert_eq!(code, Some(0), "{waited}");
    let parsed = rimz::ids::WorkflowRunId::parse(&real_id).unwrap();
    let record_path = env
        .state_path_for(&env.project_root)
        .workflow_run(&parsed)
        .record;
    fs::write(&record_path, b"{corrupt").unwrap();
    let corrupt = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "leaf"])
        .env("RIMZ_WORKFLOW_RUN", &real_id)
        .output()
        .unwrap();
    let corrupt_text = text(&corrupt);
    assert!(
        !corrupt.status.success() && corrupt_text.contains(&real_id),
        "corrupt RIMZ_WORKFLOW_RUN record must fail fast:\n{corrupt_text}"
    );
    assert_eq!(
        homes(&env),
        1,
        "corrupt calling run must create no new run home"
    );
}

#[cfg(unix)]
#[test]
fn a_command_host_and_loop_launch_strip_workflow_run_from_non_step_children() {
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Zellij,
        &env.resolve_workspace(&env.project_root).session_name,
        "standing-host-children",
    );

    let throttle_probe = env.home_root.join("throttle-probe.txt");
    let launch_probe = env.home_root.join("loop-launch-probe.txt");
    fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[agents]\nisolation = 'host'\n\
             [throttle]\ncheck = 'printf \"run=%s\" \"${{RIMZ_WORKFLOW_RUN-unset}}\" > {throttle:?}; exit 1'\n\
             [agents.worktree.hooks]\ncreated = 'printf \"run=%s\" \"${{RIMZ_WORKFLOW_RUN-unset}}\" > {launch:?}'\n",
            throttle = throttle_probe.display().to_string(),
            launch = launch_probe.display().to_string(),
        ),
    )
    .unwrap();

    // 1. After a shell step finishes, the command host advances into an agent step and runs
    //    `[throttle] check` via `SystemHost::check`; that check must carry no `RIMZ_WORKFLOW_RUN`.
    install(
        &env,
        "throttle-host",
        "await shell({ command: 'true', timeout: '1m' })\n\
         await agent({ profile: 'claude', prompt: 'hi' })\n\
         return 'done'",
    );
    let throttle_run = start(&env, "throttle-host");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !throttle_probe.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        throttle_probe.exists(),
        "[throttle] check did not run from command host:\n{:#}",
        show(&env, &throttle_run)
    );
    let throttle_out = fs::read_to_string(&throttle_probe).unwrap();
    let cancel_out = command(&env, &["workflow", "cancel", &throttle_run]);
    assert!(cancel_out.status.success(), "{}", text(&cancel_out));
    #[cfg(target_os = "linux")]
    crate::common::wait::wait_for_workflow_run_to_exit(&env, &throttle_run);

    // 2. When a step command (carrying `RIMZ_WORKFLOW_RUN`) runs a workflow loop task via `rimz
    //    loop run`, the loop launch child (`schedule::launch::spawn`) must carry no
    //    `RIMZ_WORKFLOW_RUN` into the launched `rimz workflow run` or its worktree created hook.
    install(&env, "launch-child", "return 'child-done'");
    let rimz_bin = env.rimz_bin().display().to_string();
    install(
        &env,
        "run-loop-launch",
        &format!(
            "await shell({{ command: '{rimz} loop run launch-task', timeout: '1m' }})\nreturn 'finished'",
            rimz = rimz_bin
        ),
    );
    let add = command(
        &env,
        &[
            "loop",
            "add",
            "launch-task",
            "--workflow",
            "launch-child",
            "-w",
            "launch-wt",
            "--cron",
            "0 0 1 1 *",
        ],
    );
    assert!(add.status.success(), "{}", text(&add));
    // Clear `[throttle] check` so the loop-launched workflow is not held by it.
    fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[agents]\nisolation = 'host'\n\
             [agents.worktree.hooks]\ncreated = 'printf \"run=%s\" \"${{RIMZ_WORKFLOW_RUN-unset}}\" > {launch:?}'\n",
            launch = launch_probe.display().to_string(),
        ),
    )
    .unwrap();
    let done_run = start(&env, "run-loop-launch");
    let (code, waited) = wait(&env, &done_run, "60s");
    assert_eq!(code, Some(0), "run-loop-launch: {waited}");
    assert!(
        launch_probe.exists(),
        "loop launch child did not create its worktree and run the created hook:\n{:#}",
        show(&env, &done_run)
    );
    let launch_out = fs::read_to_string(&launch_probe).unwrap();
    assert_eq!(
        (throttle_out.as_str(), launch_out.as_str()),
        ("run=unset", "run=unset"),
        "[throttle] check and loop launch child must carry no RIMZ_WORKFLOW_RUN"
    );
}

#[cfg(unix)]
#[test]
fn a_step_command_starts_a_nested_run_across_rooms_via_root_override() {
    let env = live_room();
    let room_b = env.home_root.join("project-b");
    fs::create_dir_all(&room_b).unwrap();
    env.record(&room_b);
    register_calling_agent(&env);
    fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nmax-workflow-depth = 1\n",
    )
    .unwrap();

    let local_dir = room_b.join("local-flow");
    fs::create_dir_all(&local_dir).unwrap();
    fs::write(
        local_dir.join("workflow.js"),
        "export const meta = { name: 'local-flow', description: 'path workflow' }\nexport default async function () { return 'local-b-ok' }\n",
    )
    .unwrap();

    install(&env, "leaf", "return 'leaf-ok'");
    let rimz_bin = env.rimz_bin().display().to_string();
    install(
        &env,
        "middle",
        &format!(
            "const attempt = await shell({{ command: '{rimz} workflow run leaf 2>&1; printf \"\\nEXIT=%s\" \"$?\"', timeout: '1m' }})\n\
             return attempt.stdout",
            rimz = rimz_bin
        ),
    );
    install(
        &env,
        "cross-parent",
        &format!(
            r#"const pathAttempt = await shell({{
  command: 'out=$({rimz} --root {room_b:?} workflow run {local:?} 2>&1); rc=$?; printf "RC=%s|OUT=%s" "$rc" "$out"',
  timeout: '1m'
}})
const childStart = await shell({{
  command: '{rimz} --root {room_b:?} workflow run middle',
  timeout: '1m'
}})
const childId = childStart.stdout.split(/\s+/).find((w) => w.startsWith('wf_'))
if (!childId) throw new Error('missing child id: ' + childStart.stdout)
await shell({{
  command: '{rimz} workflow wait ' + childId + ' --timeout 60s',
  timeout: '1m'
}})
return {{ path: pathAttempt.stdout, child: childId }}"#,
            rimz = rimz_bin,
            room_b = room_b.display().to_string(),
            local = local_dir.display().to_string(),
        ),
    );

    // 1. Hand starter in room A targeting room B via --root: path start allowed, child lives in B,
    //    carries hand starter, parent_run = room A's run, depth = 1, report = false, depth 2
    //    refused.
    let hand_parent = start(&env, "cross-parent");
    let (code, waited) = wait(&env, &hand_parent, "60s");
    let hand_shown = show(&env, &hand_parent);
    assert_eq!(code, Some(0), "cross-room hand: {waited}\n{hand_shown:#}");
    let hand_res = &hand_shown["record"]["ended"]["ending"]["result"];
    let path_out = hand_res["path"].as_str().unwrap_or_default();
    assert!(
        path_out.starts_with("RC=0|"),
        "hand cross-room path start must succeed: {path_out}"
    );
    let hand_child = hand_res["child"].as_str().unwrap().to_owned();
    let hand_child_record = &show(&env, &hand_child)["record"];
    assert_eq!(hand_child_record["starter"], json!({"by": "hand"}));
    assert_eq!(hand_child_record["parent_run"], json!(hand_parent));
    assert_eq!(hand_child_record["depth"], json!(1));
    assert_eq!(hand_child_record["report"], json!(false));
    assert_eq!(
        hand_child_record["checkout"],
        json!(room_b.display().to_string())
    );
    let hand_child_out = hand_child_record["ended"]["ending"]["result"]
        .as_str()
        .unwrap_or_default();
    assert!(
        hand_child_out.contains("past [agents] max-workflow-depth = 1")
            && hand_child_out.contains("EXIT=1"),
        "hand cross-room depth 2 must be refused: {hand_child_out}"
    );

    // 2. Agent starter in room A targeting room B via --root: path start refused, installed child
    //    inherits agent starter, parent_run, depth 1, report = false, depth 2 refused.
    let agent_out = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "cross-parent", "--detach"])
        .envs(AGENT_CALLER_ENV.iter().copied())
        .output()
        .unwrap();
    assert!(agent_out.status.success(), "{}", text(&agent_out));
    let agent_parent = extract_run_id(&text(&agent_out));
    let (code, waited) = wait(&env, &agent_parent, "60s");
    let agent_shown = show(&env, &agent_parent);
    assert_eq!(code, Some(0), "cross-room agent: {waited}\n{agent_shown:#}");
    let agent_res = &agent_shown["record"]["ended"]["ending"]["result"];
    let agent_path = agent_res["path"].as_str().unwrap_or_default();
    assert!(
        agent_path.starts_with("RC=1|") && agent_path.contains("an agent starts only a workflow"),
        "agent cross-room path start must be refused: {agent_path}"
    );
    let agent_child = agent_res["child"].as_str().unwrap().to_owned();
    let agent_child_record = &show(&env, &agent_child)["record"];
    assert_eq!(agent_child_record["starter"]["by"], json!("agent"));
    assert_eq!(agent_child_record["parent_run"], json!(agent_parent));
    assert_eq!(agent_child_record["depth"], json!(1));
    assert_eq!(agent_child_record["report"], json!(false));
    assert_eq!(
        agent_child_record["checkout"],
        json!(room_b.display().to_string())
    );
    let agent_child_out = agent_child_record["ended"]["ending"]["result"]
        .as_str()
        .unwrap_or_default();
    assert!(
        agent_child_out.contains("past [agents] max-workflow-depth = 1")
            && agent_child_out.contains("EXIT=1"),
        "agent cross-room depth 2 must be refused: {agent_child_out}"
    );

    // 3. Unknown RIMZ_WORKFLOW_RUN with --root B still fails fast when no room holds it.
    let missing_id = "wf_0190b8172c0070008000000000000009";
    let missing = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["--root"])
        .arg(&room_b)
        .args(["workflow", "run", "leaf"])
        .env("RIMZ_WORKFLOW_RUN", missing_id)
        .output()
        .unwrap();
    let missing_text = text(&missing);
    assert!(
        !missing.status.success() && missing_text.contains(missing_id),
        "unknown RIMZ_WORKFLOW_RUN across rooms must fail fast:\n{missing_text}"
    );
}
