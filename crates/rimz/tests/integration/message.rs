use serde_json::json;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use rimz::agents::{
    AgentLifecycleObservation, AgentRateLimits, AgentTurnError, AskKind, COMPACTING_WINDOW_SECS,
    LaunchParams, LifecycleSignal, RateLimitWindow, TurnErrorClass,
};
use rimz::ids::{AgentKind, AgentSessionId, MessageId, MuxName, PaneId};
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope, MessageEventMethod};
use rimz::store::message::{
    AutoCompact, DeliveryGate, HarnessNotice, MessageBody, MessageRecord, MessageSender,
    MessageStatus, WhenCondition,
};

use crate::common::wait::{stamp_hook_lane, stamped_lane};
use crate::common::{
    COMMAND_TIMEOUT, DeliveryRendezvous, Env, TRACE_PANE, is_enter_key, is_paste, trace_lines,
    trust_codex_preflight_hooks, wait_for_text_then_enter, zellij_trace_shim,
};

mod auto_approve;
mod pane_acts;
mod premise;
mod soft_compact;
mod stall_interrupt;
mod typing_hold;

#[cfg(unix)]
#[test]
fn running_deepseek_launch_delivers_messages_to_its_pane() {
    use crate::common::{CommandTimeoutExt, exec_args, path_with_front, write_path_shim};
    use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("deepseek");
    let workspace = env.resolve_workspace(&env.project_root);
    let provider_pid = env.home_root.join("provider.pid");
    let shim = write_path_shim(
        &env.home_root.join("agent-bin"),
        "dsh-tui",
        "[ \"$1\" = --version ] && exit 1\nprintf '%s\\n' \"$$\" > \"$RIMZ_TEST_PROVIDER_PID\"\nexec sleep 300",
    );
    let request = ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: AgentKind::new_unchecked("deepseek"),
        action: ExecAction::Launch {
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
        identity: ExecIdentity {
            name: Some("deepseat".into()),
            name_explicit: true,
            launch_id: Some("launch_deepseat".into()),
            params: LaunchParams {
                isolation: Some(rimz::config::Isolation::Host),
                ..Default::default()
            },
            ..Default::default()
        },
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    };
    let mut wrapper = traced_rimz(&env, "launch.log")
        .args(exec_args(&env, &request))
        .args(["--mux", "zellij"])
        .env("ZELLIJ_PANE_ID", "3")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env(
            "SHELL",
            crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
        )
        .env("PATH", path_with_front(shim.parent().unwrap()))
        .env("RIMZ_TEST_PROVIDER_PID", &provider_pid)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(&provider_pid)
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        if wrapper.try_wait().unwrap().is_some() {
            let output = wrapper.wait_with_output().unwrap();
            panic!("provider failed to start: {output:?}");
        }
        assert!(Instant::now() < deadline, "provider never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let store = env.store();
    let rows = store.audit_rows().unwrap();
    assert!(
        rows.iter()
            .any(|row| row.agent_id == "launch_deepseat" && row.ended_at.is_none()),
        "no live DeepSeek launch: {rows:?}"
    );
    let panes = env.write_pane_fixture(&[agent_pane(&env, "dsh-tui")]);
    let output = traced_rimz(&env, "deliver.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_PANE_LIST", panes)
        .args(["message", "@deepseat", "deliver to deepseek"])
        .bounded_output()
        .unwrap();
    let (queued, history) = store.list_messages_and_history().unwrap();
    let trace = trace_lines(&env.project_root.join("deliver.log"));
    wrapper.kill().unwrap();
    wrapper.wait().unwrap();
    assert!(
        output.status.success(),
        "expected DeepSeek message to deliver: {output:?}"
    );
    assert!(
        !queued.is_empty() || !history.is_empty(),
        "expected recorded message for DeepSeek delivery"
    );
    assert!(
        trace.iter().any(|line| line.contains("\taction\twrite\t")),
        "expected pane write in trace: {trace:?}"
    );
}

#[test]
fn broadcast_reaches_both_claude_and_deepseek_receivers() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.install_agent_hooks("deepseek");
    register_role_agent(&env, "claude", "sess-coder", "coder", true, None);
    register_role_agent(&env, "deepseek", "sess-deep", "deep", true, None);

    let out = env
        .rimz()
        .args(["message", "@all", "status?"])
        .output()
        .expect("broadcast");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "broadcast failed: {out:?}");
    assert!(stderr.trim().is_empty(), "unexpected stderr: {stderr}");
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let mut receivers = live
        .iter()
        .chain(&history)
        .map(|record| record.agent_id.as_str())
        .collect::<Vec<_>>();
    receivers.sort_unstable();
    assert_eq!(receivers, ["sess-coder", "sess-deep"]);
}

fn write_plugin_bundle(env: &Env, kind: &str, emits: &[&str]) {
    let dir = env.rimz_home().join("agents.d").join(kind);
    std::fs::create_dir_all(&dir).expect("create plugin bundle dir");
    std::fs::write(dir.join("README.md"), "setup\n").expect("write setup doc");
    let emits = emits
        .iter()
        .map(|event| format!("\"{event}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        dir.join("agent.toml"),
        format!(
            "protocol = 1\nkind = \"{kind}\"\ndisplay-name = \"{kind}\"\nprocess-names = [\"{kind}\"]\nemits = [{emits}]\nsetup-doc = \"README.md\"\n"
        ),
    )
    .expect("write plugin manifest");
}

#[test]
fn plugin_parked_send_queues_for_full_trio_and_refuses_without_turn_end() {
    let env = Env::new();
    env.record(&env.project_root);
    write_plugin_bundle(
        &env,
        "triobot",
        &["session_start", "turn_start", "turn_end"],
    );
    write_plugin_bundle(&env, "startbot", &["session_start", "turn_start"]);
    register_role_agent(&env, "triobot", "sess-trio", "trio", true, None);
    register_role_agent(&env, "startbot", "sess-start", "start", true, None);
    register_role_agent(
        &env,
        "startbot",
        "sess-start-idle",
        "start-idle",
        false,
        Some(TRACE_PANE),
    );

    let queued = env
        .rimz()
        .args(["message", "@trio", "queue this"])
        .output()
        .expect("parked send to full-trio plugin");
    assert!(
        queued.status.success(),
        "full-trio plugin parked send failed: stdout={} stderr={}",
        String::from_utf8_lossy(&queued.stdout),
        String::from_utf8_lossy(&queued.stderr),
    );
    assert!(
        String::from_utf8_lossy(&queued.stdout).contains("queued for @trio"),
        "expected queued receipt: {}",
        String::from_utf8_lossy(&queued.stdout)
    );
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].kind.as_str(), "triobot");
    assert_eq!(messages[0].agent_id.as_str(), "sess-trio");
    assert_eq!(messages[0].status, MessageStatus::Queued);

    let workspace = env.resolve_workspace(&env.project_root);
    let panes = env.write_pane_fixture(&[agent_pane(&env, "startbot")]);
    let live_send = traced_rimz(&env, "startbot-live.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args(["message", "@start-idle", "deliver live"])
        .output()
        .expect("live send to idle plugin with turn_start");
    assert!(
        live_send.status.success(),
        "idle turn_start-only plugin live send failed: stdout={} stderr={}",
        String::from_utf8_lossy(&live_send.stdout),
        String::from_utf8_lossy(&live_send.stderr),
    );
    assert!(
        String::from_utf8_lossy(&live_send.stdout).contains("sent to @start-idle"),
        "expected sent receipt: {}",
        String::from_utf8_lossy(&live_send.stdout)
    );
    let live_trace = trace_lines(&env.project_root.join("startbot-live.log"));
    assert!(
        live_trace
            .iter()
            .any(|line| line.contains("\taction\twrite\t")),
        "expected pane write in trace: {live_trace:?}"
    );
    let messages = env.store().list_messages().unwrap();
    assert!(
        messages.iter().any(|record| {
            record.kind.as_str() == "startbot"
                && record.agent_id.as_str() == "sess-start-idle"
                && record.status == MessageStatus::Sent
        }),
        "expected sent record for idle startbot: {messages:?}"
    );

    let expected_reason = format!(
        "missing turn_end in emits: declare and emit it in {}",
        env.rimz_home()
            .join("agents.d/startbot/agent.toml")
            .display()
    );
    let refused = env
        .rimz()
        .args(["message", "@start", "queue this"])
        .output()
        .expect("parked send to plugin without turn_end");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "plugin without turn_end must refuse parked send: stdout={} stderr={stderr}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert!(
        stderr.contains("queued delivery cannot wait for startbot turn boundaries")
            && stderr.contains(&expected_reason)
            && stderr.contains("send when the agent is idle or type in its pane"),
        "unexpected refusal: {stderr}"
    );
    assert!(
        !stderr.contains("rimz hooks install"),
        "refusal must not suggest hooks install: {stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    assert!(
        live.iter()
            .chain(&history)
            .all(|record| record.agent_id != "sess-start"),
        "refused parked send must write no record: {live:?} {history:?}"
    );
}

#[test]
fn plugin_without_turn_start_refuses_live_send_and_is_skipped_in_fanout() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    write_plugin_bundle(&env, "quietbot", &["session_start"]);
    register_role_agent(
        &env,
        "quietbot",
        "sess-quiet",
        "quiet",
        false,
        Some(TRACE_PANE),
    );

    let workspace = env.resolve_workspace(&env.project_root);
    let panes = env.write_pane_fixture(&[agent_pane(&env, "quietbot")]);
    let output = traced_rimz(&env, "quietbot-refusal.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args(["message", "@quiet", "do not type this"])
        .output()
        .expect("live send to plugin without turn_start");
    let (queued, history) = env.store().list_messages_and_history().unwrap();
    let trace = trace_lines(&env.project_root.join("quietbot-refusal.log"));
    let expected = "cannot deliver messages to quietbot: it declares no `turn_start` event to confirm delivery; type in the agent's pane instead";
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).as_ref(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        (Some(1), "", format!("error: {expected}").as_str())
    );
    assert!(
        queued.is_empty() && history.is_empty(),
        "unexpected records: {queued:?}, {history:?}"
    );
    assert!(
        trace.iter().all(|line| !line.contains("\taction\twrite\t")),
        "unexpected pane writes: {trace:?}"
    );

    register_role_agent(&env, "claude", "sess-coder", "coder", true, None);
    let fanout = env
        .rimz()
        .args(["message", "@all", "status?"])
        .output()
        .expect("fanout with plugin lacking turn_start");
    let stderr = String::from_utf8_lossy(&fanout.stderr);
    assert!(fanout.status.success(), "broadcast failed: {fanout:?}");
    assert_eq!(
        stderr.trim(),
        format!("warning: not sent to @quiet#root: {expected}")
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let receivers = live
        .iter()
        .chain(&history)
        .map(|record| record.agent_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(receivers, ["sess-coder"]);
}

#[test]
fn plugin_compact_agent_pins_full_minimal_and_no_turn_start_refusal() {
    let env = Env::new();
    env.record(&env.project_root);
    for (kind, manifest) in [
        (
            "fullbot",
            "protocol = 1\nkind = \"fullbot\"\ndisplay-name = \"Full Bot\"\nprocess-names = [\"fullbot\"]\nemits = [\"session_start\", \"turn_start\", \"turn_end\", \"tool_use\", \"awaiting_input\", \"compaction_start\", \"compaction_end\", \"subagent_start\", \"subagent_end\", \"session_end\", \"context\"]\nsetup-doc = \"README.md\"\n[launch]\nbin = \"fullbot\"\ncompact-command = \"/compact\"\n",
        ),
        (
            "minimalbot",
            "protocol = 1\nkind = \"minimalbot\"\ndisplay-name = \"Minimal Bot\"\nprocess-names = [\"minimalbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n",
        ),
        (
            "noturnbot",
            "protocol = 1\nkind = \"noturnbot\"\ndisplay-name = \"No Turn Bot\"\nprocess-names = [\"noturnbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n[launch]\nbin = \"noturnbot\"\ncompact-command = \"/compact\"\n",
        ),
    ] {
        let dir = env.rimz_home().join("agents.d").join(kind);
        std::fs::create_dir_all(&dir).expect("create plugin dir");
        std::fs::write(dir.join("README.md"), "setup\n").expect("write setup doc");
        std::fs::write(dir.join("agent.toml"), manifest).expect("write manifest");
    }

    register_role_agent(
        &env,
        "fullbot",
        "sess-full",
        "full",
        true,
        Some("terminal_1"),
    );
    register_role_agent(
        &env,
        "minimalbot",
        "sess-minimal",
        "minimal",
        true,
        Some("terminal_2"),
    );
    register_role_agent(
        &env,
        "noturnbot",
        "sess-noturn",
        "noturn",
        true,
        Some("terminal_3"),
    );

    let full_out = env
        .rimz()
        .args(["agents", "compact", "@full"])
        .output()
        .expect("compact full plugin");
    assert!(
        full_out.status.success(),
        "full plugin compact failed: stdout={} stderr={}",
        String::from_utf8_lossy(&full_out.stdout),
        String::from_utf8_lossy(&full_out.stderr),
    );
    let queued = env.store().list_messages().unwrap();
    assert!(
        queued
            .iter()
            .any(|record| record.kind.as_str() == "fullbot" && record.text == "/compact"),
        "expected queued /compact for fullbot: {queued:?}"
    );

    let minimal_out = env
        .rimz()
        .args(["agents", "compact", "@minimal"])
        .output()
        .expect("compact minimal plugin");
    let minimal_stderr = String::from_utf8_lossy(&minimal_out.stderr);
    assert!(
        !minimal_out.status.success()
            && minimal_stderr.contains("minimalbot has no native compaction command"),
        "unexpected minimal refusal: stdout={} stderr={minimal_stderr}",
        String::from_utf8_lossy(&minimal_out.stdout),
    );

    let noturn_out = env
        .rimz()
        .args(["agents", "compact", "@noturn"])
        .output()
        .expect("compact plugin without turn_start");
    let noturn_stderr = String::from_utf8_lossy(&noturn_out.stderr);
    assert!(
        !noturn_out.status.success()
            && noturn_stderr.contains(
                "noturnbot reports no durable turn starts, so RimZ cannot guarantee a compaction never follows a compaction; compact it in its own pane"
            ),
        "unexpected no-turn-start refusal: stdout={} stderr={noturn_stderr}",
        String::from_utf8_lossy(&noturn_out.stdout),
    );
}

#[test]
fn fanout_skips_parked_plugin_without_turn_end_including_duplicate_login() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    write_plugin_bundle(
        &env,
        "triobot",
        &["session_start", "turn_start", "turn_end"],
    );
    write_plugin_bundle(&env, "startbot", &["session_start", "turn_start"]);
    register_role_agent(&env, "claude", "sess-coder", "coder", true, None);
    register_role_agent(&env, "startbot", "sess-start-a", "start-a", true, None);
    register_role_agent(&env, "startbot", "sess-start-b", "start-b", true, None);
    register_role_agent(&env, "triobot", "sess-trio", "trio", true, None);

    let expected_reason = format!(
        "queued delivery cannot wait for startbot turn boundaries (missing turn_end in emits: declare and emit it in {}); send when the agent is idle or type in its pane",
        env.rimz_home()
            .join("agents.d/startbot/agent.toml")
            .display()
    );
    let fanout = env
        .rimz()
        .args(["message", "@all", "status?"])
        .output()
        .expect("broadcast with parked plugins lacking turn_end");
    let stdout = String::from_utf8_lossy(&fanout.stdout);
    let stderr = String::from_utf8_lossy(&fanout.stderr);
    assert!(
        fanout.status.success(),
        "broadcast must deliver to ready peers: stdout={stdout} stderr={stderr}"
    );
    let mut warning_lines = stderr.lines().collect::<Vec<_>>();
    warning_lines.sort_unstable();
    assert_eq!(
        warning_lines,
        [
            format!("warning: not sent to @start-a#root: {expected_reason}"),
            format!("warning: not sent to @start-b#root: {expected_reason}"),
        ],
        "unexpected warnings: stdout={stdout} stderr={stderr}"
    );
    assert!(
        !stderr.contains("rimz hooks install"),
        "refusal must not suggest hooks install: {stderr}"
    );
    assert!(
        stdout.contains("queued for @coder#root") && stdout.contains("queued for @trio#root"),
        "expected queued receipts for both ready targets: stdout={stdout} stderr={stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let mut records = live.into_iter().chain(history).collect::<Vec<_>>();
    records.sort_by(|left, right| left.agent_id.cmp(&right.agent_id));
    let summary = records
        .iter()
        .map(|record| {
            (
                record.agent_id.as_str(),
                record.status,
                record.text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            ("sess-coder", MessageStatus::Queued, "@all, status?"),
            ("sess-trio", MessageStatus::Queued, "@all, status?"),
        ],
        "only ready peers may be queued: {records:?}"
    );

    let all_refused_env = Env::new();
    all_refused_env.record(&all_refused_env.project_root);
    write_plugin_bundle(
        &all_refused_env,
        "startbot",
        &["session_start", "turn_start"],
    );
    register_role_agent(
        &all_refused_env,
        "startbot",
        "sess-start-a",
        "start-a",
        true,
        None,
    );
    register_role_agent(
        &all_refused_env,
        "startbot",
        "sess-start-b",
        "start-b",
        true,
        None,
    );
    let all_refused_reason = format!(
        "queued delivery cannot wait for startbot turn boundaries (missing turn_end in emits: declare and emit it in {}); send when the agent is idle or type in its pane",
        all_refused_env
            .rimz_home()
            .join("agents.d/startbot/agent.toml")
            .display()
    );
    let refused = all_refused_env
        .rimz()
        .args(["message", "@all", "status?"])
        .output()
        .expect("all-refused broadcast");
    assert_eq!(
        (
            refused.status.code(),
            String::from_utf8_lossy(&refused.stdout).as_ref(),
            String::from_utf8_lossy(&refused.stderr).trim(),
        ),
        (Some(1), "", format!("error: {all_refused_reason}").as_str()),
        "all-refused broadcast must fail: {refused:?}"
    );
    let (live, history) = all_refused_env.store().list_messages_and_history().unwrap();
    assert!(
        live.is_empty() && history.is_empty(),
        "all-refused broadcast must write no records: {live:?} {history:?}"
    );
}

#[test]
fn fanout_skips_parked_target_with_unknown_login_on_selector_fanout() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    for (event_name, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    ] {
        append_lifecycle(&env, "claude", event_name, "sess-bad", signal, |obs| {
            obs.agent_name = Some("bad-agent".to_owned());
            obs.launch.role = Some("bad".to_owned());
            obs.launch.login = Some("removed".parse().unwrap());
            obs.worktree_branch = Some("feature-bad".to_owned());
        });
    }
    register_role_agent(&env, "claude", "sess-ok", "ok", true, None);

    let expected_reason = "unknown claude account `removed`; configured: default; run `rimz accounts add claude removed`";
    let fanout = env
        .rimz()
        .args(["message", "--all", "@claude", "status?"])
        .output()
        .expect("selector fanout with unknown login");
    let stdout = String::from_utf8_lossy(&fanout.stdout);
    let stderr = String::from_utf8_lossy(&fanout.stderr);
    assert!(
        fanout.status.success(),
        "selector fanout must deliver to valid peer: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(
        stderr.trim(),
        format!("warning: not sent to @bad#root: {expected_reason}"),
        "unexpected stderr: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("queued for @ok#root"),
        "expected queued receipt for @ok#root: stdout={stdout} stderr={stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let summary = live
        .iter()
        .chain(&history)
        .map(|record| {
            (
                record.agent_id.as_str(),
                record.status,
                record.text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [("sess-ok", MessageStatus::Queued, "@claude, status?")],
        "only valid peer may be queued: {live:?} {history:?}"
    );

    let single = env
        .rimz()
        .args(["message", "@bad", "status?"])
        .output()
        .expect("single-target unknown login");
    assert_eq!(
        (
            single.status.code(),
            String::from_utf8_lossy(&single.stdout).as_ref(),
            String::from_utf8_lossy(&single.stderr).trim(),
        ),
        (Some(1), "", format!("error: {expected_reason}").as_str()),
        "single-target unknown login must fail: {single:?}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    assert!(
        live.iter()
            .chain(&history)
            .all(|record| record.agent_id != "sess-bad"),
        "refused target must write no record: {live:?} {history:?}"
    );
}

#[test]
fn fanout_skips_sessionless_pane_when_parked_or_write_fails() {
    const CODEX_LISTING: &str =
        r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"codex"}]"#;
    let sessionless_pane = |env: &Env, session_name: &str| {
        let mut pane = agent_pane(env, "codex");
        pane.session_name = session_name.to_owned();
        pane
    };

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(&env, "claude", "sess-coder", "coder", true, None);
    let workspace = env.resolve_workspace(&env.project_root);
    let panes = env.write_pane_fixture(&[sessionless_pane(&env, &workspace.session_name)]);

    let expected_park = "`@codex` cannot receive now and has no durable session to park";
    let scheduled = traced_rimz(&env, "sessionless-park.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", CODEX_LISTING)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args(["message", "@all", "--schedule", "10m", "later"])
        .output()
        .expect("scheduled broadcast with sessionless pane");
    let stdout = String::from_utf8_lossy(&scheduled.stdout);
    let stderr = String::from_utf8_lossy(&scheduled.stderr);
    assert!(
        scheduled.status.success(),
        "scheduled broadcast must queue durable peer: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(
        stderr.trim(),
        format!("warning: not sent to @codex: {expected_park}"),
        "unexpected stderr: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("queued for @coder#root"),
        "expected queued receipt for @coder#root: stdout={stdout} stderr={stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let receivers = live
        .iter()
        .chain(&history)
        .map(|record| {
            (
                record.agent_id.as_str(),
                record.status,
                record.text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        receivers,
        [("sess-coder", MessageStatus::Queued, "@all, later")],
        "only durable peer may be queued: {live:?} {history:?}"
    );

    let single_park = traced_rimz(&env, "single-sessionless-park.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", CODEX_LISTING)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args([
            "message",
            &format!("zellij:{TRACE_PANE}"),
            "--schedule",
            "10m",
            "later",
        ])
        .output()
        .expect("single-target scheduled sessionless pane");
    assert_eq!(
        (
            single_park.status.code(),
            String::from_utf8_lossy(&single_park.stdout).as_ref(),
            String::from_utf8_lossy(&single_park.stderr).trim(),
        ),
        (Some(1), "", format!("error: {expected_park}").as_str()),
        "single-target scheduled sessionless pane must fail: {single_park:?}"
    );

    let write_env = Env::new();
    write_env.record(&write_env.project_root);
    write_env.install_agent_hooks("claude");
    register_role_agent(&write_env, "claude", "sess-coder", "coder", true, None);
    let write_workspace = write_env.resolve_workspace(&write_env.project_root);
    let write_panes = write_env
        .write_pane_fixture(&[sessionless_pane(&write_env, &write_workspace.session_name)]);

    let failed_write = traced_rimz(&write_env, "sessionless-fail-write.log")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            &write_workspace.session_name,
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", CODEX_LISTING)
        .env("RIMZ_TEST_PANE_LIST", &write_panes)
        .env("RIMZ_TEST_ZELLIJ_MODE", "fail-write")
        .args(["message", "@all", "hello"])
        .output()
        .expect("broadcast with failing sessionless pane write");
    let stdout = String::from_utf8_lossy(&failed_write.stdout);
    let stderr = String::from_utf8_lossy(&failed_write.stderr);
    assert!(
        failed_write.status.success(),
        "broadcast must continue after sessionless pane write error: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.starts_with("warning: not sent to @codex: ")
            && stderr.contains("simulated zellij write failure"),
        "expected sessionless write warning: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("queued for @coder#root"),
        "expected queued receipt for @coder#root: stdout={stdout} stderr={stderr}"
    );
    let (live, history) = write_env.store().list_messages_and_history().unwrap();
    let all_records = live.into_iter().chain(history).collect::<Vec<_>>();
    assert!(
        all_records.iter().any(|record| {
            record.agent_id == "sess-coder"
                && record.status == MessageStatus::Queued
                && record.text == "@all, hello"
        }),
        "expected queued record for durable peer: {all_records:?}"
    );
    assert!(
        all_records.iter().any(|record| {
            record.agent_id != "sess-coder" && record.status == MessageStatus::Errored
        }),
        "expected terminal errored record for sessionless pane: {all_records:?}"
    );

    let single_env = Env::new();
    single_env.record(&single_env.project_root);
    let single_workspace = single_env.resolve_workspace(&single_env.project_root);
    let single_panes = single_env.write_pane_fixture(&[sessionless_pane(
        &single_env,
        &single_workspace.session_name,
    )]);
    let single_write = traced_rimz(&single_env, "single-fail-write.log")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            &single_workspace.session_name,
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", CODEX_LISTING)
        .env("RIMZ_TEST_PANE_LIST", &single_panes)
        .env("RIMZ_TEST_ZELLIJ_MODE", "fail-write")
        .args(["message", &format!("zellij:{TRACE_PANE}"), "hello"])
        .output()
        .expect("single-target failing sessionless pane write");
    let single_stderr = String::from_utf8_lossy(&single_write.stderr);
    assert_eq!(
        single_write.status.code(),
        Some(1),
        "single-target write failure must exit 1: {single_write:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&single_write.stdout),
        "",
        "single-target write failure must print no stdout: {single_write:?}"
    );
    assert!(
        single_stderr.starts_with("error: ")
            && single_stderr.contains("simulated zellij write failure"),
        "unexpected single-target write failure stderr: {single_stderr}"
    );
}

#[test]
fn selection_reports_parked_preflight_miss_and_exits_one() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    write_plugin_bundle(&env, "startbot", &["session_start", "turn_start"]);
    register_role_agent(
        &env,
        "startbot",
        "sess-start",
        "start",
        true,
        Some(TRACE_PANE),
    );
    register_role_agent(
        &env,
        "claude",
        "sess-coder",
        "coder",
        true,
        Some("terminal_4"),
    );

    let workspace = env.resolve_workspace(&env.project_root);
    let mut start_pane = agent_pane(&env, "startbot");
    start_pane.session_name = workspace.session_name.clone();
    let mut coder_pane = agent_pane(&env, "claude");
    coder_pane.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_4");
    coder_pane.session_name = workspace.session_name.clone();
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![start_pane.clone(), coder_pane.clone()],
        rimz::utils::time::unix_now_ms(),
        &workspace.session_name,
    );
    rimz::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame)
        .expect("publish pane frame");
    let panes = env.write_pane_fixture(&[start_pane, coder_pane]);

    let expected_reason = format!(
        "queued delivery cannot wait for startbot turn boundaries (missing turn_end in emits: declare and emit it in {}); send when the agent is idle or type in its pane",
        env.rimz_home()
            .join("agents.d/startbot/agent.toml")
            .display()
    );
    let output = traced_rimz(&env, "selection-miss.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args([
            "--mux",
            "zellij",
            "message",
            "--filter",
            "status=running",
            "--all",
            "status?",
        ])
        .output()
        .expect("selection fanout with parked plugin lacking turn_end");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "selection with missed target must exit 1: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line == format!("error @start#root: {expected_reason}")),
        "expected per-target error line on stdout: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("queued for @coder#root")),
        "expected queued receipt on stdout: stdout={stdout} stderr={stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    let summary = live
        .iter()
        .chain(&history)
        .map(|record| {
            (
                record.agent_id.as_str(),
                record.status,
                record.text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [("sess-coder", MessageStatus::Queued, "status?")],
        "selection must queue ready peer without group prefix: {live:?} {history:?}"
    );

    let single = traced_rimz(&env, "selection-single-miss.log")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args([
            "--mux",
            "zellij",
            "message",
            "--filter",
            "kind=startbot",
            "status?",
        ])
        .output()
        .expect("single-target selection with parked plugin lacking turn_end");
    let single_stdout = String::from_utf8_lossy(&single.stdout);
    let single_stderr = String::from_utf8_lossy(&single.stderr);
    assert_eq!(
        single.status.code(),
        Some(1),
        "single-target selection miss must exit 1: stdout={single_stdout} stderr={single_stderr}"
    );
    assert_eq!(
        single_stdout.trim(),
        format!("error @start#root: {expected_reason}"),
        "expected per-target error line on stdout: stdout={single_stdout} stderr={single_stderr}"
    );
    let (live, history) = env.store().list_messages_and_history().unwrap();
    assert!(
        live.iter()
            .chain(&history)
            .all(|record| record.agent_id != "sess-start"),
        "refused selection target must write no record: {live:?} {history:?}"
    );
}

#[test]
fn role_send_reaches_only_the_holder_of_a_swapped_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let scope = rimz::store::writer::AgentLaunchScope {
        session_name: workspace.session_name.clone(),
        cwd: env.project_root.clone(),
        branch: None,
        description: None,
    };
    let request = |key: &str| rimz::store::writer::AgentLaunchRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: key.into(),
        name: rimz::store::writer::AgentLaunchName::Explicit("old-coder".into()),
        login: rimz::store::writer::LaunchLogin::RoomDefault,
        launch: rimz::agents::LaunchParams {
            role: Some("coder".to_owned()),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    let bind = |identity: &rimz::store::writer::AgentLaunchIdentity, pane: &str| {
        store
            .bind_agent_launch(
                identity,
                &workspace.session_name,
                &env.project_root,
                &PaneId::from_parts(MuxName::Zellij, pane),
                None,
            )
            .unwrap();
    };
    let first = store
        .begin_agent_launch_batch(&[request("launch_old")], scope.clone())
        .unwrap();
    bind(first.single_identity().unwrap(), "terminal_3");
    let old = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == "launch_old")
        .cloned()
        .unwrap();
    let failed = store
        .begin_agent_swap(&old, &request("launch_middle"), scope.clone())
        .unwrap();
    store
        .abort_agent_swap(failed.single_identity().unwrap(), &scope)
        .unwrap();
    let swap = store
        .begin_agent_swap(&old, &request("launch_new"), scope)
        .unwrap();
    bind(swap.single_identity().unwrap(), "terminal_5");
    let panes = ["terminal_3", "terminal_5"].map(|id| {
        let mut pane = agent_pane(&env, "claude");
        pane.pane_id = PaneId::from_parts(MuxName::Zellij, id);
        pane
    });
    let pane_fixture = env.write_pane_fixture(&panes);
    let output = run_success(
        traced_rimz(&env, "swap-role.log")
            .env("RIMZ_TEST_PANE_LIST", pane_fixture)
            .args(["message", "@coder", "Review the handoff."]),
        "send to the swapped agent",
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(receipt.contains("@coder"), "{receipt}");
    let messages = env.store().list_messages().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["launch_new"],
        "the role send goes to the holder alone"
    );
}

#[test]
fn targetless_send_flags_refuse_with_usage_error() {
    let env = Env::new();
    let mut failures = Vec::new();
    for flags in [
        vec!["--on", "done"],
        vec!["--steer"],
        vec!["--interrupt"],
        vec!["--schedule", "1h"],
        vec!["--after", "@planner"],
        vec!["--when", "@coder idle 58m"],
        vec!["--ttl", "10m"],
        vec!["--unless-prompted"],
        vec!["--worktree", "auth"],
        vec!["--channel", "auth"],
        vec!["--force"],
        vec!["--all"],
        vec!["--create"],
        vec!["--smart-compact", "70%"],
        vec!["--file", "missing.txt"],
        vec!["--stdin"],
        vec!["--no-from"],
        vec!["--reply-wanted"],
        vec!["--steer", "list"],
    ] {
        let output = env.rimz().arg("message").args(&flags).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.code() != Some(2)
            || !output.stdout.is_empty()
            || !stderr.contains(flags[0])
            || !stderr.contains("rimz message list")
        {
            failures.push(format!(
                "{flags:?}: exit {:?}, stdout {:?}, stderr {stderr}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn malformed_message_commands_are_usage_errors() {
    let env = Env::new();
    let mut failures = Vec::new();
    for (args, hint) in [
        (vec!["cancel"], "<MESSAGE_ID>..."),
        (vec!["codex"], "unknown subcommand `codex`"),
        (
            vec!["msg_0000000000000001"],
            "did you mean `rimz message show",
        ),
        (vec!["codex", "hello"], "@codex"),
    ] {
        let output = env.rimz().arg("message").args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.code() != Some(2) || !output.stdout.is_empty() || !stderr.contains(hint) {
            failures.push(format!(
                "{args:?}: exit {:?}, stderr {stderr}",
                output.status.code()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn interrupt_fixture(kind: &str) -> (Env, PathBuf) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks(kind);
    if kind == "codex" {
        trust_codex_preflight_hooks(&env);
    }
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    ] {
        append_lifecycle(&env, kind, event, "sess-interrupt", signal, |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        });
    }
    let program = rimz::agents::spec_by_kind(kind).map_or(kind, |spec| spec.bin_names[0]);
    let panes = env.write_pane_fixture(&[agent_pane(&env, program)]);
    (env, panes)
}

fn is_escape_key(line: &str) -> bool {
    line.ends_with(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t27"))
}

fn is_interrupt_key(kind: &str, line: &str) -> bool {
    let key = match kind {
        "grok" => "3",
        _ => "27",
    };
    line.ends_with(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t{key}"))
}

/// The trace bytes of each key `kind`'s send-now sequence presses, in order.
fn send_now_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "claude" => &["13", "24", "19"],
        "antigravity" => &["13", "27\t109"],
        "grok" => &["13", "13"],
        _ => &["13"],
    }
}

/// The bytes of each pane write after the trace line `at`.
fn keys_after(lines: &[String], at: usize) -> Vec<String> {
    let prefix = format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t");
    lines[at + 1..]
        .iter()
        .filter_map(|line| line.split_once(&prefix).map(|(_, keys)| keys.to_owned()))
        .collect()
}

/// The bytes of each pane write after the paste of `text`.
fn keys_after_text(lines: &[String], text: &str) -> Vec<String> {
    let paste = lines
        .iter()
        .position(|line| is_paste(line, &user_message(text)))
        .unwrap_or_else(|| panic!("no paste of `{text}`: {lines:?}"));
    keys_after(lines, paste)
}

fn wait_for_interrupt_key(
    mut child: std::process::Child,
    trace: &Path,
    kind: &str,
) -> std::process::Child {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        let ended = child.try_wait().unwrap().is_some();
        let lines = trace_lines(trace);
        if lines.iter().any(|line| is_interrupt_key(kind, line)) {
            return child;
        }
        if ended {
            let output = child.wait_with_output().unwrap();
            panic!("the interrupt ended before its key: {output:?}\n{lines:?}");
        }
        assert!(Instant::now() < deadline, "no interrupt key: {lines:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn interrupt_order_case(kind: &str, queued_agent_id: Option<&str>, force: bool) {
    interrupt_stop_case(
        kind,
        queued_agent_id,
        force,
        ("Stop", LifecycleSignal::TurnInterrupted { turn_id: None }),
    );
}

/// An interrupt to `kind`'s running receiver presses its interrupt key, types nothing until `stop`
/// is appended, then types the text and presses send-now, and reads the stop as confirmed.
fn interrupt_stop_case(
    kind: &str,
    queued_agent_id: Option<&str>,
    force: bool,
    stop: (&str, LifecycleSignal),
) {
    let (env, panes) = interrupt_fixture(kind);
    let message_id = match queued_agent_id {
        None => None,
        Some("sess-interrupt") => Some(queue_add(&env, &format!("@{kind}"), "new direction")),
        Some(agent_id) => {
            append_lifecycle(
                &env,
                kind,
                "UserPromptSubmit",
                "sess-interrupt",
                LifecycleSignal::TurnStarted { turn_id: None },
                |observation| observation.agent_name = Some("swift-otter".into()),
            );
            let message = MessageRecord::new_for_card(
                env.workspace_id.clone(),
                AgentKind::new_unchecked(kind),
                AgentSessionId::from(agent_id),
                Some("swift-otter".into()),
                "new direction".into(),
                DeliveryGate::Done,
            );
            env.store()
                .queue_message(
                    &message,
                    &env.resolve_workspace(&env.project_root).session_name,
                )
                .unwrap();
            Some(message.message_id.to_string())
        }
    };
    if force {
        append_lifecycle(
            &env,
            kind,
            "PermissionRequest",
            "sess-interrupt",
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Permission,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            |_| {},
        );
    }
    let trace = env.project_root.join("interrupt-trace.log");
    let mut command = traced_rimz(&env, &trace);
    command
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "10000");
    if let Some(id) = &message_id {
        command.args(["message", "interrupt", id]);
    } else {
        command.args([
            "message",
            "--interrupt",
            &format!("@{kind}"),
            "new direction",
        ]);
    }
    if force {
        command.arg("--force");
    }
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = wait_for_interrupt_key(child, &trace, kind);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "the send waits for the stop"
    );
    assert!(
        !trace_lines(&trace).iter().any(|line| is_paste_start(line)),
        "nothing is typed before the stop"
    );
    let (event, signal) = stop;
    append_lifecycle(&env, kind, event, "sess-interrupt", signal, |_| {});
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("interrupt not confirmed"),
        "{output:?}"
    );
    let lines = trace_lines(&trace);
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_interrupt_key(kind, line))
            .count(),
        1,
        "{lines:?}"
    );
    let interrupt = lines
        .iter()
        .position(|line| is_interrupt_key(kind, line))
        .unwrap();
    assert_eq!(
        keys_after_text(&lines[interrupt..], "new direction"),
        send_now_keys(kind),
        "{lines:?}"
    );
    let records = env.store().list_messages().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].status, MessageStatus::Sent);
}

/// Runs the hidden timeout helper on `kind`'s overdue subagent run in the
/// interrupt fixture, asserts it claimed the stop and recorded one stop
/// message, and returns its pane trace. A child waiting on input refuses the
/// interrupt, so the helper gives the rung back for the hook to carry after
/// the answer and records no message.
fn deadline_stop_trace(kind: &str, waiting: bool) -> (Env, Vec<String>) {
    let (env, panes) = interrupt_fixture(kind);
    if waiting {
        append_lifecycle(
            &env,
            kind,
            "PermissionRequest",
            "sess-interrupt",
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Permission,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            |_| {},
        );
    }
    let mut record = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked(kind),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    record.status = rimz::store::run::RunStatus::Running;
    record.subagent = true;
    record.agent_id = Some(AgentSessionId::from("sess-interrupt"));
    record.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(11));
    record.grace = Some(Duration::from_secs(180));
    let store = env.store();
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let request = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: record.run_id.clone(),
        interrupted_at: None,
        turn_started_at: None,
    };
    let trace = env.project_root.join("deadline-stop-trace.log");
    let output = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "200")
        .args(rimz::child_process::agent_helper_argv(
            "run-timeout",
            &request,
        ))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let loaded = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    let (mut messages, history) = store.list_messages_and_history().unwrap();
    messages.extend(history);
    if waiting {
        assert_eq!(
            loaded.deadline_notice_at, None,
            "a waiting child's stop is left to the hook"
        );
        assert!(messages.is_empty(), "{kind}: {messages:?}");
        return (env, trace_lines(&trace));
    }
    assert_eq!(
        loaded.deadline_notice_at, record.deadline_at,
        "the stop is claimed"
    );
    assert_eq!(messages.len(), 1, "{kind}: {messages:?}");
    assert!(messages[0].text.starts_with("Time is up."), "{messages:?}");
    (env, trace_lines(&trace))
}

fn is_paste_start(line: &str) -> bool {
    line.contains(&format!(
        "\taction\twrite\t--pane-id\t{TRACE_PANE}\t27\t91\t50\t48\t48\t126\t"
    ))
}

/// A deadline stop interrupts every kind with its declared keys: interrupt key, the stop wait,
/// then the text and send-now; a child waiting on input gets no key.
#[test]
fn deadline_stop_interrupts_every_kind_and_spares_a_waiting_child() {
    for kind in ["claude", "antigravity", "grok", "kimi"] {
        let (_env, lines) = deadline_stop_trace(kind, false);
        assert_eq!(
            lines
                .iter()
                .filter(|line| is_interrupt_key(kind, line))
                .count(),
            1,
            "{kind}: {lines:?}"
        );
        let interrupt = lines
            .iter()
            .position(|line| is_interrupt_key(kind, line))
            .unwrap();
        let paste = lines.iter().position(|line| is_paste_start(line));
        assert!(
            paste.is_some_and(|paste| interrupt < paste),
            "{kind}: {lines:?}"
        );
        assert_eq!(
            keys_after(&lines, paste.unwrap()),
            send_now_keys(kind),
            "{kind}: {lines:?}"
        );
    }

    let (_env, lines) = deadline_stop_trace("claude", true);
    assert!(!lines.iter().any(|line| is_escape_key(line)), "{lines:?}");
}

#[test]
fn a_parked_deadline_stop_is_withdrawn_when_its_run_ends() {
    // The pane is gone from the room, so the stop parks for the agent's next pane.
    let (env, _) = interrupt_fixture("kimi");
    let panes = env.write_pane_fixture(&[]);
    let mut record = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("kimi"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    record.status = rimz::store::run::RunStatus::Running;
    record.subagent = true;
    record.agent_id = Some(AgentSessionId::from("sess-interrupt"));
    record.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(11));
    record.grace = Some(Duration::from_secs(180));
    let store = env.store();
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let trace = env.project_root.join("parked-deadline-stop.log");
    let output = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args(rimz::child_process::agent_helper_argv(
            "run-timeout",
            &rimz::harness::run_timeout::RunTimeoutRequest {
                workspace_id: env.workspace_id.clone(),
                run_id: record.run_id.clone(),
                interrupted_at: None,
                turn_started_at: None,
            },
        ))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let queued = store.list_messages().unwrap();
    let [stop] = queued.as_slice() else {
        panic!("one parked deadline stop: {queued:?}");
    };
    assert_eq!(
        (stop.status, stop.about_run.as_ref()),
        (MessageStatus::Queued, Some(&record.run_id)),
        "{stop:?}"
    );

    rimz::harness::run::cancel(store.paths(), store.runtime_paths(), &record.run_id).unwrap();

    let history = store.list_message_history().unwrap();
    let withdrawn = history
        .iter()
        .find(|message| message.message_id == stop.message_id)
        .unwrap_or_else(|| panic!("stop withdrawn into history: {history:?}"));
    assert_eq!(
        (withdrawn.status, withdrawn.last_error.as_deref()),
        (
            MessageStatus::Canceled,
            Some("child run canceled before delivery")
        )
    );
    assert!(store.list_messages().unwrap().is_empty());
    // A run-linked record keeps its premise in `about_run`, not `premises`; show still names
    // the broken premise as the withdrawal.
    let shown = run_success(
        env.rimz()
            .args(["message", "show", stop.message_id.as_str()]),
        "show the withdrawn stop",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("withdrawn") && !shown.contains("last_error"),
        "{shown}"
    );
    assert!(
        !trace_lines(&trace).iter().any(|line| is_paste_start(line)),
        "a withdrawn stop is never typed"
    );
}

#[test]
fn interrupt_codex_without_signal_warns_after_window() {
    interrupt_without_signal(false);
}

#[test]
fn interrupt_queued_without_signal_warns_after_window() {
    interrupt_without_signal(true);
}

fn interrupt_without_signal(queued: bool) {
    let (env, panes) = interrupt_fixture("codex");
    let id = queued.then(|| queue_add(&env, "@codex", "new direction"));
    let trace = env.project_root.join("interrupt-unconfirmed.log");
    let released = trace.with_extension("escape-released");
    let window = Duration::from_millis(200);
    let mut command = traced_rimz(&env, &trace);
    command
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env(
            "RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS",
            window.as_millis().to_string(),
        )
        .env("RIMZ_TEST_ZELLIJ_HOLD_ESCAPE", "1");
    if let Some(id) = id {
        command.args(["message", "interrupt", &id]);
    } else {
        command.args(["message", "--interrupt", "@codex", "new direction"]);
    }
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let child = wait_for_interrupt_key(child, &trace, "codex");
    // Hold the key a full window, so one opened before the press has elapsed by the release.
    std::thread::sleep(window);
    // Start before releasing the key so scheduling lag cannot shorten the measured window.
    let confirmation_started = Instant::now();
    std::fs::write(released, b"").unwrap();
    std::thread::sleep(window / 2);
    assert!(
        !trace_lines(&trace).iter().any(|line| is_paste_start(line)),
        "nothing is typed before the bound"
    );
    let output = child.wait_with_output().unwrap();
    let confirmation_wait = confirmation_started.elapsed();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("interrupt not confirmed"), "{stderr}");
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.contains("interrupt not confirmed"))
            .count(),
        1
    );
    for text in [
        "@codex",
        "200",
        "may still be running",
        "rimz pane capture @codex",
        "Interrupt",
        "trusted",
        "rimz doctor",
    ] {
        assert!(stderr.contains(text), "missing {text}: {stderr}");
    }
    assert!(confirmation_wait >= window, "{confirmation_wait:?}");
    assert!(confirmation_wait < COMMAND_TIMEOUT, "{confirmation_wait:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("sent to @codex"));
    let lines = trace_lines(&trace);
    let escape = lines.iter().position(|line| is_escape_key(line)).unwrap();
    assert_eq!(
        keys_after_text(&lines[escape..], "new direction"),
        send_now_keys("codex"),
        "the bound elapsing still types the text and submits it: {lines:?}"
    );
    assert_eq!(
        env.store().list_messages().unwrap()[0].status,
        MessageStatus::Sent
    );
}

/// A running Codex's interrupt held after its stop wait while `during` acts on the store,
/// given the message id; returns the send's output and its trace.
fn interrupt_held_after_its_stop(
    force: bool,
    during: impl FnOnce(&Env, &str),
) -> (Env, std::process::Output, Vec<String>) {
    let (env, panes) = interrupt_fixture("codex");
    let hold = DeliveryRendezvous::new(&env, "after-interrupt-stop");
    let trace = env.project_root.join("interrupt-held.log");
    let mut command = traced_rimz(&env, &trace);
    command
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "50")
        .env("RIMZ_TEST_MESSAGE_AFTER_INTERRUPT_STOP", &hold.path)
        .args(["message", "--interrupt", "@codex", "new direction"]);
    if force {
        command.arg("--force");
    }
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut held = hold.arrive();
    let id = env.store().list_messages().unwrap()[0]
        .message_id
        .to_string();
    during(&env, &id);
    held.write_all(&[0]).unwrap();
    let output = child.wait_with_output().unwrap();
    let lines = trace_lines(&trace);
    assert_eq!(
        lines.iter().filter(|line| is_escape_key(line)).count(),
        1,
        "{lines:?}"
    );
    (env, output, lines)
}

/// A message canceled while its interrupt waits for the stop is never typed.
#[test]
fn an_interrupt_canceled_during_its_stop_wait_types_nothing() {
    let (env, output, lines) = interrupt_held_after_its_stop(false, |env, id| {
        run_success(env.rimz().args(["message", "cancel", id]), "cancel");
    });
    assert!(
        !lines.iter().any(|line| is_paste_start(line)),
        "{output:?}\n{lines:?}"
    );
    let history = env.store().list_message_history().unwrap();
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0].status, MessageStatus::Canceled, "{history:?}");
    assert!(env.store().list_messages().unwrap().is_empty());
}

/// A permission prompt raised while an interrupt waits for the stop holds the text back from
/// an unforced interrupt; a forced one still types it and presses send-now.
#[test]
fn a_prompt_raised_during_the_stop_wait_holds_only_an_unforced_interrupt() {
    for force in [false, true] {
        let (_env, output, lines) = interrupt_held_after_its_stop(force, |env, _| {
            append_lifecycle(
                env,
                "codex",
                "PermissionRequest",
                "sess-interrupt",
                LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: AskKind::Permission,
                    ask_id: None,
                    detail: None,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                },
                |_| {},
            );
        });
        if force {
            assert_eq!(
                keys_after_text(&lines, "new direction"),
                send_now_keys("codex"),
                "{output:?}\n{lines:?}"
            );
        } else {
            assert!(
                !lines.iter().any(|line| is_paste_start(line)),
                "{output:?}\n{lines:?}"
            );
        }
    }
}

/// An interrupt that pressed its key never compacts first; one to a resting receiver, which
/// presses no key, still does.
#[test]
fn only_a_keyless_interrupt_compacts_first() {
    for resting in [false, true] {
        let (env, panes) = interrupt_fixture("claude");
        if resting {
            append_lifecycle(
                &env,
                "claude",
                "Stop",
                "sess-interrupt",
                LifecycleSignal::TurnInterrupted { turn_id: None },
                |_| {},
            );
        }
        seed_context_fill(&env, "sess-interrupt", 80);
        let trace = env.project_root.join("interrupt-compact.log");
        let mut child = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "10000")
            .args([
                "message",
                "--interrupt",
                "@claude",
                "--smart-compact",
                "70%",
                "--",
                "go",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !resting {
            child = wait_for_interrupt_key(child, &trace, "claude");
            append_lifecycle(
                &env,
                "claude",
                "Stop",
                "sess-interrupt",
                LifecycleSignal::TurnInterrupted { turn_id: None },
                |_| {},
            );
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = trace_lines(&trace);
        assert_eq!(
            lines.iter().filter(|line| is_compact_command(line)).count(),
            usize::from(resting),
            "resting={resting}: {lines:?}"
        );
        assert_eq!(
            keys_after_text(&lines, "go"),
            send_now_keys("claude"),
            "resting={resting}: {lines:?}"
        );
    }
}

#[test]
fn interrupt_codex_presses_escape_then_types() {
    interrupt_order_case("codex", None, false);
}

#[test]
fn interrupt_claude_presses_escape_then_types() {
    interrupt_order_case("claude", None, false);
}

#[test]
fn interrupt_antigravity_presses_escape_then_types() {
    interrupt_order_case("antigravity", None, false);
}

#[test]
fn interrupt_pi_presses_escape_then_types() {
    interrupt_order_case("pi", None, false);
}

#[test]
fn interrupt_grok_presses_ctrl_c_then_types() {
    interrupt_order_case("grok", None, false);
}

/// Another turn starting reads as the stop even while a turn stays open.
#[test]
fn interrupt_confirms_on_a_new_turn() {
    interrupt_stop_case(
        "codex",
        None,
        false,
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
}

/// One send to a fresh `interrupt_fixture` receiver, resting first when `resting`; returns
/// its trace.
fn steer_key_case(kind: &str, resting: bool, args: &[&str], text: &str) -> Vec<String> {
    let (env, panes) = interrupt_fixture(kind);
    if resting {
        append_lifecycle(
            &env,
            kind,
            "Stop",
            "sess-interrupt",
            LifecycleSignal::TurnInterrupted { turn_id: None },
            |_| {},
        );
    }
    let trace = env.project_root.join("steer-key.log");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", panes)
            .args(["message"])
            .args(args)
            .args([&format!("@{kind}"), "--", text]),
        "steer",
    );
    trace_lines(&trace)
}

/// A steer presses its receiver's send-now keys after the text, to a running receiver and a
/// resting one; a boundary send to a resting receiver presses its queue keys.
#[test]
fn steer_presses_send_now_and_a_boundary_send_presses_queue() {
    for (kind, queue) in [
        ("claude", "13"),
        ("codex", "9"),
        ("pi", "27\t91\t49\t51\t59\t51\t117"),
        ("antigravity", "13"),
        ("grok", "13"),
    ] {
        for resting in [false, true] {
            let lines = steer_key_case(kind, resting, &["--steer"], "new direction");
            assert_eq!(
                keys_after_text(&lines, "new direction"),
                send_now_keys(kind),
                "{kind} resting={resting}: {lines:?}"
            );
        }
        let lines = steer_key_case(kind, true, &[], "new direction");
        assert_eq!(
            keys_after_text(&lines, "new direction"),
            [queue],
            "{kind}: {lines:?}"
        );
    }
}

fn open_permission_prompt(env: &Env, kind: &str) {
    append_lifecycle(
        env,
        kind,
        "PermissionRequest",
        "sess-interrupt",
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
        |_| {},
    );
}

/// A forced steer onto an open prompt presses send-now without its leading Enter, which the
/// prompt could take as its answer; keys that are Enter alone stay. Grok's chord is itself a
/// delayed Enter, which an open card takes as its answer under `--force`.
#[test]
fn forced_steer_onto_an_open_prompt_presses_only_the_chord() {
    for (kind, keys) in [
        ("claude", &["24", "19"][..]),
        ("antigravity", &["27\t109"]),
        ("grok", &["13"]),
        ("codex", &["13"]),
        ("pi", &["13"]),
        ("opencode", &["13"]),
    ] {
        let (env, panes) = interrupt_fixture(kind);
        open_permission_prompt(&env, kind);
        let trace = env.project_root.join("forced-steer.log");
        run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", panes)
                .args(["message", "--steer", "--force"])
                .args([&format!("@{kind}"), "--", "new direction"]),
            "forced steer",
        );
        let lines = trace_lines(&trace);
        assert_eq!(
            keys_after_text(&lines, "new direction"),
            keys,
            "{kind}: {lines:?}"
        );
    }
}

#[test]
fn a_steer_parked_for_a_wake_keeps_its_force_when_the_pane_already_woke() {
    let mut outcomes = Vec::new();
    for flags in [&["--steer"][..], &["--steer", "--force"]] {
        let (env, panes) = interrupt_fixture("claude");
        let store = env.store();
        let kind = AgentKind::new_unchecked("claude");
        let session = AgentSessionId::from("sess-interrupt");
        rimz::store::hibernate::record(
            store.paths(),
            rimz::store::hibernate::Entry {
                kind: kind.clone(),
                agent_id: session.clone(),
                pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
                since: jiff::Timestamp::now(),
                reclaimed_bytes: 0,
                wake_error: None,
                wake_retry: None,
                restart: None,
                stage: rimz::store::hibernate::Stage::Hibernating,
                wrapper_pid: None,
                wrapper_start: None,
            },
        )
        .unwrap();
        let wake_lock = store.runtime_paths().locks_dir.join("hibernate.lock");
        let held = rimz::disk::lock::WorkspaceLock::acquire(&wake_lock).unwrap();
        let trace = env.project_root.join("woken-steer.log");
        let mut child = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", panes)
            .arg("message")
            .args(flags)
            .args(["@claude", "--", "new direction"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let waiting = crate::common::wait_for_child_on_lock(
            &mut child,
            &wake_lock,
            crate::common::COMMAND_TIMEOUT,
        );
        assert_eq!(waiting, Ok(None), "{flags:?}");
        let parked = store.list_messages().unwrap();
        assert!(
            matches!(&parked[..], [record] if record.status == MessageStatus::Queued && !record.force),
            "{flags:?}: {parked:?}"
        );
        open_permission_prompt(&env, "claude");
        assert!(rimz::store::hibernate::withdraw(store.paths(), &kind, &session).unwrap());
        drop(held);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{flags:?}: {output:?}");
        let lines = trace_lines(&trace);
        let paste = lines
            .iter()
            .position(|line| is_paste(line, &user_message("new direction")));
        outcomes.push((
            flags.len(),
            message_by_id(&env, &parked[0].message_id).status,
            paste.map(|at| keys_after(&lines, at)),
        ));
    }
    let chord = ["24", "19"].map(str::to_owned).to_vec();
    assert_eq!(
        outcomes,
        [
            (1, MessageStatus::Queued, None),
            (2, MessageStatus::Sent, Some(chord)),
        ]
    );
}

#[test]
fn forced_interrupt_onto_an_open_prompt_presses_full_send_now_not_chord() {
    let mut pressed = Vec::new();
    let mut expected = Vec::new();
    for (kind, chord, queue) in [
        ("claude", &["24", "19"][..], &["13"][..]),
        ("antigravity", &["27\t109"][..], &["13"][..]),
    ] {
        for (mode, args, keys) in [
            ("steer", &["--steer", "--force"][..], chord),
            (
                "interrupt",
                &["--interrupt", "--force"][..],
                send_now_keys(kind),
            ),
            ("boundary", &["--force"][..], queue),
        ] {
            let (env, panes) = interrupt_fixture(kind);
            open_permission_prompt(&env, kind);
            let trace = env
                .project_root
                .join(format!("open-prompt-{kind}-{mode}.log"));
            run_success(
                traced_rimz(&env, &trace)
                    .env("RIMZ_TEST_PANE_LIST", &panes)
                    .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "0")
                    .arg("message")
                    .args(args)
                    .args([&format!("@{kind}"), "--", "new direction"]),
                &format!("{kind} {mode}"),
            );
            pressed.push((
                kind,
                mode,
                keys_after_text(&trace_lines(&trace), "new direction"),
            ));
            expected.push((
                kind,
                mode,
                keys.iter().map(|key| (*key).to_owned()).collect(),
            ));
        }
    }
    assert_eq!(pressed, expected);
}

/// The sweep's retry of a forced steer that pressed only the chord waits for the open prompt,
/// then delivers once as a boundary send: whether the first write went unconfirmed or failed, and
/// whether the steer was fresh or of a record queued with `--force`. A kind whose send-now is
/// Enter alone retries past the prompt.
#[test]
fn a_forced_steer_retry_waits_for_the_open_prompt() {
    for (kind, first, retry) in [
        ("claude", "unconfirmed", None),
        ("claude", "failed", None),
        ("claude", "queued", None),
        ("claude", "queued failed", None),
        ("antigravity", "unconfirmed", None),
        ("grok", "unconfirmed", None),
        ("codex", "unconfirmed", Some("9")),
        ("pi", "unconfirmed", Some("27\t91\t49\t51\t59\t51\t117")),
        ("opencode", "unconfirmed", Some("13")),
    ] {
        let case = format!("{kind} {first}");
        let (env, panes) = interrupt_fixture(kind);
        let target = format!("@{kind}");
        let steer = ["message", "--steer", "--force", &target, "--", "hold me"];
        let rimz = |log: &str, args: &[&str]| {
            let mut command = traced_rimz(&env, log);
            command
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
                .args(args);
            command
        };
        if first.starts_with("queued") {
            let queued = run_success(
                &mut rimz(
                    "queue.log",
                    &["message", "--force", &target, "--", "hold me"],
                ),
                &case,
            );
            let id = queued_id_from_stdout(&env, &queued.stdout);
            open_permission_prompt(&env, kind);
            let mut command = rimz("first.log", &["message", "steer", &id]);
            if first == "queued failed" {
                command.env("RIMZ_TEST_ZELLIJ_MODE", "fail-write");
            }
            let steered = command.output().expect("steer");
            assert_eq!(
                steered.status.success(),
                first == "queued",
                "{case}: {steered:?}"
            );
        } else {
            open_permission_prompt(&env, kind);
            let mut command = rimz("first.log", &steer);
            if first == "failed" {
                command.env("RIMZ_TEST_ZELLIJ_MODE", "fail-write");
            }
            run_success(&mut command, &case);
        }
        for pass in ["sweep-0.log", "sweep-1.log"] {
            run_success(&mut rimz(pass, &["message", "sweep"]), &case);
            let lines = trace_lines(&env.project_root.join(pass));
            match retry {
                Some(key) => assert_eq!(keys_after_text(&lines, "hold me"), [key], "{case}"),
                None => assert!(
                    !lines.iter().any(|line| line.contains("\taction\twrite\t")),
                    "{case}: {lines:?}"
                ),
            }
        }
        if retry.is_some() {
            continue;
        }
        let held = &env.store().list_pending_messages().expect("pending")[0];
        assert_eq!(held.status, MessageStatus::Queued, "{case}");
        assert_eq!(
            (held.attempts, held.unconfirmed_sends),
            (1, u32::from(!first.ends_with("failed"))),
            "{case}"
        );

        append_lifecycle(
            &env,
            kind,
            "Stop",
            "sess-interrupt",
            LifecycleSignal::TurnInterrupted { turn_id: None },
            |_| {},
        );
        run_success(&mut rimz("answered.log", &["message", "sweep"]), &case);
        let lines = trace_lines(&env.project_root.join("answered.log"));
        assert_eq!(keys_after_text(&lines, "hold me"), ["13"], "{case}");
    }
}

#[test]
fn interrupt_queued_record_presses_escape_then_types() {
    interrupt_order_case("codex", Some("sess-interrupt"), false);
}

#[test]
fn interrupt_queued_provisional_id_confirms_registered_session() {
    interrupt_order_case("codex", Some("launch_interrupt"), false);
}

#[test]
fn interrupt_force_pastes_past_native_ask() {
    interrupt_order_case("claude", None, true);
}

#[test]
fn interrupt_codex_force_confirms_past_native_ask() {
    interrupt_order_case("codex", None, true);
}

#[test]
fn interrupt_waiting_refuses_before_record() {
    let (env, panes) = interrupt_fixture("claude");
    push_pending_agent_ask(&env, "sess-interrupt");
    let trace = env.project_root.join("interrupt-refused.log");
    let output = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", panes)
        .args(["message", "--interrupt", "@claude", "new direction"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--force"));
    assert!(
        env.store().list_messages().unwrap().is_empty(),
        "refuse before persisting"
    );
    assert!(
        env.store().list_message_history().unwrap().is_empty(),
        "refusal must not terminalize a newly written record"
    );
    assert!(trace_lines(&trace).is_empty());
}

#[test]
fn auto_review_permission_refuses_steer_and_interrupt_with_review_wording() {
    for flag in ["--steer", "--interrupt"] {
        let (env, panes) = interrupt_fixture("codex");
        append_lifecycle(
            &env,
            "codex",
            "PermissionRequest",
            "sess-interrupt",
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Permission,
                ask_id: Some(rimz::ids::AskId::new()),
                detail: Some("shell: cargo test".to_owned()),
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            |observation| observation.launch.mode = Some(rimz::agents::PermissionMode::Auto),
        );
        let trace = env.project_root.join("review-refused.log");
        let output = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", panes)
            .args(["message", flag, "@codex", "new direction"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("provider's automatic review"),
            "{flag}: {stderr}"
        );
        assert!(stderr.contains("retry shortly or pass --force"), "{stderr}");
        assert!(!stderr.contains("waiting on your input"), "{stderr}");
        assert!(trace_lines(&trace).iter().all(|line| is_mux_read(line)));
        if flag == "--interrupt" {
            assert!(env.store().list_messages().unwrap().is_empty());
            assert!(env.store().list_message_history().unwrap().is_empty());
        }
    }
}

#[test]
fn interrupt_idle_skips_escape() {
    for kind in ["claude", "antigravity", "grok"] {
        let (env, panes) = interrupt_fixture(kind);
        append_lifecycle(
            &env,
            kind,
            "Stop",
            "sess-interrupt",
            LifecycleSignal::TurnInterrupted { turn_id: None },
            |_| {},
        );
        let trace = env.project_root.join("interrupt-idle.log");
        let output = run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", panes)
                .args([
                    "message",
                    "--interrupt",
                    &format!("@{kind}"),
                    "new direction",
                ]),
            "interrupt idle",
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("sent to"));
        let lines = trace_lines(&trace);
        assert!(
            !lines.iter().any(|line| is_interrupt_key(kind, line)),
            "{kind}"
        );
        assert_eq!(
            keys_after_text(&lines, "new direction"),
            send_now_keys(kind),
            "{kind}: {lines:?}"
        );
        assert_eq!(
            env.store().list_messages().unwrap()[0].status,
            MessageStatus::Sent
        );
    }
}

#[test]
fn interrupt_failed_turn_skips_escape_while_running_gets_it() {
    let (env, panes) = interrupt_fixture("claude");
    for failed in [false, true] {
        if failed {
            seed_turn_error(&env, "sess-interrupt", TurnErrorClass::Failed, false);
        }
        let snapshot = env.store().snapshot_cached().unwrap();
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-interrupt")
            .unwrap();
        assert_eq!(agent.status, rimz::agents::AgentStatus::Running);
        let trace = env
            .project_root
            .join(format!("interrupt-provider-error-{failed}.log"));
        run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "200")
                .args(["message", "--interrupt", "@claude", "new direction"]),
            "interrupt provider error",
        );
        let lines = trace_lines(&trace);
        assert_eq!(
            keys_after_text(&lines, "new direction"),
            send_now_keys("claude"),
            "failed={failed}: {lines:?}"
        );
        assert_eq!(
            lines.iter().filter(|line| is_escape_key(line)).count(),
            usize::from(!failed),
            "failed={failed}: {lines:?}"
        );
    }
}

#[test]
fn interrupt_unbound_live_pane_refuses_before_record() {
    let env = Env::new();
    env.record(&env.project_root);
    let panes = env.write_pane_fixture(&[agent_pane(&env, "codex")]);
    let output = traced_rimz(&env, "interrupt-unbound.log")
        .env("RIMZ_TEST_PANE_LIST", panes)
        .args(["message", "--interrupt", "@codex", "new direction"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no durable session"));
    assert!(env.store().list_messages().unwrap().is_empty());
}

#[test]
fn interrupt_without_live_pane_parks_with_interrupt_hint() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-interrupt",
        LifecycleSignal::Registered,
        |_| {},
    );
    let panes = env.write_pane_fixture(&[]);
    let output = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", panes).args([
            "message",
            "--interrupt",
            "@claude",
            "new direction",
        ]),
        "interrupt absent pane",
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("rimz message interrupt"));
    assert_eq!(
        env.store().list_messages().unwrap()[0].status,
        MessageStatus::Queued
    );
}

#[test]
fn interrupt_queued_record_refuses_claimed_and_terminal() {
    let (env, _) = interrupt_fixture("claude");
    let id = MessageId::parse(&queue_add(&env, "@claude", "new direction")).unwrap();
    env.store()
        .claim_message_for_steer(&id, jiff::Timestamp::now())
        .unwrap()
        .unwrap();
    let output = env
        .rimz()
        .args(["message", "interrupt", id.as_str()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("delivery in progress"));
    env.store()
        .cancel_message(&id, "rimz-test", "test cancellation")
        .unwrap();
    let output = env
        .rimz()
        .args(["message", "interrupt", id.as_str()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requeue"));
}

#[test]
fn interrupt_conflicts_with_other_timing_modes() {
    let env = Env::new();
    for flags in [
        vec!["--steer"],
        vec!["--on", "any"],
        vec!["--schedule", "1m"],
        vec!["--after", "@claude"],
        vec!["--when", "@claude idle 1m"],
    ] {
        let output = env
            .rimz()
            .args(["message", "--interrupt", "@claude", "text"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
    }
}

#[test]
fn interrupt_refuses_create_policy_before_delivery() {
    let (env, panes) = interrupt_fixture("claude");
    let output = traced_rimz(&env, "interrupt-create.log")
        .env("RIMZ_TEST_PANE_LIST", panes)
        .args([
            "message",
            "--interrupt",
            "--create",
            "@claude",
            "new direction",
        ])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "interrupt requires an existing durable recipient, not create-on-miss"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("remove --create"));
    assert!(env.store().list_messages().unwrap().is_empty());
}

#[test]
fn message_cancel_and_clear_respect_ids_targets_and_channel_lanes() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-queue", "feature-q", &[]);

    let first = queue_add(&env, "@claude", "first task");
    let second = queue_add(&env, "@claude", "second task");
    let third = queue_add(&env, "@claude", "third task");
    let shown = |id: &str| MessageId::parse(id).unwrap().shown();
    let missing = "msg_0000000000009999";
    let missing_shown = "msg_00009999";
    let canceled = env
        .rimz()
        .args([
            "message",
            "cancel",
            &shown(&first),
            missing,
            missing_shown,
            &second,
        ])
        .output()
        .expect("mixed cancel");
    assert!(!canceled.status.success(), "missing ID reports failure");
    let stdout = String::from_utf8_lossy(&canceled.stdout);
    assert!(
        stdout.contains(&format!("canceled {}\n", shown(&first))),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("{missing} cannot be canceled")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("{missing_shown} cannot be canceled")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("canceled {}\n", shown(&second))),
        "{stdout}"
    );
    assert!(
        !stdout.contains(&first) && !stdout.contains(&second),
        "{stdout}"
    );

    let alias = queue_add(&env, "@claude", "alias task");
    let alias_output = run_success(
        env.rimz().args(["message", "remove", &alias]),
        "remove alias",
    );
    assert!(
        String::from_utf8_lossy(&alias_output.stdout)
            .contains(&format!("canceled {}", shown(&alias)))
    );

    let cleared = run_success(
        env.rimz().args(["message", "clear", "@claude"]),
        "queue clear",
    );
    let cleared_stdout = String::from_utf8_lossy(&cleared.stdout);
    assert!(cleared_stdout.contains("canceled 1 message(s) for @claude"));
    assert!(cleared_stdout.contains(&shown(&third)), "{cleared_stdout}");
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    let canceled_ids = list_message_ids(
        &env,
        &["message", "list", "--all", "--status", "canceled", "--json"],
        None,
    );
    assert!(canceled_ids.contains(&first));

    let methods: Vec<String> = env
        .read_events()
        .into_iter()
        .map(|event| event.method)
        .filter(|method| method.starts_with("message."))
        .collect();
    assert!(methods.iter().any(|method| method == "message.queued"));
    assert!(methods.iter().any(|method| method == "message.canceled"));

    let docs = queue_direct_channel_message(&env, "docs", "docs");
    let docs_team = queue_direct_channel_message(&env, "docs/forge", "forge");
    let ops = queue_direct_channel_message(&env, "ops", "ops");
    let cleared = run_success(
        env.rimz()
            .env(rimz::workspace::ENV_CHANNEL, "docs")
            .args(["message", "clear"]),
        "clear lane",
    );
    let stdout = String::from_utf8_lossy(&cleared.stdout);
    assert!(stdout.contains("canceled 1 message(s) in #docs"));
    assert!(stdout.contains(&shown(&docs)), "{stdout}");
    assert!(!stdout.contains(&shown(&docs_team)), "{stdout}");
    let pending = env.store().list_pending_messages().unwrap();
    let pending_ids: Vec<&str> = pending
        .iter()
        .map(|message| message.message_id.as_str())
        .collect();
    assert_eq!(pending_ids, vec![docs_team.as_str(), ops.as_str()]);

    let other_obs = rimz::agents::AgentLifecycleObservation::new(
        Some(rimz::ids::AgentSessionId::from("sess-other")),
        rimz::agents::LifecycleSignal::Registered,
    );
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "codex",
            "SessionStart",
            &other_obs,
        ))
        .expect("register second agent");
    let other_snapshot = env
        .store()
        .snapshot_cached()
        .expect("snapshot with second agent");
    let other_agent = other_snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-other")
        .expect("second agent present");
    let other_record = MessageRecord::new(
        env.workspace_id.clone(),
        other_agent,
        "other agent task".to_owned(),
        DeliveryGate::Done,
    );
    let other_id = other_record.message_id.to_string();
    env.store()
        .queue_message(&other_record, "rimz-test")
        .expect("queue other agent record");
    let sent_id = queue_add(&env, "@claude", "already sent");
    let sent_record = message_by_id(&env, &MessageId::parse(&sent_id).unwrap());
    env.store()
        .record_sent_batch(&[sent_record], "rimz-test")
        .expect("mark sent");

    let events_before = env.read_events().len();
    let cleared = run_success(
        env.rimz().args(["message", "clear", "@claude"]),
        "clear @claude leaving sent and other agent",
    );
    let clear_stdout = String::from_utf8_lossy(&cleared.stdout);
    assert!(
        clear_stdout.contains("canceled 2 message(s) for @claude"),
        "{clear_stdout}"
    );
    assert!(clear_stdout.contains(&shown(&docs_team)), "{clear_stdout}");
    assert!(clear_stdout.contains(&shown(&ops)), "{clear_stdout}");
    assert!(!clear_stdout.contains(&shown(&sent_id)), "{clear_stdout}");
    assert!(!clear_stdout.contains(&shown(&other_id)), "{clear_stdout}");

    let surviving: std::collections::BTreeMap<String, MessageStatus> = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .map(|message| (message.message_id.to_string(), message.status))
        .collect();
    assert_eq!(
        surviving,
        std::collections::BTreeMap::from([
            (other_id, MessageStatus::Queued),
            (sent_id, MessageStatus::Sent),
        ])
    );
    let clear_events: std::collections::BTreeSet<(String, String, Option<String>)> = env
        .read_events()
        .into_iter()
        .skip(events_before)
        .map(|event| {
            let params = event.params_value();
            (
                event.method,
                params["message_id"].as_str().unwrap_or_default().to_owned(),
                params["reason"].as_str().map(ToOwned::to_owned),
            )
        })
        .collect();
    assert_eq!(
        clear_events,
        std::collections::BTreeSet::from([
            (
                "message.canceled".to_owned(),
                docs_team,
                Some("clear".to_owned()),
            ),
            ("message.canceled".to_owned(), ops, Some("clear".to_owned()),),
        ])
    );
}

#[test]
fn a_shown_id_names_the_newer_record_and_a_stored_id_scans_no_history() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-queue", "feature-q", &[]);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.parent_agent_id.is_none())
        .expect("agent");
    let [older, newer] = [1, 2].map(|clock| {
        let mut message = MessageRecord::new(
            env.workspace_id.clone(),
            agent,
            format!("task {clock}"),
            DeliveryGate::Done,
        );
        message.message_id = fixed_message_id(clock * 100_000_000 + 42);
        env.store()
            .queue_message(&message, "rimz-test")
            .expect("queue message");
        message.message_id
    });
    assert_eq!(older.shown(), newer.shown());
    let canceled = run_success(
        env.rimz().args(["message", "cancel", &newer.shown()]),
        "cancel by shown id",
    );
    assert_eq!(
        String::from_utf8_lossy(&canceled.stdout),
        format!("canceled {}\n", newer.shown())
    );
    let history = env.store().list_message_history().expect("message history");
    assert!(
        history
            .iter()
            .any(|message| message.message_id == newer && message.status == MessageStatus::Canceled),
        "{history:?}"
    );
    assert_eq!(message_by_id(&env, &older).status, MessageStatus::Queued);

    // A malformed history row blocks the scan a shown id needs, never a stored id.
    let history = env.state_path_for(&env.project_root).message_history_dir;
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join("2000-01-01.jsonl"), "{broken\n").unwrap();
    let canceled = run_success(
        env.rimz().args(["message", "cancel", older.as_str()]),
        "cancel by stored id past a malformed history row",
    );
    assert_eq!(
        String::from_utf8_lossy(&canceled.stdout),
        format!("canceled {}\n", older.shown())
    );
}

#[test]
fn message_list_empty_lane_counts_other_visible_rows() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    seed_channel_message(&env, 1, 100, Some("old"), "archived text");
    env.store()
        .archive_channel_messages(&rimz::ids::LaneName::dashed("old"), "archive", "rimz-test")
        .unwrap();
    seed_channel_message(&env, 2, 200, Some("ops"), "private ops text");
    seed_channel_message(&env, 3, 300, Some("review"), "private review text");
    let snapshot = env.store().snapshot_cached().unwrap();
    let system = MessageRecord::new(
        env.workspace_id.clone(),
        &snapshot.agents[0],
        "system text".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed("ops")))
    .with_sender(MessageSender::System);
    env.store().queue_message(&system, "rimz-test").unwrap();
    let output = run_success(env.rimz().args(["message", "list"]), "empty lane");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "no messages in #root. 2 in 2 other lanes, 2 not yet delivered — rimz message list --all --status queued"
    );
    let output = run_success(
        env.rimz().args(["message", "list", "--system"]),
        "all traffic",
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "no messages in #root. 3 in 2 other lanes, 3 not yet delivered — rimz message list --all --status queued"
    );
    let output = run_success(
        env.rimz().args(["message", "list", "--status", "queued"]),
        "filtered lane",
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "no queued messages in #root — rimz message list --all shows every channel"
    );
    let output = run_success(
        env.rimz()
            .args(["message", "list", "--channel", "docs", "@claude"]),
        "filtered target",
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "no messages in #docs — rimz message list --all shows every channel"
    );
    assert!(list_message_ids(&env, &["message", "list", "--json"], None).is_empty());
}

#[test]
fn message_list_empty_lane_counts_delivered_rows_without_queue_hint() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    deliver_direct_channel_message(&env, "docs", "delivered text");
    let output = run_success(env.rimz().args(["message", "list"]), "empty lane");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "no messages in #root. 1 in 1 other lane — rimz message list --all"
    );
}

#[test]
fn message_list_validates_explicit_channels_but_not_ambient() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    seed_channel_message(&env, 1, 100, Some("old"), "old text");
    env.store()
        .archive_channel_messages(&rimz::ids::LaneName::dashed("old"), "archive", "rimz-test")
        .unwrap();
    for args in [
        vec!["message", "list", "--channel", "nope-zz"],
        vec!["message", "list", "@claude#nope-zz"],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "error: no channel #nope-zz\n  known channels: docs, old"
        );
    }
    assert!(
        list_message_ids(
            &env,
            &["message", "list", "--channel", "old", "--json"],
            None
        )
        .is_empty()
    );
    assert!(list_message_ids(&env, &["message", "list", "--json"], Some("never-seen")).is_empty());
}

#[test]
fn message_list_reads_an_explicit_channel_as_a_lane() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    let feat = seed_channel_message(&env, 1, 100, Some("feat-x"), "feat text");
    for channel in ["feat x", "feat/x"] {
        assert_eq!(
            list_message_ids(
                &env,
                &["message", "list", "--channel", channel, "--json"],
                None
            ),
            vec![feat.clone()],
            "{channel}"
        );
    }
}

#[test]
fn message_list_inline_channel_matches_flag_and_all_keeps_other_rows() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    let docs = seed_channel_message(&env, 1, 100, Some("docs"), "docs text");
    let root = seed_channel_message(&env, 2, 200, Some("root"), "root text");
    let inline = list_message_ids(&env, &["message", "list", "@claude#docs", "--json"], None);
    assert_eq!(inline, vec![docs.clone()]);
    assert_eq!(
        inline,
        list_message_ids(
            &env,
            &["message", "list", "--channel", "docs", "@claude", "--json"],
            None
        )
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--all", "@claude#docs", "--json"],
            None
        ),
        vec![root, docs]
    );
    let mismatch = env
        .rimz()
        .args(["message", "list", "@claude#docs", "--channel", "ops"])
        .output()
        .unwrap();
    assert_eq!(mismatch.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("but channel flag names"));
}

#[test]
fn message_list_scopes_orders_and_limits_records() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-docs", "docs", &[]);
    let root = seed_channel_message(&env, 1, 100, Some("root"), "root task");
    let archived_docs = seed_channel_message(&env, 2, 200, Some("docs"), "old docs task");
    env.store()
        .archive_channel_messages(
            &rimz::ids::LaneName::dashed("docs"),
            "test archive",
            "rimz-test",
        )
        .expect("archive docs channel");
    let docs = seed_channel_message(&env, 3, 300, Some("docs"), "docs task");
    let docs_forge = seed_channel_message(&env, 4, 400, Some("docs/forge"), "forge task");
    let ops = seed_channel_message(&env, 5, 500, Some("ops"), "ops task");

    assert_eq!(
        list_message_ids(&env, &["message", "list", "--json"], None),
        vec![root.clone()]
    );
    assert_eq!(
        list_message_ids(&env, &["message", "list", "--json"], Some("docs")),
        vec![docs.clone()]
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--status", "archived", "--json"],
            Some("docs")
        ),
        vec![archived_docs.clone()]
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--channel", "docs/forge", "--json"],
            None
        ),
        vec![docs_forge.clone()]
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--all", "--limit", "2", "--json"],
            None
        ),
        vec![ops.clone(), docs_forge.clone()]
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--all", "--limit", "0", "--json"],
            None
        ),
        vec![ops, docs_forge, docs, archived_docs, root]
    );

    let digest = run_success(env.rimz().args(["message"]), "bare message list");
    assert!(String::from_utf8_lossy(&digest.stdout).contains("→"));
}

#[test]
fn message_list_root_address_correction_lists_the_agents_rows() {
    message_list_root_correction_case(false);
}

#[test]
fn message_list_root_alone_scopes_to_trunks_records() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-root",
        LifecycleSignal::Registered,
        |observation| {
            observation.launch.role = Some("reader".into());
            observation.agent_pid = Some(env.agent_owner_pid());
        },
    );
    let current = queue_add(&env, "@reader#root", "root message");
    let named = seed_channel_message(&env, 1, 100, Some("root"), "named root message");
    let named_main = seed_channel_message(&env, 2, 200, Some("main"), "named main message");
    assert_eq!(
        list_message_ids(&env, &["message", "list", "--json"], Some("root")),
        [current.clone(), named.clone()]
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--channel", "root", "--json"],
            None
        ),
        [current.clone(), named.clone()]
    );
    assert_eq!(
        list_message_ids(&env, &["message", "list", "--json"], Some("main")),
        std::slice::from_ref(&named_main)
    );
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--channel", "main", "--json"],
            None
        ),
        [named_main]
    );
    // Neither trunk's old spelling nor its path names trunk.
    for channel in ["project", env.project_root.to_str().unwrap()] {
        let out = env
            .rimz()
            .args(["message", "list", "--channel", channel, "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{channel}");
    }
    let rows = env.store().list_messages().unwrap();
    let root = rows
        .iter()
        .find(|row| row.message_id.as_str() == current)
        .unwrap();
    assert_eq!(
        root.channel.as_ref().map(rimz::ids::LaneName::as_str),
        Some("root")
    );
    let miss = env
        .rimz()
        .args(["message", "list", "--channel", "missing"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&miss.stderr).trim(),
        "error: no channel #missing\n  known channels: main, root"
    );
}

#[test]
fn message_clear_root_cancels_trunks_records_and_no_old_alias_does() {
    for scope in ["root", "main", "project", "path", "caller"] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            "sess-root",
            LifecycleSignal::Registered,
            |observation| {
                observation.launch.role = Some("reader".into());
                observation.agent_pid = Some(env.agent_owner_pid());
            },
        );
        queue_add(&env, "@reader#root", "root message");
        seed_channel_message(&env, 1, 100, None, "legacy root message");
        seed_channel_message(&env, 2, 200, Some("root"), "named root message");
        seed_channel_message(&env, 3, 300, Some("main"), "named main message");
        seed_channel_message(&env, 4, 400, Some("feature"), "other message");
        let mut command = env.rimz();
        command.args(["message", "clear"]);
        match scope {
            "caller" => {
                command
                    .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                    .env(rimz::harness::launch::ENV_AGENT_ID, "sess-root");
            }
            "path" => {
                command.arg("--channel").arg(&env.project_root);
            }
            channel => {
                command.args(["--channel", channel]);
            }
        }
        if matches!(scope, "project" | "path") {
            // Neither trunk's old spelling nor its path names trunk now.
            command.output().unwrap();
            let rows = env.store().list_messages().unwrap();
            assert_eq!(rows.len(), 5, "{scope}: {rows:?}");
            continue;
        }
        let output = run_success(&mut command, "clear lane");
        // A record with no lane is in no lane, trunk's included.
        let mut rows = env
            .store()
            .list_messages()
            .unwrap()
            .into_iter()
            .map(|row| row.text)
            .collect::<Vec<_>>();
        rows.sort();
        if scope == "main" {
            assert_eq!(
                rows,
                [
                    "legacy root message",
                    "named root message",
                    "other message",
                    "root message",
                ],
                "{scope}"
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("in #main"));
            let history = env.store().list_message_history().unwrap();
            assert_eq!(history.len(), 1);
            assert!(
                history
                    .iter()
                    .all(|row| row.status == MessageStatus::Canceled)
            );
            continue;
        }
        assert_eq!(
            rows,
            ["legacy root message", "named main message", "other message"],
            "{scope}"
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("in #root"));
        let history = env.store().list_message_history().unwrap();
        assert_eq!(history.len(), 2);
        assert!(
            history
                .iter()
                .all(|row| row.status == MessageStatus::Canceled)
        );
    }
}

#[test]
fn message_list_root_flag_correction_lists_the_agents_rows() {
    message_list_root_correction_case(true);
}

fn message_list_root_correction_case(flag: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-root",
        LifecycleSignal::Registered,
        |observation| {
            observation.launch.role = Some("reader".to_owned());
            observation.agent_pid = Some(env.agent_owner_pid());
        },
    );
    let legacy = seed_channel_message(&env, 1, 100, None, "legacy root message");
    let current = queue_add(&env, "@reader#root", "current root message");
    let mut command = env.rimz();
    command
        .env(rimz::workspace::ENV_CHANNEL, "scratch")
        .args(["message", "list", "@reader", "--json"]);
    if flag {
        seed_channel_message(&env, 2, 200, Some("scratch"), "another lane message");
        command.args(["--channel", "scratch"]);
    }
    let miss = command.output().unwrap();
    assert!(!miss.status.success());
    let stderr = String::from_utf8_lossy(&miss.stderr);
    let correction = stderr
        .lines()
        .find_map(|line| line.trim().strip_prefix("try: "))
        .unwrap_or_else(|| panic!("missing correction: {stderr}"));
    let argv = shlex::split(correction).unwrap();
    let output = run_success(
        env.rimz()
            .env(rimz::workspace::ENV_CHANNEL, "scratch")
            .args(&argv[1..]),
        "corrected root inbox",
    );
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ids = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    // The record with no lane is in no inbox, trunk's included.
    assert_eq!(ids, [current.as_str()], "{correction}: {legacy}");
    let digest = run_success(
        env.rimz()
            .env(rimz::workspace::ENV_CHANNEL, "scratch")
            .args(["message", "list", "@reader#root", "--status", "archived"]),
        "empty root inbox",
    );
    let text = String::from_utf8_lossy(&digest.stdout);
    assert!(text.contains("no archived messages in #root"), "{text}");
}

#[test]
fn message_list_target_follows_stamped_and_worktree_record_channels() {
    for stamped in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            "sess-reader",
            LifecycleSignal::Registered,
            |observation| {
                observation.launch.role = Some("reader".to_owned());
                observation.agent_pid = Some(env.agent_owner_pid());
                if stamped {
                    observation.launch.lane = Some(stamped_lane(&env, &env.project_root, "docs"));
                } else {
                    observation.worktree_path =
                        Some(env.home_root.join("docs").display().to_string());
                }
            },
        );
        let id = queue_add(&env, "@reader#docs", "docs message");
        assert_eq!(
            list_message_ids(
                &env,
                &["message", "list", "@reader#docs", "--json"],
                Some("scratch"),
            ),
            [id],
            "stamped={stamped}"
        );
        let digest = run_success(
            env.rimz()
                .env(rimz::workspace::ENV_CHANNEL, "scratch")
                .args(["message", "list", "@reader#docs", "--status", "archived"]),
            "empty docs inbox",
        );
        let text = String::from_utf8_lossy(&digest.stdout);
        assert!(text.contains("no archived messages in #docs"), "{text}");
    }
}

#[test]
fn message_list_hides_system_traffic_unless_asked() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-conversation", "docs", &[]);
    let human = queue_direct_channel_message(&env, "docs", "human conversation");
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = &snapshot.agents[0];
    let mut system_ids = Vec::new();
    for sender in [
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        },
        MessageSender::System,
    ] {
        let message = MessageRecord::new(
            env.workspace_id.clone(),
            agent,
            "system traffic".to_owned(),
            DeliveryGate::Done,
        )
        .with_channel(Some(rimz::ids::LaneName::dashed("docs")))
        .with_sender(sender);
        env.store().queue_message(&message, "rimz-test").unwrap();
        system_ids.push(message.message_id.to_string());
    }
    queue_direct_channel_message(&env, "ops", "other lane");
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--json", "--limit", "1"],
            Some("docs")
        ),
        vec![human.clone()]
    );
    let all = list_message_ids(
        &env,
        &["message", "list", "--system", "--json"],
        Some("docs"),
    );
    assert_eq!(all.len(), 3);
    assert!(all.contains(&human));
    assert!(system_ids.iter().all(|id| all.contains(id)));
    let conversation = list_message_ids(&env, &["message", "list", "--all", "--json"], None);
    assert_eq!(conversation.len(), 2);
    assert!(system_ids.iter().all(|id| !conversation.contains(id)));

    let digest = run_success(
        env.rimz()
            .env(rimz::workspace::ENV_CHANNEL, "docs")
            .args(["message", "list"]),
        "conversation digest",
    );
    let digest = String::from_utf8_lossy(&digest.stdout);
    assert!(digest.contains("human conversation"));
    assert!(!digest.contains("system traffic"));
    assert!(digest.contains("2 system messages hidden (--system shows them)"));
    let shown = run_success(
        env.rimz().args(["message", "show", &system_ids[0]]),
        "system audit",
    );
    assert!(String::from_utf8_lossy(&shown.stdout).contains("system traffic"));
}

#[test]
fn message_list_folds_machine_repeats_but_keeps_json_records() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-repeats", "docs", &[]);
    let human = queue_direct_channel_message(&env, "docs", "human conversation");
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let mut machine_ids = Vec::new();
    for n in 0..3 {
        let message = MessageRecord::new(
            env.workspace_id.clone(),
            &snapshot.agents[0],
            format!("keepalive {n}"),
            DeliveryGate::Done,
        )
        .with_channel(Some(rimz::ids::LaneName::dashed("docs")))
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::CacheKeepalive,
        });
        env.store().queue_message(&message, "rimz-test").unwrap();
        machine_ids.push(message.message_id.to_string());
    }
    let newest = &short_id(machine_ids.last().unwrap());
    for (limit, expected_rows) in [("0", 2), ("1", 1)] {
        let shown = run_success(
            env.rimz().args([
                "message",
                "list",
                "--channel",
                "docs",
                "--system",
                "--limit",
                limit,
            ]),
            "folded message list",
        );
        let text = String::from_utf8_lossy(&shown.stdout);
        assert_eq!(text.matches(" → ").count(), expected_rows, "{text}");
        assert!(text.contains("queued ×3"), "{text}");
        assert!(text.contains(newest), "{text}");
        assert!(text.contains("keepalive 2"), "{text}");
        assert!(!text.contains(&machine_ids[0]), "{text}");
        if limit == "1" {
            assert!(
                text.contains("... 1 older message hidden (--limit 0 for all)"),
                "{text}"
            );
            assert!(!text.contains(&human), "{text}");
        } else {
            assert!(text.contains(&short_id(&human)), "{text}");
        }
    }
    let all = list_message_ids(
        &env,
        &["message", "list", "--system", "--limit", "0", "--json"],
        Some("docs"),
    );
    let expected = machine_ids
        .iter()
        .rev()
        .cloned()
        .chain([human])
        .collect::<Vec<_>>();
    assert_eq!(all, expected);
    assert_eq!(
        list_message_ids(
            &env,
            &["message", "list", "--system", "--limit", "1", "--json"],
            Some("docs"),
        ),
        vec![machine_ids.last().unwrap().clone()],
        "--json keeps the stored id"
    );

    let mut separate_ids = Vec::new();
    for sender in [
        MessageSender::Harness {
            notice: HarnessNotice::Wait,
        },
        MessageSender::System,
    ] {
        for n in 0..2 {
            let message = MessageRecord::new(
                env.workspace_id.clone(),
                &snapshot.agents[0],
                format!("separate text {n}"),
                DeliveryGate::Done,
            )
            .with_channel(Some(rimz::ids::LaneName::dashed("docs")))
            .with_sender(sender.clone());
            env.store().queue_message(&message, "rimz-test").unwrap();
            separate_ids.push(message.message_id.to_string());
        }
    }
    let shown = run_success(
        env.rimz().args([
            "message",
            "list",
            "--channel",
            "docs",
            "--system",
            "--limit",
            "0",
        ]),
        "distinct message list",
    );
    let text = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(text.matches(" → ").count(), 6, "{text}");
    assert!(text.contains("queued ×3"), "{text}");
    assert!(
        separate_ids.iter().all(|id| text.contains(&short_id(id))),
        "{text}"
    );
    let all = list_message_ids(
        &env,
        &["message", "list", "--system", "--limit", "0", "--json"],
        Some("docs"),
    );
    assert_eq!(
        all,
        separate_ids
            .into_iter()
            .rev()
            .chain(expected)
            .collect::<Vec<_>>()
    );
}

#[test]
fn terminal_history_list_and_show_preserve_content_and_channel_fallback() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-history", "docs", &[]);
    let message_id = deliver_direct_channel_message(&env, "docs", "kept body");

    let listed = run_success(
        env.rimz().args(["message", "list", "--all", "--json"]),
        "message list",
    );
    let parsed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("json");
    let row = parsed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == message_id)
        .expect("history row");
    assert_eq!(row["status"], "delivered");
    assert_eq!(row["text"], "kept body");

    let shown = run_success(
        env.rimz().args(["message", "show", &message_id]),
        "message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("kept body"));
    assert!(shown.contains("TIMELINE"));
    assert!(shown.contains("\n  delivered  "));
    assert!(!shown.contains("message.delivered"));
    assert!(!shown.contains("attempts:"));
    assert!(!shown.contains("unconfirmed_sends:"));
    assert!(!shown.contains("last_error:"));
    assert_second_precision_created(&shown);

    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.parent_agent_id.is_none())
        .expect("agent");
    let mut message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "pre-history body".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed("docs")));
    message.status = MessageStatus::Delivered;
    message.delivered_at = Some(message.enqueued_at);
    let message_id = message.message_id.to_string();
    let event =
        EventEnvelope::message_event(&message, "rimz-test", MessageEventMethod::Delivered, None);
    env.store().append_event(&event).expect("append event");

    let shown = run_success(
        env.rimz().args(["message", "show", &message_id]),
        "textless message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("(content in `rimz transcript @claude#docs`)"),
        "{shown}"
    );
}

#[test]
fn message_requeue_refuses_a_steer_only_wrap_up() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = MessageRecord::new_for_card(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        "soft-cli".into(),
        None,
        "wrap up".into(),
        DeliveryGate::Any,
    );
    record.soft_compact = Some(rimz::store::message::SoftCompactStep::WrapUp);
    store.queue_message(&record, "soft-test").unwrap();
    store
        .cancel_message(&record.message_id, "soft-test", "missed steer")
        .unwrap();
    let output = env
        .rimz()
        .args(["message", "requeue", record.message_id.as_str()])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "a wrap-up cannot be boundary-queued: {output:?}"
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("steer-only") && error.contains("never requeued"),
        "{error}"
    );
    assert!(store.list_messages().unwrap().is_empty());
}

#[test]
fn message_json_preserves_soft_compaction_tags_and_omits_absent_tags() {
    use rimz::store::message::SoftCompactStep;

    for tag in [
        Some(SoftCompactStep::WrapUp),
        Some(SoftCompactStep::Continue),
        None,
    ] {
        for terminal in [false, true] {
            let env = Env::new();
            env.record(&env.project_root);
            let mut record = MessageRecord::new_for_card(
                env.workspace_id.clone(),
                AgentKind::new_unchecked("claude"),
                "soft-cli".into(),
                None,
                "soft compaction".into(),
                DeliveryGate::Any,
            );
            record.soft_compact = tag;
            record.channel = Some(rimz::ids::LaneName::dashed(rimz::ids::LaneName::TRUNK));
            if terminal {
                record.status = MessageStatus::Canceled;
                env.store()
                    .append_event(&EventEnvelope::message_event(
                        &record,
                        "soft-test",
                        MessageEventMethod::Canceled,
                        Some("test settled"),
                    ))
                    .unwrap();
            } else {
                env.store().queue_message(&record, "soft-test").unwrap();
            }
            let listed = run_success(
                env.rimz()
                    .args(["message", "list", "--all", "--system", "--json"]),
                "soft message list",
            );
            let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
            let shown = run_success(
                env.rimz()
                    .args(["message", "show", record.message_id.as_str(), "--json"]),
                "soft message show",
            );
            let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
            for row in [&listed[0], &shown["message"]] {
                assert_eq!(
                    row.get("soft_compact").cloned(),
                    tag.map(|tag| serde_json::to_value(tag).unwrap()),
                    "{row}"
                );
            }
        }
    }
}

#[test]
fn message_edit_and_requeue_enforce_record_lifecycle() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-edit", "edit-message", &[]);
    let queued = run_success(
        env.rimz()
            .args(["message", "--schedule", "60m", "@claude", "--", "old text"]),
        "scheduled message",
    );
    let message_id = queued_id_from_stdout(&env, &queued.stdout);

    let edited = run_success(
        env.rimz().args([
            "message",
            "edit",
            &message_id,
            "--text",
            "new text",
            "--no-schedule",
            "--on",
            "any",
        ]),
        "message edit",
    );
    let stdout = String::from_utf8_lossy(&edited.stdout);
    assert!(stdout.contains(&format!("edited {}", short_id(&message_id))));
    assert!(stdout.contains("text, gate, schedule"));

    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "new text");
    assert_eq!(pending[0].gate, DeliveryGate::Any);
    assert_eq!(pending[0].not_before, None);

    let shown = run_success(
        env.rimz().args(["message", "show", &message_id]),
        "message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("new text"));
    assert!(shown.contains("\n  edited  "));
    assert!(shown.contains("text, gate, schedule"));

    let edited = env
        .rimz()
        .args(["message", "edit", &message_id])
        .output()
        .expect("message edit");

    assert!(!edited.status.success());
    assert!(String::from_utf8_lossy(&edited.stderr).contains("nothing to edit"));

    let open = env
        .rimz()
        .args(["message", "requeue", &message_id, "--text", "blocked"])
        .output()
        .expect("requeue open record");
    assert!(!open.status.success());
    assert!(String::from_utf8_lossy(&open.stderr).contains("still queued"));

    let message = message_by_id(&env, &MessageId::parse(&message_id).expect("message id"));
    let message = env
        .store()
        .claim_delivery_batch(
            &message.message_id,
            rimz::agents::AgentStatus::Idle,
            jiff::Timestamp::now(),
        )
        .expect("claim message")
        .expect("claimed")
        .remove(0);
    env.store()
        .record_send_error(&message, "terminal failure", "rimz-test")
        .expect("terminalize message");
    // A wake stamp that cannot be written must not fail a requeue whose copy is already durable,
    // or the user's retry queues a second copy.
    let wake_stamp = env.runtime_paths().lane_path("message-wake.json");
    let _ = std::fs::remove_file(&wake_stamp);
    std::fs::create_dir(&wake_stamp).expect("block the wake stamp");
    let requeued = run_success(
        env.rimz()
            .args(["message", "requeue", &message_id, "--text", "try again"]),
        "requeue terminal record",
    );
    assert!(
        String::from_utf8_lossy(&requeued.stdout)
            .contains(&format!("(from {})", short_id(&message_id)))
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_ne!(pending[0].message_id.as_str(), message_id);
    assert_eq!(pending[0].text, "try again");
    assert_eq!(pending[0].gate, DeliveryGate::Any);
    assert_eq!(pending[0].status, MessageStatus::Queued);
}

#[test]
fn receiver_end_archives_open_messages() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ended", "docs", &[]);
    let message_id = queue_add_in_channel(&env, "docs", "@claude", "stale task");

    run_hook(
        &env,
        json!({
            "hook_event_name": "SessionEnd",
            "session_id": "sess-ended",
            "worktree_branch": "docs",
        }),
        &[],
    );

    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .read_events()
        .into_iter()
        .find(|event| event.method == "message.archived")
        .expect("archived event");
    let params = archived.params_value();
    assert_eq!(params["message_id"], message_id);
    assert_eq!(params["reason"], "receiver ended");

    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "child",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.launch.parent_agent_id = Some("sess-ended".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        },
    );
    let child_message_id = queue_add(&env, "@otter", "child task");
    run_hook(
        &env,
        json!({ "hook_event_name": "SessionEnd", "session_id": "child" }),
        &[],
    );

    let archived = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.archived"
                && event.params_value()["message_id"] == child_message_id
        })
        .expect("child archived event");
    assert_eq!(
        archived.params_value()["reason"],
        "receiver ended; rimz message @otter#root resumes it"
    );
}

#[test]
fn receiver_end_tells_the_agent_sender_and_arms_the_wake_stamp() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-end-sender", "sender-lane", &[]);
    register_running_agent(&env, "sess-end-receiver", "receiver-lane", &[]);
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let card = |session: &str| {
        snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == session)
            .unwrap()
    };
    let (sender, receiver) = (card("sess-end-sender"), card("sess-end-receiver"));
    let sent = MessageRecord::new(
        env.workspace_id.clone(),
        receiver,
        "handoff".into(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Agent {
        kind: sender.kind.clone(),
        agent_id: Some(sender.agent_id.clone()),
        name: sender.name.clone(),
        profile: None,
        role: None,
        channel: sender.lane_name(),
    });
    store.queue_message(&sent, "rimz-test").unwrap();
    let _ = std::fs::remove_file(wake_stamp_path(&env));

    run_hook(
        &env,
        json!({
            "hook_event_name": "SessionEnd",
            "session_id": "sess-end-receiver",
            "worktree_branch": "receiver-lane",
        }),
        &[],
    );

    let live = store.list_messages().unwrap();
    assert_eq!(live.len(), 1, "the ending leaves only the sender's notice");
    let notice = &live[0];
    assert_eq!(
        serde_json::to_value(&notice.sender).unwrap()["notice"],
        "message_undelivered"
    );
    assert_eq!(notice.agent_id, sender.agent_id);
    assert!(notice.text.contains(&sent.message_id.shown()));
    assert!(notice.text.contains("receiver ended"));
    let stamp: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).unwrap()).unwrap();
    assert!(
        stamp.is_some_and(|stamp| stamp <= jiff::Timestamp::now()),
        "the notice is due at the elder's next tick"
    );
}

#[test]
fn watched_agent_end_archives_unmet_when_message() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(&env, "claude", "sess-coder", "coder", false, None);
    register_role_agent(&env, "claude", "sess-planner", "planner", true, None);

    let queued = run_success(
        env.rimz().args([
            "message",
            "@coder",
            "--when",
            "@planner running 2h",
            "check planner",
        ]),
        "queue when message",
    );
    let message_id = queued_id_from_stdout(&env, &queued.stdout);

    run_hook(
        &env,
        json!({
            "hook_event_name": "SessionEnd",
            "session_id": "sess-planner",
            "worktree_branch": "feature-planner",
        }),
        &[],
    );

    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .store()
        .list_message_history()
        .expect("history")
        .into_iter()
        .find(|message| message.message_id.as_str() == message_id)
        .expect("archived when message");
    assert_eq!(archived.status, MessageStatus::Archived);
    let reason = archived.last_error.as_deref().expect("expiry reason");
    assert!(reason.starts_with("watched agent @planner"), "{reason}");
    assert!(
        reason.ends_with("ended before 'running 2h' was met"),
        "{reason}"
    );
}

#[test]
fn message_when_latches_met_dwell_and_schedules_future_trip() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let base = register_old_idle_role_agent(&env, "sess-coder", "coder", 120);

    let queued = run_success(
        env.rimz()
            .args(["message", "@coder", "--when", "@coder idle 1m", "ping"]),
        "queue self when",
    );
    let (mut messages, history) = env
        .store()
        .list_messages_and_history()
        .expect("messages or history");
    messages.extend(history);
    assert_eq!(
        messages.len(),
        1,
        "stdout={} stderr={}",
        String::from_utf8_lossy(&queued.stdout),
        String::from_utf8_lossy(&queued.stderr)
    );
    assert_eq!(messages[0].when.len(), 1);
    assert!(messages[0].when[0].met_at.is_some());

    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-coder")
        .expect("coder");
    let condition = |dwell_secs| WhenCondition {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        agent_name: agent.name.clone(),
        launch_id: None,
        address: "@coder".to_owned(),
        status: rimz::agents::AgentStatus::Idle,
        dwell_secs,
        met_at: None,
    };
    let due = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "due".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(agent.lane_name())
    .with_when(vec![condition(60)]);
    let future = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "future".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(agent.lane_name())
    .with_when(vec![condition(3_600)]);
    env.store().queue_message(&due, "rimz-test").unwrap();
    env.store().queue_message(&future, "rimz-test").unwrap();
    let shown = run_success(
        env.rimz()
            .args(["message", "show", future.message_id.as_str()]),
        "show when blocker",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("waiting for @coder idle ≥ 1h — idle"),
        "{shown}"
    );
    assert!(shown.contains("so far"), "{shown}");
    assert!(shown.contains("trips"), "{shown}");
    let listed = run_success(
        env.rimz().args(["message", "list", "--all"]),
        "list when blocker",
    );
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("when @coder idle 1h"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    let panes = env.write_pane_fixture(&[]);

    run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", panes)
            .args(["message", "sweep"]),
        "when sweep",
    );

    let messages = env.store().list_messages().expect("messages");
    let due = messages
        .iter()
        .find(|message| message.message_id == due.message_id)
        .expect("due message");
    assert!(due.when[0].met_at.is_some());
    let future = messages
        .iter()
        .find(|message| message.message_id == future.message_id)
        .expect("future message");
    assert_eq!(future.when[0].met_at, None);
    assert_eq!(future.retry_after, Some(base + Duration::from_secs(3_600)));
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.when_met")
    );
}

#[test]
fn sweep_stamps_conditions_picks_earliest_retry_across_after_and_when_and_archives_gone_when() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let base = register_old_idle_role_agent(&env, "sess-coder", "coder", 120);
    register_role_agent(&env, "claude", "sess-done", "done", false, None);
    register_role_agent(&env, "claude", "sess-busy", "busy", true, None);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let find = |id: &str| {
        snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == id)
            .cloned()
            .expect(id)
    };
    let coder = find("sess-coder");
    let done = find("sess-done");
    let busy = find("sess-busy");
    let after =
        |watched: &rimz::agents::AgentState, address: &str| rimz::store::message::AfterCondition {
            kind: watched.kind.clone(),
            agent_id: watched.agent_id.clone(),
            agent_name: watched.name.clone(),
            launch_id: watched.launch_id.clone(),
            address: address.to_owned(),
            met_at: None,
        };
    let when_coder = |dwell_secs| WhenCondition {
        kind: coder.kind.clone(),
        agent_id: coder.agent_id.clone(),
        agent_name: coder.name.clone(),
        launch_id: coder.launch_id.clone(),
        address: "@coder".to_owned(),
        status: rimz::agents::AgentStatus::Idle,
        dwell_secs,
        met_at: None,
    };
    let gone_when = WhenCondition {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-ghost"),
        agent_name: Some("ghost-agent".to_owned()),
        launch_id: None,
        address: "@ghost".to_owned(),
        status: rimz::agents::AgentStatus::Running,
        dwell_secs: 60,
        met_at: None,
    };
    let stamped = MessageRecord::new(
        env.workspace_id.clone(),
        &coder,
        "stamped".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(coder.lane_name())
    .with_after(vec![after(&done, "@done")])
    .with_when(vec![when_coder(60)]);
    let earliest = MessageRecord::new(
        env.workspace_id.clone(),
        &coder,
        "earliest".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(coder.lane_name())
    .with_after(vec![after(&busy, "@busy")])
    .with_when(vec![when_coder(140)]);
    let gone = MessageRecord::new(
        env.workspace_id.clone(),
        &coder,
        "gone".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(coder.lane_name())
    .with_when(vec![gone_when]);
    queue_messages(&env, &[&stamped, &earliest, &gone]);
    let panes = env.write_pane_fixture(&[]);

    run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", panes)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "120000")
            .args(["message", "sweep"]),
        "condition sweep",
    );

    let (live, history) = env.store().list_messages_and_history().unwrap();
    let live_stamped = live
        .iter()
        .find(|message| message.message_id == stamped.message_id)
        .expect("stamped remains live without pane");
    assert!(
        live_stamped.after[0].met_at.is_some(),
        "met after must be stamped: {live_stamped:?}"
    );
    assert!(
        live_stamped.when[0].met_at.is_some(),
        "met when must be stamped: {live_stamped:?}"
    );
    let live_earliest = live
        .iter()
        .find(|message| message.message_id == earliest.message_id)
        .expect("earliest stays live");
    assert_eq!(live_earliest.after[0].met_at, None, "{live_earliest:?}");
    assert_eq!(live_earliest.when[0].met_at, None, "{live_earliest:?}");
    assert_eq!(
        live_earliest.retry_after,
        Some(base + Duration::from_secs(140)),
        "{live_earliest:?}"
    );
    assert!(
        !live
            .iter()
            .any(|message| message.message_id == gone.message_id),
        "gone when message must leave live queue: {live:?}"
    );
    let archived = history
        .iter()
        .find(|message| message.message_id == gone.message_id)
        .expect("gone when message archived");
    assert_eq!(archived.status, MessageStatus::Archived, "{archived:?}");
    assert_eq!(
        archived.last_error.as_deref(),
        Some("watched agent @ghost ended before 'running 1m' was met"),
        "{archived:?}"
    );
}

#[test]
fn sweep_delivers_harness_wake_to_stamped_daemon_view_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-daemon-view",
        "feature-daemon-view",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let mut pane = agent_pane(&env, "claude");
    pane.view_name = Some("rimzd".to_owned());
    let pane_fixture = env.write_pane_fixture(&[pane]);
    // The wake is queued after Stop: a Stop with a queued head spawns a
    // detached `message deliver` the test cannot await, which would race the sweep.
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-daemon-view",
            "worktree_branch": "feature-daemon-view",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let wake = MessageRecord::new(
        env.workspace_id.clone(),
        &snapshot.agents[0],
        "wait finished".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    env.store().queue_message(&wake, "rimz-test").unwrap();

    let trace_log = env.project_root.join("zellij-daemon-view-wake-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep daemon-view wake",
    );

    assert_eq!(
        message_by_id(&env, &wake.message_id).status,
        MessageStatus::Sent
    );
    assert_text_then_enter(
        &trace_log,
        "Type: WAIT\nFrom: @rimz\nContent:\nwait finished",
    );
}

#[test]
fn sweep_delivers_queued_harness_records_to_the_agents_current_pane_in_order() {
    // `true` stands for a record queued before this rule, which carries on disk
    // the pane it was written for, and the blocker text that pane used to earn.
    for stored_old_pane in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        // Every rimz process here, hooks included, reaches the trace shim rather
        // than a live multiplexer.
        let trace_log = env.project_root.join("zellij-replaced-pane-trace.log");
        let shim = zellij_trace_shim();
        let pane_env = |pane: &'static str| -> Vec<(&'static str, String)> {
            vec![
                ("ZELLIJ_PANE_ID", pane.to_owned()),
                ("RIMZ_ZELLIJ_BIN", shim.display().to_string()),
                ("RIMZ_TEST_ZELLIJ_LOG", trace_log.display().to_string()),
            ]
        };
        let old_pane = pane_env("7");
        let new_pane = pane_env("3");
        let old_pane = as_env(&old_pane);
        let new_pane = as_env(&new_pane);
        let stop = json!({
            "hook_event_name": "Stop",
            "session_id": "sess-replaced-pane",
            "worktree_branch": "feature-replaced-pane",
        });
        register_running_agent(
            &env,
            "sess-replaced-pane",
            "feature-replaced-pane",
            &old_pane,
        );
        run_hook(&env, stop.clone(), &old_pane);
        // A restart resumes the same session in a new pane. The records are queued
        // after its Stop: a Stop with a queued head spawns a detached `message
        // deliver` the test cannot await, which would race the sweeps.
        register_running_agent(
            &env,
            "sess-replaced-pane",
            "feature-replaced-pane",
            &new_pane,
        );
        run_hook(&env, stop, &new_pane);
        let snapshot = env.store().snapshot_cached().expect("snapshot");
        assert_eq!(snapshot.agents.len(), 1, "{:?}", snapshot.agents);
        assert_eq!(
            snapshot.agents[0].pane.as_ref().map(|pane| &pane.pane_id),
            Some(&PaneId::from_parts(MuxName::Zellij, TRACE_PANE))
        );
        let wake = |text: &str| {
            MessageRecord::new(
                env.workspace_id.clone(),
                &snapshot.agents[0],
                text.to_owned(),
                DeliveryGate::Done,
            )
            .with_sender(MessageSender::Harness {
                notice: HarnessNotice::Wait,
            })
        };
        let mut first = wake("first wait finished");
        if stored_old_pane {
            first = first.with_pane_id(PaneId::from_parts(MuxName::Zellij, "terminal_7"));
            first.last_error = Some("stuck: pinned pane zellij:terminal_7 is not live".to_owned());
        }
        let second = wake("second wait finished");
        env.store().queue_message(&first, "rimz-test").unwrap();
        env.store().queue_message(&second, "rimz-test").unwrap();

        let no_panes = env.write_pane_fixture(&[]);
        run_success(
            traced_rimz(&env, &trace_log)
                .env("RIMZ_TEST_PANE_LIST", &no_panes)
                .args(["message", "sweep"]),
            "sweep without a live pane",
        );
        let queued = message_by_id(&env, &first.message_id);
        assert_eq!(queued.status, MessageStatus::Queued);
        assert_eq!(queued.attempts, 0);
        assert_eq!(queued.last_error.as_deref(), Some("stuck: no live pane"));
        assert_eq!(
            message_by_id(&env, &second.message_id).status,
            MessageStatus::Queued
        );
        assert!(trace_lines(&trace_log).is_empty());
        let shown = run_success(
            env.rimz().env("RIMZ_TEST_PANE_LIST", &no_panes).args([
                "message",
                "show",
                first.message_id.as_str(),
            ]),
            "show paneless wake",
        );
        let shown = String::from_utf8_lossy(&shown.stdout);
        assert!(shown.contains("stuck: no live pane"), "{shown}");
        assert!(!shown.contains("pinned"), "{shown}");

        let current = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
        run_success(
            traced_rimz(&env, &trace_log)
                .env("RIMZ_TEST_PANE_LIST", &current)
                .args(["message", "sweep"]),
            "sweep with the agent's current pane",
        );
        for record in [&first, &second] {
            let sent = message_by_id(&env, &record.message_id);
            assert_eq!(sent.status, MessageStatus::Sent, "{}", record.message_id);
            assert_eq!(
                sent.pane_id,
                Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE))
            );
        }
        let lines = trace_lines(&trace_log);
        assert!(
            lines.iter().all(|line| !line.contains("terminal_7")),
            "{lines:?}"
        );
        let at = |text: &str| {
            let payload = text
                .bytes()
                .map(|byte| byte.to_string())
                .collect::<Vec<_>>()
                .join("\t");
            lines
                .iter()
                .enumerate()
                .find_map(|(index, line)| {
                    let column = line.find(&payload)?;
                    line.contains(&format!("\twrite\t--pane-id\t{TRACE_PANE}\t"))
                        .then_some((index, column))
                })
                .unwrap_or_else(|| panic!("no write of `{text}` to {TRACE_PANE}: {lines:?}"))
        };
        assert!(
            at("first wait finished") < at("second wait finished"),
            "{lines:?}"
        );
    }
}

fn as_env<'a>(pairs: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    pairs
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect()
}

#[test]
fn sweep_keeps_follow_up_waiting_for_registration() {
    assert_sweep_registration_wait(false);
}

#[test]
fn sweep_archives_follow_up_after_resumed_child_ends() {
    assert_sweep_registration_wait(true);
}

fn assert_sweep_registration_wait(ends_again: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "test",
        "parent",
        LifecycleSignal::Registered,
        |_| {},
    );
    for signal in [LifecycleSignal::Registered, LifecycleSignal::Ended] {
        append_lifecycle(&env, "claude", "test", "child", signal, |o| {
            o.agent_name = Some("otter".into());
            o.launch.parent_agent_id = Some("parent".into());
            o.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            o.launch.launch_depth = Some(1);
        });
    }
    let store = env.store();
    let receiver = store
        .snapshot()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("otter"))
        .unwrap()
        .clone();
    let now = jiff::Timestamp::now();
    let deadline = now + Duration::from_secs(10);
    let mut record = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "follow up".into(),
        DeliveryGate::Done,
    );
    record.register_by = Some(deadline);
    store.queue_message(&record, "rimz-test").unwrap();
    if ends_again {
        for signal in [LifecycleSignal::Registered, LifecycleSignal::Ended] {
            append_lifecycle(&env, "claude", "test", "child", signal, |_| {});
        }
        let snapshot = store.snapshot().unwrap();
        let ended = snapshot
            .agents
            .iter()
            .find(|agent| record.same_agent_card(agent))
            .unwrap();
        assert!(ended.ended_at.unwrap() > record.enqueued_at);
    }
    let panes = env.write_pane_fixture(&[]);
    run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", "sweep"]),
        "defer resuming child",
    );
    let (queued, history) = store.list_messages_and_history().unwrap();
    let live = queued
        .into_iter()
        .chain(history)
        .find(|message| message.message_id == record.message_id)
        .expect("follow-up retained in the queue or history");
    if ends_again {
        assert_eq!(
            live.status,
            MessageStatus::Archived,
            "the resumed child registered, then ended"
        );
        assert_eq!(
            live.last_error.as_deref(),
            Some("receiver ended; rimz message @otter#root resumes it")
        );
        assert!(store.list_pending_messages().unwrap().is_empty());
        return;
    }
    assert_eq!(live.status, MessageStatus::Queued);
    assert!(store.list_message_history().unwrap().is_empty());
    assert!(
        live.retry_after
            .is_some_and(|wake| wake > now && wake <= deadline),
        "registration wait must defer its wake no later than the deadline: {live:?}"
    );
    let shown = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &panes).args([
            "message",
            "show",
            record.message_id.as_str(),
        ]),
        "show registration wait",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("waiting for @otter#root's resumed provider to start a session"),
        "{shown}"
    );
    assert!(shown.contains(&deadline.to_string()), "{shown}");
    assert!(!shown.contains("resumes it"), "{shown}");
    let shown = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &panes).args([
            "message",
            "show",
            record.message_id.as_str(),
            "--json",
        ]),
        "show registration wait json",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["message"]["register_by"], deadline.to_string());
    assert_eq!(
        shown["delivery"]["check"]["register_by"],
        deadline.to_string()
    );
    store
        .reconcile_stale_messages("rimz-test", deadline, 3)
        .unwrap();
    assert_eq!(
        store
            .list_message_history()
            .unwrap()
            .into_iter()
            .find(|message| message.message_id == record.message_id)
            .expect("expired follow-up in history")
            .status,
        MessageStatus::Expired
    );
    let shown = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &panes).args([
            "message",
            "show",
            record.message_id.as_str(),
        ]),
        "show expired registration",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("expired") && shown.contains(&format!("did not register by {deadline}")),
        "{shown}"
    );
}

#[test]
fn sweep_archives_an_ended_receiver_hidden_from_the_runtime_snapshot() {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "root",
        LifecycleSignal::Registered,
        |_| {},
    );
    let store = env.store();
    let receiver = store.snapshot_cached().unwrap().agents[0].clone();
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "follow up".into(),
        DeliveryGate::Done,
    );
    store.queue_message(&message, "rimz-test").unwrap();
    append_lifecycle(
        &env,
        "claude",
        "rimz.agent-ended",
        "root",
        LifecycleSignal::Ended,
        |_| {},
    );
    assert!(store.snapshot_cached().unwrap().agents.is_empty());
    let panes = env.write_pane_fixture(&[]);
    let shown = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &panes).args([
            "message",
            "show",
            message.message_id.as_str(),
        ]),
        "show ended receiver",
    );
    assert!(
        String::from_utf8_lossy(&shown.stdout).contains("has ended"),
        "{}",
        String::from_utf8_lossy(&shown.stdout)
    );
    run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", "sweep"]),
        "archive ended receiver",
    );
    let archived = store
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|row| row.message_id == message.message_id)
        .expect("ended root archived");
    assert_eq!(archived.status, MessageStatus::Archived);
    assert_eq!(archived.last_error.as_deref(), Some("receiver ended"));
}

#[test]
fn sweep_notifies_agent_senders_once_at_idle_and_busy_thresholds() {
    for (busy, override_ms, threshold) in [
        (false, None, 300_u64),
        (true, None, 1200),
        (false, Some("5000"), 5),
        (true, Some("5000"), 5),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        register_running_agent(&env, "sess-notice-sender", "sender-lane", &[]);
        register_running_agent(&env, "sess-notice-receiver", "receiver-lane", &[]);
        if !busy {
            run_hook(
                &env,
                json!({"hook_event_name": "Stop", "session_id": "sess-notice-receiver"}),
                &[],
            );
        }
        let store = env.store();
        let snapshot = store.snapshot_cached().unwrap();
        let sender = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-notice-sender")
            .unwrap();
        let receiver = snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "sess-notice-receiver")
            .unwrap();
        let origin = MessageSender::Agent {
            kind: sender.kind.clone(),
            agent_id: Some(sender.agent_id.clone()),
            name: sender.name.clone(),
            profile: None,
            role: None,
            channel: sender.lane_name(),
        };
        let mut first = MessageRecord::new(
            env.workspace_id.clone(),
            receiver,
            "first task".into(),
            DeliveryGate::Done,
        )
        .with_sender(origin.clone());
        first.enqueued_at = jiff::Timestamp::now()
            - Duration::from_secs(if busy && override_ms.is_none() {
                300
            } else {
                threshold.saturating_sub(30)
            });
        let mut second = MessageRecord::new(
            env.workspace_id.clone(),
            receiver,
            "second task".into(),
            DeliveryGate::Done,
        )
        .with_sender(origin.clone());
        second.enqueued_at = first.enqueued_at;
        for record in [&first, &second] {
            store.queue_message(record, "rimz-test").unwrap();
        }
        let mut conditional = MessageRecord::new(
            env.workspace_id.clone(),
            receiver,
            "wait for my condition".into(),
            DeliveryGate::Done,
        )
        .with_sender(origin.clone())
        .with_when(vec![WhenCondition {
            kind: receiver.kind.clone(),
            agent_id: receiver.agent_id.clone(),
            agent_name: receiver.name.clone(),
            launch_id: None,
            address: "@receiver".into(),
            status: rimz::agents::AgentStatus::Failed,
            dwell_secs: 60,
            met_at: None,
        }]);
        conditional.enqueued_at = jiff::Timestamp::now() - Duration::from_secs(3600);
        store.queue_message(&conditional, "rimz-test").unwrap();
        let after = MessageRecord::requeue_from(&conditional)
            .with_when(Vec::new())
            .with_after(vec![rimz::store::message::AfterCondition {
                kind: sender.kind.clone(),
                agent_id: sender.agent_id.clone(),
                agent_name: sender.name.clone(),
                launch_id: None,
                address: "@sender".into(),
                met_at: None,
            }]);
        let scheduled = MessageRecord::requeue_from(&conditional)
            .with_when(Vec::new())
            .with_not_before(Some(jiff::Timestamp::now() + Duration::from_secs(3600)));
        let human = MessageRecord::requeue_from(&conditional)
            .with_when(Vec::new())
            .with_sender(MessageSender::Human);
        let harness = MessageRecord::requeue_from(&conditional)
            .with_when(Vec::new())
            .with_sender(MessageSender::Harness {
                notice: HarnessNotice::Wait,
            });
        for mut record in [after, scheduled, human, harness] {
            record.enqueued_at = conditional.enqueued_at;
            store.queue_message(&record, "rimz-test").unwrap();
        }
        let panes = env.write_pane_fixture(&[]);
        let sweep = || {
            let mut command = env.rimz();
            command
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .args(["message", "sweep"]);
            if let Some(value) = override_ms {
                command.env(
                    if busy {
                        "RIMZ_MESSAGE_QUEUED_NOTICE_BUSY_MS"
                    } else {
                        "RIMZ_MESSAGE_QUEUED_NOTICE_IDLE_MS"
                    },
                    value,
                );
            }
            run_success(&mut command, "sweep sender notices");
        };
        let notices = || {
            store
                .list_messages()
                .unwrap()
                .into_iter()
                .filter(|record| {
                    serde_json::to_value(&record.sender).unwrap()["notice"] == "message_queued"
                })
                .collect::<Vec<_>>()
        };
        sweep();
        assert!(notices().is_empty(), "no early notices: busy={busy}");
        for record in [&mut first, &mut second] {
            record.enqueued_at = jiff::Timestamp::now() - Duration::from_secs(threshold);
            store.queue_message(record, "rimz-test").unwrap();
        }
        sweep();
        let queued = notices();
        assert_eq!(
            queued.len(),
            2,
            "each condition-met agent send needs a notice: busy={busy}"
        );
        for record in [&first, &second] {
            let notice = queued
                .iter()
                .find(|notice| notice.text.contains(&record.message_id.shown()))
                .unwrap();
            assert!(
                !notice.text.contains(record.message_id.as_str()),
                "{}",
                notice.text
            );
            assert_eq!(notice.agent_id, sender.agent_id);
            assert_eq!(notice.channel, sender.lane_name());
            assert!(notice.text.contains("stays queued"));
            assert!(notice.text.contains(&format!(
                "rimz message cancel {}",
                record.message_id.shown()
            )));
            assert!(notice.text.contains(if busy {
                "busy in a turn"
            } else {
                "no live pane"
            }));
            let saved = message_by_id(&env, &record.message_id);
            assert_eq!(saved.status, MessageStatus::Queued);
            assert!(!serde_json::to_value(saved).unwrap()["queued_notice_at"].is_null());
        }
        let stamp: Option<jiff::Timestamp> =
            serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).unwrap()).unwrap();
        assert!(stamp.is_some_and(|stamp| stamp <= jiff::Timestamp::now()));
        sweep();
        assert_eq!(notices().len(), 2, "later sweeps cannot repeat notices");
    }
}

#[test]
fn sweep_clears_a_recorded_no_pane_blocker_once_the_pane_returns() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    // Every rimz process here, hooks included, reaches the trace shim rather
    // than a live multiplexer; the empty trace at the end proves none tried.
    let trace_name = "zellij-pane-returns-trace.log";
    let trace = env.project_root.join(trace_name);
    let shim = zellij_trace_shim();
    let pane_env: &[(&str, &str)] = &[
        ("ZELLIJ_PANE_ID", "3"),
        ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
        ("RIMZ_TEST_ZELLIJ_LOG", trace.to_str().expect("trace path")),
    ];
    register_running_agent(&env, "sess-pane-returns", "feature-pane-returns", pane_env);
    // The Stop hook opens the Done gate, so the missing pane is the first blocker the check
    // reaches. The wake is queued after it: a Stop with a queued head spawns a detached
    // `message deliver` the test cannot await, which would race the sweeps below.
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-pane-returns",
            "worktree_branch": "feature-pane-returns",
        }),
        pane_env,
    );
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let wake = MessageRecord::new(
        env.workspace_id.clone(),
        &snapshot.agents[0],
        "wait finished".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Wait,
    });
    env.store().queue_message(&wake, "rimz-test").unwrap();
    let no_panes = env.write_pane_fixture(&[]);
    run_success(
        traced_rimz(&env, trace_name)
            .env("RIMZ_TEST_PANE_LIST", &no_panes)
            .args(["message", "sweep"]),
        "sweep an unbindable wake",
    );
    assert_eq!(
        message_by_id(&env, &wake.message_id).last_error.as_deref(),
        Some("stuck: no live pane")
    );

    // The pane comes back while the agent is mid-turn: the blocker is now the closed gate.
    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-pane-returns",
            "prompt": "working again",
            "worktree_branch": "feature-pane-returns",
        }),
        pane_env,
    );
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    run_success(
        traced_rimz(&env, trace_name)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", "sweep"]),
        "sweep a gated wake",
    );

    let queued = message_by_id(&env, &wake.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.last_error, None);
    let shown = run_success(
        traced_rimz(&env, trace_name)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", "show", wake.message_id.as_str()]),
        "show a gated wake",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(!shown.contains("stuck:"), "{shown}");
    assert!(shown.contains("waiting:"), "{shown}");
    let calls = trace_lines(&trace);
    assert!(calls.is_empty(), "no path may reach zellij: {calls:?}");
}

#[test]
fn live_cohort_prompt_reaches_only_its_leader_from_both_scenes() {
    for scene in ["teams", "agents"] {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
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
            "claude",
            "description: Claude base",
            "Follow instructions.",
        );
        crate::common::write_definition(
            &env,
            "agents",
            "worker",
            "description: Team worker\nharness: claude\ntools: []",
            "Work.",
        );
        crate::common::write_definition(
            &env,
            "teams",
            "forge",
            "leader: planner\nstages: [Plan, Review]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: reviewer, profile: worker, owns: [Review]}",
            "Work together.",
        );
        run_success(
            env.rimz().args(["worktree", "new", "topic"]),
            "worktree topic",
        );
        let worktree =
            rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
        let worktree = std::fs::canonicalize(&worktree).unwrap_or(worktree);
        crate::common::trust_claude_project(&env, &worktree);
        for role in ["planner", "reviewer"] {
            append_lifecycle(
                &env,
                "claude",
                "SessionStart",
                role,
                LifecycleSignal::Registered,
                |observation| {
                    observation.agent_name = Some(role.into());
                    observation.launch.team = Some("forge".into());
                    observation.launch.role = Some(role.into());
                    observation.launch.profile = Some("worker".into());
                    observation.launch.lane = Some(stamped_lane(&env, &worktree, "topic"));
                    observation.worktree_path = Some(worktree.display().to_string());
                    observation.pane_id = Some(PaneId::from_parts(
                        MuxName::Zellij,
                        if role == "planner" {
                            "terminal_1"
                        } else {
                            "terminal_2"
                        },
                    ));
                },
            );
        }
        crate::common::wait::register_agent(
            &env,
            "caller-session",
            "caller-launch",
            "caller",
            LaunchParams::default(),
        );
        crate::common::trust_claude_project(&env, &env.project_root);
        let workspace = env.resolve_workspace(&env.project_root);
        let shim = crate::common::write_env_dump_shim(&env, "claude");
        let panes = env.write_pane_fixture(&["terminal_1", "terminal_2"].map(|id| {
            let mut pane = agent_pane(&env, "claude");
            pane.pane_id = PaneId::from_parts(MuxName::Zellij, id);
            pane.session_name = workspace.session_name.clone();
            pane.cwd = Some(worktree.display().to_string());
            pane
        }));
        let launch = |prompt: Option<&str>, agent_caller: bool, extra: &[&str]| {
            let mut command = traced_rimz(&env, "live-cohort.log");
            command
                .env("PATH", crate::common::path_with_front(&shim))
                .env("ZELLIJ_PANE_ID", "99")
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{} [Created 1s ago]\n", workspace.session_name),
                )
                .args(["--mux", "zellij", scene, "forge", "-w", "topic", "--bg"])
                .args(extra);
            if let Some(prompt) = prompt {
                command.arg(prompt);
            }
            if agent_caller {
                command
                    .env("RIMZ_AGENT_KIND", "claude")
                    .env("RIMZ_AGENT_ID", "caller-launch")
                    .env("RIMZ_AGENT_NAME", "caller");
            }
            command.output().unwrap()
        };
        let no_prompt = launch(None, false, &[]);
        assert!(no_prompt.status.success(), "{no_prompt:?}");
        assert!(env.store().list_messages().unwrap().is_empty());
        let output = launch(Some("review the design"), false, &[]);
        assert!(output.status.success(), "{output:?}");
        let messages = env.store().list_messages().unwrap();
        assert_eq!(messages.len(), 1, "{scene}: {output:?}");
        assert_eq!(messages[0].agent_id, AgentSessionId::from("planner"));
        assert_eq!(messages[0].sender, MessageSender::Human);
        assert_eq!(messages[0].gate, DeliveryGate::Done);
        let receipt = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(receipt.contains("@planner#topic"), "{receipt}");
        assert!(
            receipt.contains("already running; prompt sent to its leader"),
            "{receipt}"
        );
        if scene == "agents" {
            let timed = launch(Some("review the timed design"), false, &["--timeout", "1h"]);
            assert_eq!(timed.status.code(), Some(1), "{timed:?}");
            let error = String::from_utf8_lossy(&timed.stderr);
            assert!(
                error.contains(
                    "already running; a launch that opens no fresh seat cannot carry a stay, schema, or timeout"
                ),
                "{error}"
            );
            assert_eq!(
                env.store().list_messages().unwrap().len(),
                1,
                "nothing was sent"
            );
        }
        let from_agent = launch(Some("review the agent design"), true, &[]);
        assert!(from_agent.status.success(), "{from_agent:?}");
        let messages = env.store().list_messages().unwrap();
        let senders: Vec<_> = messages
            .iter()
            .map(|message| (message.agent_id.as_str(), &message.sender))
            .collect();
        let caller = MessageSender::Agent {
            agent_id: Some(AgentSessionId::from("caller-launch")),
            kind: AgentKind::new_unchecked("claude"),
            name: Some("caller".into()),
            profile: None,
            role: None,
            channel: Some(rimz::ids::LaneName::trunk()),
        };
        assert_eq!(
            senders,
            [("planner", &MessageSender::Human), ("planner", &caller)],
            "{scene}: {from_agent:?}"
        );
        append_lifecycle(
            &env,
            "claude",
            "SessionEnd",
            "planner",
            LifecycleSignal::Ended,
            |_| {},
        );
        let filled = launch(Some("try again"), false, &[]);
        assert!(filled.status.success(), "{scene}: {filled:?}");
        let stderr = String::from_utf8_lossy(&filled.stderr);
        assert!(
            stderr.contains(
                "forge#topic is already running without its planner seat; starting a fresh one"
            ),
            "{scene}: {stderr}"
        );
        assert_eq!(
            env.store().list_messages().unwrap().len(),
            2,
            "{scene}: fresh leader takes prompt as first prompt instead of queueing to reviewer"
        );
        if scene == "agents" {
            run_success(
                env.rimz().args(["worktree", "new", "inline-missing"]),
                "worktree inline-missing",
            );
            let inline_wt = rimz::worktree::worktree_path(
                &env.project_root,
                &Default::default(),
                "inline-missing",
            )
            .unwrap();
            let inline_wt = std::fs::canonicalize(&inline_wt).unwrap_or(inline_wt);
            crate::common::trust_claude_project(&env, &inline_wt);
            append_lifecycle(
                &env,
                "claude",
                "SessionStart",
                "inline-peer",
                LifecycleSignal::Registered,
                |observation| {
                    observation.agent_name = Some("inline-peer".into());
                    observation.launch.profile = Some("claude".into());
                    observation.launch.launch_group = Some("grp-inline".into());
                    observation.launch.launch_ordinal = Some(1);
                    observation.launch.lane =
                        Some(stamped_lane(&env, &inline_wt, "inline-missing"));
                    observation.worktree_path = Some(inline_wt.display().to_string());
                    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_3"));
                },
            );
            let inline_panes = env.write_pane_fixture(&[{
                let mut pane = agent_pane(&env, "claude");
                pane.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_3");
                pane.session_name = workspace.session_name.clone();
                pane.cwd = Some(inline_wt.display().to_string());
                pane
            }]);
            let inline_missing = traced_rimz(&env, "live-cohort.log")
                .env("PATH", crate::common::path_with_front(&shim))
                .env("ZELLIJ_PANE_ID", "99")
                .env("RIMZ_TEST_PANE_LIST", &inline_panes)
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{} [Created 1s ago]\n", workspace.session_name),
                )
                .args([
                    "--mux",
                    "zellij",
                    "agents",
                    "claude:lead,claude",
                    "-w",
                    "inline-missing",
                    "--bg",
                    "try inline",
                ])
                .output()
                .unwrap();
            assert!(!inline_missing.status.success(), "{inline_missing:?}");
            let inline_err = String::from_utf8_lossy(&inline_missing.stderr);
            assert!(
                inline_err.contains("leader is not live") && inline_err.contains("rimz message"),
                "{inline_err}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn provisional_bound_leader_receives_prompt_on_live_and_fill_launches() {
    use rimz::store::event::EventEnvelope;
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};

    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    env.install_agent_hooks("claude");
    crate::common::trust_codex_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    crate::common::write_definition(
        &env,
        "agents",
        "codex-lead",
        "description: Codex leader\nharness: codex\ntools: []",
        "Lead.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "Work.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: planner\nstages: [Plan, Review]\nroles:\n  \
         - {role: planner, profile: codex-lead, owns: [Plan]}\n  \
         - {role: reviewer, profile: worker, owns: [Review]}",
        "Work together.",
    );
    run_success(
        env.rimz().args(["worktree", "new", "topic"]),
        "worktree topic",
    );
    let worktree =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "topic").unwrap();
    let worktree = std::fs::canonicalize(&worktree).unwrap_or(worktree);
    crate::common::trust_codex_project(&env, &worktree);
    crate::common::trust_claude_project(&env, &worktree);
    let workspace = env.resolve_workspace(&env.project_root);
    let lane = rimz::worktree::own_lane(&env.project_root, &worktree);

    let leader_id = AgentSessionId::from("launch_019f2cecea067320b667c5946d266e64");
    let batch = env
        .store()
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                login: LaunchLogin::RoomDefault,
                kind: AgentKind::new_unchecked("codex"),
                agent_id: leader_id.clone(),
                name: AgentLaunchName::Explicit("otter".into()),
                launch: LaunchParams {
                    team: Some("forge".into()),
                    role: Some("planner".into()),
                    profile: Some("codex-lead".into()),
                    lane: Some(lane.clone()),
                    launch_ordinal: Some(0),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: worktree.clone(),
                branch: Some("topic".into()),
                description: None,
            },
        )
        .unwrap();
    let leader_pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    env.store()
        .bind_agent_launch(
            batch.single_identity().unwrap(),
            &workspace.session_name,
            &worktree,
            &leader_pane,
            None,
        )
        .unwrap();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "reviewer-sess",
        LifecycleSignal::Registered,
        |obs| {
            obs.agent_name = Some("lynx".into());
            obs.launch.team = Some("forge".into());
            obs.launch.role = Some("reviewer".into());
            obs.launch.profile = Some("worker".into());
            obs.launch.lane = Some(lane.clone());
            obs.launch.launch_ordinal = Some(1);
            obs.worktree_path = Some(worktree.display().to_string());
            obs.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_2"));
        },
    );

    let shim = crate::common::write_env_dump_shim(&env, "claude");
    let codex_shim = crate::common::write_env_dump_shim(&env, "codex");
    let path_env = format!(
        "{}:{}:{}",
        shim.display(),
        codex_shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let panes = env.write_pane_fixture(&[
        {
            let mut pane = agent_pane(&env, "codex");
            pane.pane_id = leader_pane.clone();
            pane.session_name = workspace.session_name.clone();
            pane.cwd = Some(worktree.display().to_string());
            pane
        },
        {
            let mut pane = agent_pane(&env, "claude");
            pane.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_2");
            pane.session_name = workspace.session_name.clone();
            pane.cwd = Some(worktree.display().to_string());
            pane
        },
    ]);

    let run = |prompt: &str| {
        let mut command = traced_rimz(&env, "provisional-leader.log");
        command
            .env("PATH", &path_env)
            .env("ZELLIJ_PANE_ID", "99")
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .args([
                "--mux", "zellij", "teams", "forge", "-w", "topic", "--bg", prompt,
            ]);
        command.output().unwrap()
    };

    let full = run("hello provisional full");
    assert!(
        full.status.success(),
        "fully live provisional bound leader must accept prompt:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&full.stdout),
        String::from_utf8_lossy(&full.stderr)
    );
    assert!(
        env.store()
            .list_messages()
            .unwrap()
            .iter()
            .any(|msg| msg.agent_id == leader_id && msg.text == "hello provisional full"),
        "expected prompt queued/delivered to provisional leader"
    );

    let end_rev = rimz::agents::AgentLifecycleObservation {
        pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
        worktree_path: Some(worktree.display().to_string()),
        ..rimz::agents::AgentLifecycleObservation::new(
            Some("reviewer-sess".into()),
            LifecycleSignal::Ended,
        )
    };
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &end_rev,
        ))
        .unwrap();

    let filled = run("hello provisional fill");
    assert!(
        filled.status.success(),
        "fill with provisional bound leader must succeed and dispatch prompt:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&filled.stdout),
        String::from_utf8_lossy(&filled.stderr)
    );
    assert!(
        env.store()
            .list_messages()
            .unwrap()
            .iter()
            .any(|msg| msg.agent_id == leader_id && msg.text == "hello provisional fill"),
        "expected fill prompt queued/delivered to provisional leader"
    );
}

#[cfg(unix)]
#[test]
fn fill_prompt_unqueued_failure_exits_one_and_wake_failure_warns_and_exits_zero() {
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    crate::common::trust_claude_project(&env, &env.project_root);
    crate::common::trust_codex_hooks(&env);
    crate::common::trust_codex_project(&env, &env.project_root);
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
        "Work.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "codex-worker",
        "description: Codex worker\nharness: codex\ntools: []",
        "Work.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build, Review]\nroles:\n  \
         - {role: coder, profile: worker, owns: [Build]}\n  \
         - {role: reviewer, profile: codex-worker, owns: [Review]}",
        "Work together.",
    );

    run_success(env.rimz().args(["worktree", "new", "hib"]), "worktree hib");
    let wt_hib =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "hib").unwrap();
    let wt_hib = std::fs::canonicalize(&wt_hib).unwrap_or(wt_hib);
    crate::common::trust_claude_project(&env, &wt_hib);
    crate::common::trust_codex_project(&env, &wt_hib);
    let workspace = env.resolve_workspace(&env.project_root);
    let hib_lane = rimz::worktree::own_lane(&env.project_root, &wt_hib);
    let hib_pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "coder-hib",
        LifecycleSignal::Registered,
        |obs| {
            obs.agent_name = Some("otter".into());
            obs.launch.team = Some("forge".into());
            obs.launch.role = Some("coder".into());
            obs.launch.profile = Some("worker".into());
            obs.launch.lane = Some(hib_lane.clone());
            obs.launch.launch_ordinal = Some(0);
            obs.worktree_path = Some(wt_hib.display().to_string());
            obs.pane_id = Some(hib_pane.clone());
            obs.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "coder-hib",
                env.agent_owner_pid(),
                None,
            ));
        },
    );
    rimz::store::hibernate::record(
        env.store().paths(),
        rimz::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("coder-hib"),
            pane_id: hib_pane.clone(),
            since: jiff::Timestamp::now(),
            reclaimed_bytes: 0,
            wake_error: None,
            wake_retry: None,
            restart: None,
            stage: rimz::store::hibernate::Stage::Hibernating,
            wrapper_pid: Some(env.agent_owner_pid()),
            wrapper_start: rimz::proc::process_start_token(env.agent_owner_pid()),
        },
    )
    .unwrap();
    let hibernate_lock = env.store().runtime_paths().locks_dir.join("hibernate.lock");
    std::fs::create_dir_all(&hibernate_lock).unwrap();

    let shim = crate::common::write_env_dump_shim(&env, "claude");
    let codex_shim = crate::common::write_env_dump_shim(&env, "codex");
    let path_env = format!(
        "{}:{}:{}",
        shim.display(),
        codex_shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let panes = env.write_pane_fixture(&[{
        let mut pane = agent_pane(&env, "claude");
        pane.pane_id = hib_pane;
        pane.session_name = workspace.session_name.clone();
        pane.cwd = Some(wt_hib.display().to_string());
        pane
    }]);
    let mut cmd = traced_rimz(&env, "fill-wake-warn.log");
    cmd.env("PATH", &path_env)
        .env("ZELLIJ_PANE_ID", "99")
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .args([
            "--mux", "zellij", "teams", "forge", "-w", "hib", "--bg", "wake me",
        ]);
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "queued prompt whose wake failed must exit 0 with warning:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("launched 1 of 2 forge seats in worktree #hib"),
        "stdout={stdout}"
    );
    assert!(stdout.contains("queued for @coder#hib"), "stdout={stdout}");
    assert!(
        stderr.contains("warning:") && stderr.contains("wake failed: "),
        "expected wake warning on stderr:\nstderr={stderr}"
    );
    assert!(
        env.store()
            .list_messages()
            .unwrap()
            .iter()
            .any(|msg| msg.agent_id.as_str() == "coder-hib" && msg.text == "wake me"),
        "prompt must remain queued in the store"
    );
    std::fs::remove_dir(&hibernate_lock).unwrap();

    run_success(
        env.rimz().args(["worktree", "new", "nohooks"]),
        "worktree nohooks",
    );
    let wt_fail =
        rimz::worktree::worktree_path(&env.project_root, &Default::default(), "nohooks").unwrap();
    let wt_fail = std::fs::canonicalize(&wt_fail).unwrap_or(wt_fail);
    crate::common::trust_claude_project(&env, &wt_fail);
    crate::common::trust_codex_project(&env, &wt_fail);
    let fail_lane = rimz::worktree::own_lane(&env.project_root, &wt_fail);
    let fail_pane = PaneId::from_parts(MuxName::Zellij, "terminal_2");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "coder-nohooks",
        LifecycleSignal::Registered,
        |obs| {
            obs.agent_name = Some("fox".into());
            obs.launch.team = Some("forge".into());
            obs.launch.role = Some("coder".into());
            obs.launch.profile = Some("worker".into());
            obs.launch.lane = Some(fail_lane.clone());
            obs.launch.launch_ordinal = Some(0);
            obs.worktree_path = Some(wt_fail.display().to_string());
            obs.pane_id = Some(fail_pane.clone());
            obs.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "coder-nohooks",
                env.agent_owner_pid(),
                None,
            ));
        },
    );
    append_lifecycle(
        &env,
        "claude",
        "UserPromptSubmit",
        "coder-nohooks",
        LifecycleSignal::TurnStarted { turn_id: None },
        |_| {},
    );
    let _ = std::fs::remove_file(env.home_root.join(".claude/settings.json"));

    let fail_panes = env.write_pane_fixture(&[{
        let mut pane = agent_pane(&env, "claude");
        pane.pane_id = fail_pane;
        pane.session_name = workspace.session_name.clone();
        pane.cwd = Some(wt_fail.display().to_string());
        pane
    }]);
    let mut fail_cmd = traced_rimz(&env, "fill-unqueued-fail.log");
    fail_cmd
        .env("PATH", &path_env)
        .env("ZELLIJ_PANE_ID", "99")
        .env("RIMZ_TEST_PANE_LIST", &fail_panes)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .args([
            "--mux",
            "zellij",
            "teams",
            "forge",
            "-w",
            "nohooks",
            "--bg",
            "cant park",
        ]);
    let fail_out = fail_cmd.output().unwrap();
    let fail_stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert_eq!(fail_out.status.code(), Some(1), "stderr={fail_stderr}");
    assert!(
        fail_stderr.contains("started reviewer, but the prompt did not reach @coder:")
            && fail_stderr.contains("; run the same launch again to send it"),
        "expected F10 unqueued dispatch failure message, got:\n{fail_stderr}"
    );
    assert!(
        !env.store()
            .list_messages()
            .unwrap()
            .iter()
            .any(|msg| msg.agent_id.as_str() == "coder-nohooks"),
        "unqueued failure must leave no message queued for coder-nohooks"
    );
}

/// The resume's prompt records its caller as sender: `Human` from a terminal, the calling agent
/// from an agent pane.
#[test]
fn resume_prompt_wakes_and_sends_after_registration_without_a_stop() {
    let senders = [false, true].map(resume_prompt_sender);
    let caller = MessageSender::Agent {
        agent_id: Some(AgentSessionId::from("launch-session")),
        kind: AgentKind::new_unchecked("claude"),
        name: Some("planner".into()),
        profile: None,
        role: None,
        channel: Some(rimz::ids::LaneName::trunk()),
    };
    assert_eq!(senders, [MessageSender::Human, caller]);
}

/// Resumes a cohort with a prompt, from the calling agent when `agent_caller`, and returns the
/// sender of the prompt it delivered.
fn resume_prompt_sender(agent_caller: bool) -> MessageSender {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::wait::register_calling_agent(&env);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for signal in [LifecycleSignal::Registered, LifecycleSignal::Ended] {
        append_lifecycle(
            &env,
            "claude",
            "test",
            "resume-session",
            signal,
            |observation| {
                observation.agent_name = Some("resume-leader".into());
            },
        );
    }
    crate::common::write_claude_conversation(&env, &env.project_root, "resume-session");
    let workspace = env.resolve_workspace(&env.project_root);
    let shim = crate::common::write_env_dump_shim(&env, "claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let mut resume = traced_rimz(&env, "resume-launch.log");
    if agent_caller {
        resume
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "launch-session")
            .env("RIMZ_AGENT_NAME", "planner");
    }
    run_success(
        resume
            .current_dir(&env.project_root)
            .env("PATH", crate::common::path_with_front(&shim))
            .env("ZELLIJ_PANE_ID", "1")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .args([
                "--mux",
                "zellij",
                "agents",
                "claude",
                "--continue",
                "--new-tab",
                "say hi",
            ]),
        "resume with prompt",
    );
    let wake: Option<jiff::Timestamp> = serde_json::from_slice(
        &std::fs::read(wake_stamp_path(&env)).expect("resume must arm the message sweep"),
    )
    .unwrap();
    assert!(wake.is_some_and(|time| time <= jiff::Timestamp::now()));
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("resume-send.log");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep before registration",
    );
    assert!(
        trace_lines(&trace).is_empty(),
        "must not send before registration"
    );
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "resume-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "resume-session",
                std::process::id(),
                None,
            ));
        },
    );
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep after registration, without Stop",
    );
    let delivered = if agent_caller {
        "Type: AGENT_MESSAGE\nFrom: @planner#root (claude)\nContent:\nsay hi".to_owned()
    } else {
        user_message("say hi")
    };
    assert_text_then_enter(&trace, &delivered);
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].status, MessageStatus::Sent);
    messages[0].sender.clone()
}

#[test]
fn host_sweep_delivers_from_the_room_store_without_the_pane_env() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-host-sweep", "feature-host-sweep", pane_env);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-host-sweep",
            "worktree_branch": "feature-host-sweep",
        }),
        pane_env,
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-host-sweep")
        .expect("agent");
    let due_at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
    let due = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "host sweep delivery".to_owned(),
        DeliveryGate::Done,
    )
    .with_not_before(Some(due_at));
    store
        .queue_message(&due, "rimz-test")
        .expect("queue due message");
    rimz::disk::atomic::write_temp_then_rename_cache(&wake_stamp_path(&env), &Some(due_at))
        .expect("write wake stamp");
    let shared_root = env.runtime_paths().shared_root;
    std::fs::create_dir_all(&shared_root).expect("mkdir shared runtime root");
    let trace_log = env.project_root.join("host-sweep-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .current_dir(&shared_root)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args([
                "--mux",
                "zellij",
                "message",
                "sweep",
                "--workspace-id",
                env.workspace_id.as_str(),
            ]),
        "host message sweep",
    );
    assert_text_then_enter(&trace_log, &user_message("host sweep delivery"));
    let messages = store.list_messages().expect("messages");
    let sent = messages
        .iter()
        .find(|message| message.message_id == due.message_id)
        .expect("swept message");
    assert_eq!(sent.status, MessageStatus::Sent);
    let wait: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).expect("wake stamp"))
            .expect("wake stamp json");
    assert_eq!(wait, sent.sent_reconcile_deadline());
    let workspaces: Vec<_> = std::fs::read_dir(env.rimz_home().join("ws"))
        .expect("workspace directories")
        .map(|entry| entry.expect("workspace entry").path())
        .collect();
    assert_eq!(workspaces, vec![store.paths().root.clone()]);
}

#[test]
fn sweep_without_a_room_refuses_and_creates_nothing() {
    let env = Env::new();
    let shared_root = env.runtime_paths().shared_root;
    std::fs::create_dir_all(&shared_root).expect("mkdir shared runtime root");
    let output = env
        .rimz()
        .current_dir(&shared_root)
        .args(["message", "sweep"])
        .output()
        .expect("message sweep");
    assert!(!output.status.success(), "a sweep must not create a room");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no room at"), "{stderr}");
    assert!(stderr.contains("nothing to sweep"), "{stderr}");
    let workspaces = env.rimz_home().join("ws");
    assert!(
        !workspaces.exists()
            || std::fs::read_dir(&workspaces)
                .expect("workspace entries")
                .next()
                .is_none(),
        "a sweep must not create workspace state"
    );
}

#[test]
fn scheduled_message_parks_and_sweep_delivers_due_work() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-scheduled", "feature-scheduled", pane_env);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let before = jiff::Timestamp::now();
    let scheduled = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args([
            "message",
            "--schedule",
            "60m",
            "@claude",
            "later",
        ]),
        "scheduled message",
    );
    let scheduled_id = queued_id_from_stdout(&env, &scheduled.stdout);
    let receipt = String::from_utf8_lossy(&scheduled.stdout);
    assert!(receipt.starts_with(&format!(
        "queued for {} ({}) — opens in ",
        named(&env, "sess-scheduled", "@claude#feature-scheduled"),
        short_id(&scheduled_id)
    )));

    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].pane_id, None, "delivery re-resolves the pane");
    let future_id = pending[0].message_id.clone();
    assert_eq!(future_id.as_str(), scheduled_id);
    let not_before = pending[0].not_before.expect("scheduled timestamp");
    assert!(receipt.contains(&not_before.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()));
    assert!(not_before > before);
    assert!(not_before <= before + jiff::SignedDuration::from_secs(61 * 60));

    let listed = run_success(
        env.rimz().args(["message", "list", "--all", "--json"]),
        "message list",
    );
    let parsed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("json");
    assert!(parsed[0]["not_before"].is_string());

    let wait: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).expect("wake stamp"))
            .expect("wake stamp json");
    assert_eq!(wait, Some(not_before));

    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-scheduled",
            "worktree_branch": "feature-scheduled",
        }),
        pane_env,
    );
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-scheduled")
        .expect("agent");
    let due_at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
    let due = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "due now".to_owned(),
        DeliveryGate::Done,
    )
    .with_not_before(Some(due_at));
    let due_id = due.message_id.clone();
    env.store()
        .queue_message(&due, "rimz-test")
        .expect("queue due message");
    rimz::disk::atomic::write_temp_then_rename_cache(&wake_stamp_path(&env), &Some(due_at))
        .expect("write wake stamp");

    let trace_log = env.project_root.join("zellij-sweep-trace.log");
    run_success(
        traced_rimz(&env, "zellij-sweep-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "message sweep",
    );
    assert_text_then_enter(&trace_log, &user_message("due now"));
    let messages = env.store().list_messages().expect("messages");
    let future = messages
        .iter()
        .find(|message| message.message_id == future_id)
        .expect("future message");
    assert_eq!(future.status, MessageStatus::Queued);
    assert_eq!(future.pane_id, None);
    let sent = messages
        .iter()
        .find(|message| message.message_id == due_id)
        .expect("swept message");
    assert_eq!(sent.status, MessageStatus::Sent);
    let wait: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).expect("wake stamp"))
            .expect("wake stamp json");
    assert_eq!(wait, sent.sent_reconcile_deadline());
}

#[test]
fn a_bare_sweep_from_shared_root_uses_the_host_pin_without_a_phantom_workspace() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-host-pin", "feature-host-pin", pane_env);
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-host-pin", "worktree_branch": "feature-host-pin"}),
        pane_env,
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-host-pin")
        .unwrap();
    let due = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "due from host".to_owned(),
        DeliveryGate::Done,
    )
    .with_not_before(Some(
        jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1),
    ));
    store.queue_message(&due, "rimz-test").unwrap();
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().unwrap();
    let trace = env.project_root.join("host-pin-sweep.log");
    let mut command = traced_rimz(&env, &trace);
    command
        .current_dir(&runtime.shared_root)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .args(["message", "sweep"]);
    run_success(&mut command, "bare host sweep");
    let roots: Vec<_> = std::fs::read_dir(env.rimz_home().join("ws"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(
        roots,
        vec![store.paths().root.clone()],
        "the helper must not create a phantom workspace from shared_root"
    );
    assert_eq!(
        message_by_id(&env, &due.message_id).status,
        MessageStatus::Sent
    );
    assert_text_then_enter(&trace, &user_message("due from host"));
}

#[test]
fn message_after_rejects_cycles_then_delivers_cross_agent_relay() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(
        &env,
        "claude",
        "sess-coder",
        "coder",
        false,
        Some(TRACE_PANE),
    );
    register_role_agent(&env, "claude", "sess-planner", "planner", true, None);

    let self_reference = env
        .rimz()
        .args(["message", "@coder", "--after", "@coder", "x"])
        .output()
        .expect("self reference");
    assert!(!self_reference.status.success());
    assert!(String::from_utf8_lossy(&self_reference.stderr).contains("use --on"));

    let fanout = env
        .rimz()
        .args(["message", "@coder", "--after", "@all", "x"])
        .output()
        .expect("after fanout");
    assert!(!fanout.status.success());
    assert!(String::from_utf8_lossy(&fanout.stderr).contains("broadcasts are not supported"));

    let add = run_success(
        env.rimz()
            .args(["message", "@coder", "--after", "@planner", "read plan.md"]),
        "queue relay",
    );
    let message_id = queued_id_from_stdout(&env, &add.stdout);
    let pending = env.store().list_pending_messages().expect("pending relay");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].after.len(), 1);
    assert!(pending[0].after[0].address.starts_with("@planner"));
    assert_eq!(pending[0].after[0].met_at, None);

    append_lifecycle(
        &env,
        "claude",
        "Stop",
        "sess-planner",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        |_| {},
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-after-sweep-trace.log");
    run_success(
        traced_rimz(&env, "zellij-after-sweep-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep relay",
    );

    assert_text_then_enter(&trace_log, &user_message("read plan.md"));
    let sent = env
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| message.message_id.as_str() == message_id)
        .expect("sent relay");
    assert_eq!(sent.status, MessageStatus::Sent);
    assert!(sent.after[0].met_at.is_some());
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.after_met")
    );
}

#[test]
fn resume_gate_waits_for_recovery_then_delivers() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-resume-ready", "feature-resume", pane_env);
    seed_turn_error(
        &env,
        "sess-resume-ready",
        TurnErrorClass::PausedRateLimit,
        false,
    );
    seed_rate_limit_budget(&env, 100);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-resume-ready")
        .expect("agent");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "continue".to_owned(),
        DeliveryGate::Resume,
    )
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    let message_id = message.message_id.clone();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue resume message");

    let trace_log = env.project_root.join("zellij-resume-ready-trace.log");
    run_success(
        traced_rimz(&env, "zellij-resume-ready-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", message_id.as_str()]),
        "deferred resume delivery",
    );
    assert!(trace_lines(&trace_log).is_empty());
    let queued = message_by_id(&env, &message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);

    seed_rate_limit_budget(&env, 20);
    run_success(
        traced_rimz(&env, "zellij-resume-ready-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", message_id.as_str()]),
        "recovered resume delivery",
    );

    assert_text_then_enter(&trace_log, &user_message("continue"));
    assert_eq!(message_by_id(&env, &message_id).status, MessageStatus::Sent);
}

#[test]
fn resume_gate_failed_park_waits_for_recovery_then_delivers() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-failed-resume", "feature-resume", pane_env);
    append_lifecycle(
        &env,
        "claude",
        "Stop",
        "sess-failed-resume",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        |_| {},
    );
    seed_turn_error(
        &env,
        "sess-failed-resume",
        TurnErrorClass::PausedRateLimit,
        false,
    );
    seed_rate_limit_budget(&env, 100);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-failed-resume")
        .expect("agent");
    assert_eq!(agent.status, rimz::agents::AgentStatus::Failed);
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "continue".to_owned(),
        DeliveryGate::Resume,
    )
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    let message_id = message.message_id.clone();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue resume message");

    let trace_log = env.project_root.join("zellij-failed-resume-trace.log");
    run_success(
        traced_rimz(&env, "zellij-failed-resume-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", message_id.as_str()]),
        "deferred failed-park resume delivery",
    );
    assert!(trace_lines(&trace_log).is_empty());
    let queued = message_by_id(&env, &message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);

    seed_rate_limit_budget(&env, 20);
    run_success(
        traced_rimz(&env, "zellij-failed-resume-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", message_id.as_str()]),
        "recovered failed-park resume delivery",
    );

    assert_eq!(message_by_id(&env, &message_id).status, MessageStatus::Sent);
    assert_text_then_enter(&trace_log, &user_message("continue"));
}

/// A lazily registering receiver resolves over the live pane read, so a human send reads its
/// limit pause from the context sidecar as an agent's send does: both gates park, and the
/// receipt names the pause.
#[test]
fn human_send_to_a_limit_paused_lazy_receiver_parks_on_the_pause() {
    for gate in ["done", "any"] {
        let (env, panes) = interrupt_fixture("codex");
        append_lifecycle(
            &env,
            "codex",
            "Stop",
            "sess-interrupt",
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            |_| {},
        );
        seed_turn_error(
            &env,
            "sess-interrupt",
            TurnErrorClass::PausedRateLimit,
            true,
        );
        let trace = env.project_root.join("paused-lazy-trace.log");
        let output = run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .args(["message", "--on", gate, "@codex", "--", "after the refill"]),
            "human send to a paused receiver",
        );
        let receipt = String::from_utf8_lossy(&output.stdout);
        let message_id = queued_id_from_stdout(&env, &output.stdout);
        assert!(
            receipt.contains(&format!(
                "is paused; send now: rimz message steer {}",
                short_id(&message_id)
            )),
            "{gate}: {receipt}"
        );
        assert!(!receipt.contains("is failed"), "{gate}: {receipt}");
        assert_eq!(
            message_by_id(&env, &MessageId::parse(&message_id).expect("message id")).status,
            MessageStatus::Queued,
            "{gate}"
        );
        assert!(
            trace_lines(&trace).is_empty(),
            "{gate}: {:?}",
            trace_lines(&trace)
        );
    }
}

#[test]
fn auto_continue_queues_a_system_resume_then_defers_on_a_closed_gate() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-resume-ready",
        "feature-resume",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_turn_error(
        &env,
        "sess-resume-ready",
        TurnErrorClass::PausedRateLimit,
        false,
    );
    seed_rate_limit_budget(&env, 100);
    let parked_since = jiff::Timestamp::now();
    seed_rate_limit_park(&env, "sess-resume-ready", parked_since);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let request = rimz::harness::AutoContinueRequest {
        workspace_id: env.workspace_id.clone(),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-resume-ready"),
        pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
        message_id: None,
        parked_since,
        text: "continue".to_owned(),
        reason: "overloaded_backoff_retry".to_owned(),
        label: None,
        last_prompt_at: None,
    };
    run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args(
            rimz::child_process::agent_helper_argv("auto-continue", &request),
        ),
        "deferred auto-continue",
    );
    let pending = env.store().list_pending_messages().expect("pending resume");
    assert_eq!(pending.len(), 1);
    let message = &pending[0];
    assert_eq!(message.agent_id, request.agent_id);
    assert_eq!(message.sender, MessageSender::System);
    assert_eq!(message.gate, DeliveryGate::Resume);
    assert_eq!(message.pane_id, None);
    let queued = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "message.queued")
        .map(|event| {
            serde_json::from_str::<rimz::store::event::MessageEventPayload>(event.params.get())
                .expect("queued message payload")
        })
        .find(|event| event.message_id == message.message_id)
        .expect("queued resume event");
    assert_eq!(queued.pane_id, None);
    assert_eq!(message.text, "continue");
    assert_eq!(message.status, MessageStatus::Queued);
    let wake_after_miss = wake_stamp_path(&env).exists();
    assert_eq!(message.last_error.as_deref(), Some("resuming"));
    let trace = env.project_root.join("queued-resume-sweep.log");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep queued resume",
    );
    let after_sweep = message_by_id(&env, &message.message_id);
    assert_eq!(after_sweep.status, MessageStatus::Queued);
    assert_eq!(after_sweep.retry_after, None);
    assert_eq!(
        (wake_after_miss, wake_stamp_path(&env).exists()),
        (false, false),
        "a queued resume cannot arm the elder before or after a sweep",
    );

    let request = rimz::harness::AutoContinueRequest {
        reason: "budget_day_reset".to_owned(),
        text: "day reset".to_owned(),
        ..request
    };
    run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args(
            rimz::child_process::agent_helper_argv("auto-continue", &request),
        ),
        "deferred day-reset auto-continue",
    );
    let pending = env
        .store()
        .list_pending_messages()
        .expect("pending messages");
    assert_eq!(pending.len(), 2);
    let message = pending
        .iter()
        .find(|message| message.text == "day reset")
        .expect("day-reset message");
    assert_eq!(message.gate, DeliveryGate::Done);
    let wake: Option<jiff::Timestamp> = serde_json::from_slice(
        &std::fs::read(wake_stamp_path(&env)).expect("day-reset message wake"),
    )
    .expect("wake stamp json");
    assert!(wake.is_some_and(|wake| wake <= jiff::Timestamp::now()));

    let request = rimz::harness::AutoContinueRequest {
        reason: "budget_month_reset".to_owned(),
        text: "month reset".to_owned(),
        ..request
    };
    run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args(
            rimz::child_process::agent_helper_argv("auto-continue", &request),
        ),
        "deferred month-reset auto-continue",
    );
    let pending = env
        .store()
        .list_pending_messages()
        .expect("pending messages");
    let message = pending
        .iter()
        .find(|message| message.text == "month reset")
        .expect("month-reset message");
    assert_eq!(message.gate, DeliveryGate::Done);
}

#[test]
fn auto_continue_withdraws_when_a_prompt_landed_after_the_producer_decided() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-resume-ready",
        "feature-resume",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_turn_error(
        &env,
        "sess-resume-ready",
        TurnErrorClass::PausedRateLimit,
        false,
    );
    seed_rate_limit_budget(&env, 100);
    let parked_since = jiff::Timestamp::now();
    seed_rate_limit_park(&env, "sess-resume-ready", parked_since);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let prompted = env
        .store()
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-resume-ready")
        .and_then(|agent| agent.last_prompt_at)
        .expect("the registration prompt");
    let decided = prompted - jiff::SignedDuration::from_secs(1);
    let request = rimz::harness::AutoContinueRequest {
        workspace_id: env.workspace_id.clone(),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-resume-ready"),
        pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
        message_id: None,
        parked_since,
        text: "continue".to_owned(),
        reason: "overloaded_backoff_retry".to_owned(),
        label: None,
        last_prompt_at: Some(Some(decided)),
    };
    run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args(
            rimz::child_process::agent_helper_argv("auto-continue", &request),
        ),
        "auto-continue after a later prompt",
    );
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    let history = env.store().list_message_history().unwrap();
    let continued = history
        .iter()
        .find(|message| message.text == "continue")
        .expect("the continue in history");
    assert_eq!(
        (continued.status, continued.withdrawn),
        (MessageStatus::Canceled, true),
        "a prompt after the producer's decision withdraws the continue"
    );
}

#[test]
fn a_booking_from_an_unbound_pane_reads_you_as_at_me_resolves() {
    let env = Env::new();
    env.record(&env.project_root);
    // Two same-kind, same-profile agents, and a caller whose pane binds neither: only the
    // launch id `@me` resolves by tells them apart.
    for (id, pane) in [("provider-session", "1"), ("sibling-session", "2")] {
        let process = dummy_agent_process();
        let owner = agent_owner(id, &process);
        reap_later(process);
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            id,
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some(id.into());
                observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
                observation.runtime_owner = Some(owner);
            },
        );
    }
    let agents = env.store().snapshot_cached().unwrap().agents.clone();
    assert_eq!(agents.len(), 2, "{agents:#?}");
    let output = run_success(
        env.rimz()
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "provider-session")
            .args(["agents", "stop", "@me", "--when-idle"]),
        "agents stop @me --when-idle",
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        receipt.lines().next(),
        Some(
            "stop booked: you close after 3m idle, once nothing holds you. A prompt from the \
             user withdraws it."
        ),
        "{receipt}"
    );
}

#[test]
fn a_started_command_carries_root_when_the_reader_resolves_another_room() {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "provider-session",
        LifecycleSignal::Registered,
        |_| {},
    );
    let store = env.store();
    let agent = store.snapshot_cached().unwrap().agents[0].clone();
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "rebase first".to_owned(),
        DeliveryGate::Done,
    );
    store.queue_message(&message, "started-root-test").unwrap();
    // The reader's room pin names another directory, which the printed command's resolver
    // ranks above the working directory.
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere_root = elsewhere.path().canonicalize().unwrap();
    let elsewhere_id = rimz::ids::WorkspaceId::from_project_root(&elsewhere_root);
    let pinned = || {
        let mut command = env.rimz();
        command
            .env("RIMZ_PROJECT_ROOT", &elsewhere_root)
            .env("RIMZ_WORKSPACE_ID", elsewhere_id.as_str());
        command
    };
    let command_of = |mut command: std::process::Command| {
        let output = run_success(
            command.args(["agents", "show", "@claude", "--json"]),
            "agents show",
        );
        let shown: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        shown["started"]["holding"][0]["command"]
            .as_str()
            .unwrap_or_else(|| panic!("no holding command: {shown}"))
            .to_owned()
    };
    let mut own = env.rimz();
    own.arg("--root").arg(&env.project_root);
    assert_eq!(
        command_of(own),
        format!("rimz message cancel {}", message.message_id),
        "the reader's own room needs no --root; --json keeps the stored id"
    );
    let mut shown = pinned();
    shown.arg("--root").arg(&env.project_root);
    let printed = command_of(shown);
    let home = env
        .rimz()
        .get_envs()
        .find(|(key, _)| *key == "HOME")
        .and_then(|(_, value)| value.map(PathBuf::from))
        .expect("fixture HOME");
    let argv: Vec<String> = printed
        .split_whitespace()
        .skip(1)
        .map(|word| match word.strip_prefix("~/") {
            Some(tail) => home.join(tail).display().to_string(),
            None => word.to_owned(),
        })
        .collect();
    assert_eq!(
        argv.first().map(String::as_str),
        Some("--root"),
        "{printed}"
    );
    run_success(pinned().args(&argv), &printed);
    assert!(
        !store
            .list_messages()
            .unwrap()
            .iter()
            .any(|queued| queued.message_id == message.message_id && queued.status.is_open()),
        "the printed command canceled the message in the shown room: {printed}"
    );
}

#[test]
fn human_prompt_withdraws_idle_stop_but_harness_turn_still_stops() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    use rimz::store::idle_stop::{self, IdleStopRequest};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "provider-session", "source": "startup"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let store = env.store();
    let kind = AgentKind::new_unchecked("claude");
    let arm = || {
        idle_stop::arm(
            store.paths(),
            IdleStopRequest {
                kind: kind.clone(),
                agent_id: "provider-session".into(),
                stop: rimz::agents::state::IdleStop {
                    after_secs: 0,
                    requested_at: jiff::Timestamp::now(),
                    requested_by: Some("@lead".into()),
                },
            },
        )
        .unwrap()
    };
    arm();
    run_hook(
        &env,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session", "prompt": "keep working"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    assert!(
        idle_stop::read(store.paths()).is_empty(),
        "human turn withdraws the booking"
    );
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut pane = agent_pane(&env, "claude");
    pane.session_name = session.clone();
    let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
    let shown = run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(["agents", "show", "@claude", "--json"]),
        "agents show",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert!(shown["agent"]["idle_stop"].is_null(), "{shown}");
    let stats = run_success(
        env.rimz().args(["stats", "--assists", "--all", "--json"]),
        "assist stats",
    );
    let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["rollup"]["idle_stop_withdrawals"], 1);
    assert_eq!(
        stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["assist"] == "idle_stop_withdrawn")
            .count(),
        1
    );
    arm();
    let pending = std::fs::read(&store.paths().idle_stop_requests).unwrap();
    run_hook(
        &env,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session", "prompt": "Type: WAIT\nFrom: @rimz\nContent:\nready"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    assert_eq!(
        std::fs::read(&store.paths().idle_stop_requests).unwrap(),
        pending
    );
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "provider-session"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![pane],
        rimz::utils::time::unix_now_ms(),
        session.clone(),
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().pane_frame_path(),
        &frame,
    )
    .unwrap();
    run_success(
        traced_rimz(&env, "idle-stop-human.log")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(rimz::child_process::agent_helper_argv(
                "idle-stop",
                &IdleStopHelperRequest {
                    workspace_id: env.workspace_id.clone(),
                    kind,
                    agent_id: "provider-session".into(),
                    pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
                    label: "@claude".into(),
                },
            )),
        "idle stop after a harness turn",
    );
    assert!(idle_stop::read(store.paths()).is_empty());
}

/// A rest stay's call books no close before the launch's first turn ends; that turn end books
/// `rimz agents stop --when-idle`'s close of the rest, requested at the turn end. A typed prompt
/// withdraws it for good: a later turn end books nothing. A due rest closes the agent through the
/// idle-stop helper, recorded as an `idle_stop` assist.
#[test]
fn a_rest_stay_books_its_close_at_its_first_turn_end_until_a_typed_prompt_withdraws_it() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    use rimz::store::idle_stop;
    for rest_secs in [600, 0] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let hook = |payload: serde_json::Value| {
            run_hook(&env, payload, &[("ZELLIJ_PANE_ID", "3")]);
        };
        hook(
            json!({"hook_event_name": "SessionStart", "session_id": "provider-session", "source": "startup"}),
        );
        let store = env.store();
        let created_at = jiff::Timestamp::now();
        rimz::store::call::create(
            store.paths(),
            &rimz::store::call::CallRecord {
                launch_id: "provider-session".into(),
                seats: Vec::new(),
                stay: true,
                rest_secs: Some(rest_secs),
                rest_booked_at: None,
                answer_type: None,
                created_at,
                deadline: None,
                answer: None,
                asked: None,
                timed_out_at: None,
            },
        )
        .unwrap();
        hook(
            json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session", "prompt": "the brief"}),
        );
        assert!(
            idle_stop::read(store.paths()).is_empty(),
            "no close before the first turn ends"
        );
        hook(json!({"hook_event_name": "Stop", "session_id": "provider-session"}));
        let booked = idle_stop::read(store.paths());
        let [booking] = booked.as_slice() else {
            panic!("the first turn end books one close: {booked:?}");
        };
        let call = rimz::store::call::load(store.paths(), &"provider-session".into())
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                booking.agent_id.as_str(),
                booking.stop.after_secs,
                Some(booking.stop.requested_at)
            ),
            ("provider-session", rest_secs, call.rest_booked_at),
            "{call:?}"
        );
        assert!(created_at < booking.stop.requested_at, "{booking:?}");
        if rest_secs == 600 {
            hook(
                json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session", "prompt": "keep working"}),
            );
            assert!(
                idle_stop::read(store.paths()).is_empty(),
                "a typed prompt withdraws the close"
            );
            hook(json!({"hook_event_name": "Stop", "session_id": "provider-session"}));
            assert!(
                idle_stop::read(store.paths()).is_empty(),
                "a later turn end books no close again"
            );
            continue;
        }
        let session = env.resolve_workspace(&env.project_root).session_name;
        let mut pane = agent_pane(&env, "claude");
        pane.session_name = session.clone();
        let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            session.clone(),
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &store.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();
        run_success(
            traced_rimz(&env, "rest-stay.log")
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{session} [Created 1s ago]\n"),
                )
                .env("RIMZ_TEST_PANE_LIST", &fixture)
                .args(rimz::child_process::agent_helper_argv(
                    "idle-stop",
                    &IdleStopHelperRequest {
                        workspace_id: env.workspace_id.clone(),
                        kind: AgentKind::new_unchecked("claude"),
                        agent_id: "provider-session".into(),
                        pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
                        label: "@claude".into(),
                    },
                )),
            "idle stop after the rest",
        );
        assert!(idle_stop::read(store.paths()).is_empty());
        let stats = run_success(
            env.rimz().args(["stats", "--assists", "--all", "--json"]),
            "assist stats",
        );
        let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
        let closes: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["assist"] == "idle_stop")
            .collect();
        assert_eq!(closes.len(), 1, "{stats}");
        assert_eq!(closes[0]["stopped"], true, "{stats}");
    }
}

/// An explicit `rimz agents stop --when-idle` made during a rest stay's first turn is the close
/// the user asked for: that turn's end keeps it and books no rest over it.
#[test]
fn an_explicit_idle_stop_made_in_a_rest_stays_first_turn_outlives_that_turn_end() {
    use rimz::store::idle_stop;
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let hook = |payload: serde_json::Value| {
        run_hook(&env, payload, &[("ZELLIJ_PANE_ID", "3")]);
    };
    hook(
        json!({"hook_event_name": "SessionStart", "session_id": "provider-session", "source": "startup"}),
    );
    let store = env.store();
    rimz::store::call::create(
        store.paths(),
        &rimz::store::call::CallRecord {
            launch_id: "provider-session".into(),
            seats: Vec::new(),
            stay: true,
            rest_secs: Some(600),
            rest_booked_at: None,
            answer_type: None,
            created_at: jiff::Timestamp::now(),
            deadline: None,
            answer: None,
            asked: None,
            timed_out_at: None,
        },
    )
    .unwrap();
    hook(
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "provider-session", "prompt": "the brief"}),
    );
    let explicit = rimz::agents::IdleStop {
        after_secs: 60,
        requested_at: jiff::Timestamp::now(),
        requested_by: None,
    };
    idle_stop::arm(
        store.paths(),
        idle_stop::IdleStopRequest {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "provider-session".into(),
            stop: explicit.clone(),
        },
    )
    .unwrap();
    hook(json!({"hook_event_name": "Stop", "session_id": "provider-session"}));
    let booked = idle_stop::read(store.paths());
    let [booking] = booked.as_slice() else {
        panic!("one close: {booked:?}");
    };
    assert_eq!(booking.stop, explicit, "the explicit close stands");
}

#[test]
fn idle_stop_holds_while_a_message_is_owed_then_stops_without_canceling_the_run() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    use rimz::store::run::{RunRecord, RunStatus};
    for owed in [Some("message"), Some("wait"), Some("collision"), None] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let pane_id = PaneId::from_parts(MuxName::Zellij, TRACE_PANE);
        let process = dummy_agent_process();
        let owner = agent_owner("provider-session", &process);
        reap_later(process);
        for (event, signal) in [
            ("SessionStart", LifecycleSignal::Registered),
            (
                "UserPromptSubmit",
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
            (
                "Stop",
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
        ] {
            append_lifecycle(
                &env,
                "claude",
                event,
                "provider-session",
                signal,
                |observation| {
                    observation.pane_id = Some(pane_id.clone());
                    observation.runtime_owner = Some(owner.clone());
                },
            );
        }
        let store = env.store();
        let kind = AgentKind::new_unchecked("claude");
        let mut run = RunRecord::new(
            env.workspace_id.clone(),
            kind.clone(),
            rimz::agents::PermissionMode::Auto,
            "task".to_owned(),
            env.project_root.clone(),
        );
        run.agent_id = Some("provider-session".into());
        run.status = RunStatus::Completed;
        rimz::harness::run::create(store.paths(), &run).expect("create run");
        let session = env.resolve_workspace(&env.project_root).session_name;
        let mut pane = agent_pane(&env, "claude");
        pane.session_name = session.clone();
        let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            session.clone(),
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &store.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();

        let stop = |args: &[&str]| {
            let output = traced_rimz(&env, "idle-stop-trace.log")
                .env("RIMZ_TEST_PANE_LIST", &fixture)
                .args(["agents", "stop"])
                .args(args)
                .output()
                .expect("agents stop --when-idle");
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).into_owned()
                    + &String::from_utf8_lossy(&output.stderr),
            )
        };
        assert_eq!(
            stop(&["@claude", "--when-idle", "off"]),
            (
                true,
                format!(
                    "{} has no pending idle stop\n",
                    named(&env, "provider-session", "@claude#root")
                )
            )
        );
        assert_eq!(
            stop(&["@claude", "--when-idle"]),
            (
                true,
                format!(
                    "stop booked: {} closes after 3m idle, once nothing holds it. A prompt from the user withdraws it.\n",
                    named(&env, "provider-session", "@claude#root")
                )
            )
        );
        let shown = run_success(
            env.rimz()
                .env("RIMZ_TEST_PANE_LIST", &fixture)
                .args(["agents", "show", "@claude", "--json"]),
            "agents show",
        );
        let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        assert_eq!(shown["agent"]["idle_stop"]["after_secs"], 180, "{shown}");
        assert!(
            shown["agent"]["idle_stop"]["due_at"].is_string(),
            "a resting agent's clock runs: {shown}"
        );
        assert_eq!(
            stop(&["@claude", "--when-idle", "0s"]),
            (
                true,
                format!(
                    "stop booked: {} closes after 0s idle (replaces the pending 3m request), once nothing holds it. A prompt from the user withdraws it.\n",
                    named(&env, "provider-session", "@claude#root")
                )
            )
        );
        let (ok, refusal) = stop(&[run.run_id.as_str(), "--when-idle"]);
        assert!(
            !ok && refusal.contains("names a run") && refusal.contains("rimz agents stop"),
            "{refusal}"
        );
        let pending = rimz::store::idle_stop::read(store.paths());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].stop.after_secs, 0);

        let mut collision = None;
        let as_agent = |args: &[&str]| {
            run_success(
                env.rimz()
                    .env("RIMZ_TEST_PANE_LIST", &fixture)
                    .env("RIMZ_AGENT_KIND", "claude")
                    .env("RIMZ_AGENT_ID", "provider-session")
                    .args(args),
                "wait",
            );
        };
        match owed {
            Some("message") => {
                let agent = store.snapshot_cached().unwrap().agents[0].clone();
                let message = MessageRecord::new(
                    env.workspace_id.clone(),
                    &agent,
                    "rebase first".to_owned(),
                    DeliveryGate::Done,
                );
                store.queue_message(&message, "idle-stop-test").unwrap();
            }
            Some("wait") => as_agent(&["watch", "pr=merged"]),
            // Another kind's newer run under this agent's name is the run a
            // stop of this agent would select and cancel.
            Some(_) => {
                let agent = store.snapshot_cached().unwrap().agents[0].clone();
                let mut other = RunRecord::new(
                    env.workspace_id.clone(),
                    AgentKind::new_unchecked("codex"),
                    rimz::agents::PermissionMode::Auto,
                    "task".to_owned(),
                    env.project_root.clone(),
                );
                other.agent_name = agent.name;
                other.started_at = run.started_at + std::time::Duration::from_secs(60);
                other.status = RunStatus::Running;
                rimz::harness::run::create(store.paths(), &other).expect("create run");
                collision = Some(other);
            }
            None => {}
        }
        let helper = || {
            let mut helper = traced_rimz(&env, "idle-stop-trace.log");
            // The stop picks its backend by the room's live session.
            helper
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{session} [Created 1s ago]\n"),
                )
                .env("RIMZ_TEST_PANE_LIST", &fixture)
                .args(rimz::child_process::agent_helper_argv(
                    "idle-stop",
                    &IdleStopHelperRequest {
                        workspace_id: env.workspace_id.clone(),
                        kind: kind.clone(),
                        agent_id: "provider-session".into(),
                        pane_id: pane_id.clone(),
                        label: "@claude".into(),
                    },
                ));
            helper
        };
        let idle_stop_assists = || {
            let output = run_success(
                env.rimz().args(["stats", "--assists", "--all", "--json"]),
                "assist stats",
            );
            let stats: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let assists = stats["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["assist"] == "idle_stop")
                .cloned()
                .collect::<Vec<_>>();
            (stats, assists)
        };
        if owed.is_none() {
            // The pane is still listed and its close fails: nothing stopped,
            // so the request stays armed for the producer's next ask.
            let failed = helper()
                .env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1")
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_PANES",
                    r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh"}]"#,
                )
                .output()
                .expect("idle stop with a failing close");
            assert!(!failed.status.success());
            assert_eq!(rimz::store::idle_stop::read(store.paths()), pending);
            let (_, assists) = idle_stop_assists();
            assert_eq!(assists.len(), 1, "{assists:?}");
            assert_eq!(assists[0]["stopped"], false, "{assists:?}");
            let error = assists[0]["error"].as_str().unwrap();
            assert!(
                error.contains(&format!("a pane still hosts it: zellij:{TRACE_PANE}")),
                "{error}"
            );
        }
        run_success(&mut helper(), "idle stop");
        assert_eq!(
            rimz::harness::run::load(store.paths(), &run.run_id).unwrap(),
            run,
            "a soft stop never rewrites a settled run"
        );
        let (stats, assists) = idle_stop_assists();
        if let Some(owed) = owed {
            assert_eq!(
                rimz::store::idle_stop::read(store.paths()),
                pending,
                "{owed}"
            );
            assert!(
                assists.is_empty(),
                "a declined stop is no assist ({owed}): {assists:?}"
            );
            if owed == "wait" {
                // The forgotten wait and a queued message: the receipt lists both as holding
                // the stop, in the order `show` reads them, and `show` names the first on the
                // idle_stop row.
                let agent = store.snapshot_cached().unwrap().agents[0].clone();
                let message = MessageRecord::new(
                    env.workspace_id.clone(),
                    &agent,
                    "rebase first".to_owned(),
                    DeliveryGate::Done,
                );
                store.queue_message(&message, "idle-stop-test").unwrap();
                let (ok, receipt) = stop(&["@claude", "--when-idle", "0s"]);
                assert!(ok, "{receipt}");
                let mut lines = receipt.lines();
                assert_eq!(
                    lines.next(),
                    Some(
                        format!(
                            "stop booked: {} closes after 0s idle (replaces the pending 0s \
                             request), once nothing holds it. A prompt from the user withdraws it.",
                            named(&env, "provider-session", "@claude#root")
                        )
                        .as_str()
                    ),
                    "{receipt}"
                );
                assert_eq!(lines.next(), Some(""), "{receipt}");
                assert_eq!(lines.next(), Some("holding its stop"), "{receipt}");
                let held: Vec<(String, String)> = lines
                    .map(|row| {
                        let mut cells = row.split_whitespace().map(str::to_owned);
                        (
                            cells.next().unwrap_or_default(),
                            cells.next().unwrap_or_default(),
                        )
                    })
                    .collect();
                let shown = run_success(
                    env.rimz()
                        .env("RIMZ_TEST_PANE_LIST", &fixture)
                        .args(["agents", "show", "@claude", "--json"]),
                    "agents show",
                );
                let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
                let listed: Vec<(String, String)> = shown["started"]["holding"]
                    .as_array()
                    .unwrap_or_else(|| panic!("no holding rows: {shown}"))
                    .iter()
                    .map(|row| {
                        let cell = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
                        (cell("kind"), cell("name"))
                    })
                    .collect();
                // The receipt shows the message's short id, and --json keeps its stored one.
                assert_eq!(
                    held.get(1).map(|(_, name)| name.clone()),
                    Some(message.message_id.shown()),
                    "{receipt}"
                );
                let mut stored = held.clone();
                stored[1].1 = message.message_id.to_string();
                assert_eq!(stored, listed, "{receipt}");
                assert_eq!(
                    held.iter()
                        .map(|(kind, _)| kind.as_str())
                        .collect::<Vec<_>>(),
                    ["wait", "message"],
                    "{receipt}"
                );
                let name = &held[0].1;
                let shown = run_success(
                    env.rimz()
                        .env("RIMZ_TEST_PANE_LIST", &fixture)
                        .args(["agents", "show", "@claude"]),
                    "agents show",
                );
                let shown = String::from_utf8_lossy(&shown.stdout);
                assert!(shown.contains(&format!("held by wait {name}")), "{shown}");
                as_agent(&["watch", "cancel", "--all"]);
            }
            if let Some(other) = &collision {
                assert_eq!(
                    &rimz::harness::run::load(store.paths(), &other.run_id).unwrap(),
                    other,
                    "the conflicting run is not canceled"
                );
            }
            assert_eq!(
                stop(&["@claude", "--when-idle", "off"]),
                (
                    true,
                    format!(
                        "withdrew the pending idle stop for {}\n",
                        named(&env, "provider-session", "@claude#root")
                    )
                )
            );
            assert!(rimz::store::idle_stop::read(store.paths()).is_empty());
            continue;
        }
        assert!(
            rimz::store::idle_stop::read(store.paths()).is_empty(),
            "the stop retires the session's request"
        );
        assert_eq!(assists.len(), 2, "{assists:?}");
        let stopped = assists
            .iter()
            .find(|assist| assist["stopped"] == true)
            .unwrap_or_else(|| panic!("no stopped assist: {assists:?}"));
        assert!(stopped.get("error").is_none(), "{stopped}");
        assert_eq!(stopped["label"], "@claude");
        assert_eq!(stopped["idle_after_secs"], 0);
        assert_eq!(stats["rollup"]["idle_stops"], 1);
        let trace = std::fs::read_to_string(env.project_root.join("idle-stop-trace.log")).unwrap();
        assert_eq!(trace.matches("close-pane").count(), 2, "{trace}");
    }
}

#[test]
fn stop_when_idle_reference_reparse_and_usage_errors() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("receipt-pet".to_owned());
            observation.launch.role = Some("receipt-pet".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        },
    );
    for args in [
        vec!["--when-idle", "@receipt-pet"],
        vec!["--when-idle=@receipt-pet"],
    ] {
        let output = traced_rimz(&env, "reparse.log")
            .args(["agents", "stop"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("closes after 3m idle"),
            "{output:?}"
        );
    }
    for (args, usage) in [
        (vec![], "rimz agents stop <ref>"),
        (vec!["--all"], "rimz agents stop <ref>"),
        (
            vec!["--when-idle"],
            "rimz agents stop <ref> --when-idle <duration>",
        ),
        (
            vec!["@receipt-pet", "--when-idle", "@second"],
            "rimz agents stop <ref> --when-idle <duration>",
        ),
    ] {
        let output = env
            .rimz()
            .args(["agents", "stop"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(usage), "{output:?}");
        if usage == "rimz agents stop <ref>" {
            assert!(!stderr.contains("--when-idle"), "{output:?}");
        }
    }
}

/// Lists these Zellij terminal ids for the traced shim; its `close-pane` removes the closed
/// one, as the multiplexer drops a closed pane.
fn list_stop_panes(env: &Env, ids: &[u64]) -> PathBuf {
    let path = env.project_root.join("stop-panes.json");
    let rows = ids
        .iter()
        .map(|id| json!({"id": id, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "claude"}))
        .collect::<Vec<_>>();
    std::fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
    path
}

/// A traced `rimz --mux zellij` whose pane listing is `panes`, waiting `bound_ms` for the
/// processes of the agents it stops.
fn stop_command(env: &Env, panes: &Path, bound_ms: u64) -> std::process::Command {
    let mut command = traced_rimz(env, "stop-trace.log");
    command
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", panes)
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", bound_ms.to_string())
        .args(["--mux", "zellij"]);
    command
}

/// The Zellij pane ids the traced stops closed, in order.
fn closed_stop_panes(env: &Env) -> Vec<String> {
    std::fs::read_to_string(env.project_root.join("stop-trace.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\tclose-pane\t"))
        .filter_map(|line| {
            line.split('\t')
                .skip_while(|arg| *arg != "--pane-id")
                .nth(1)
        })
        .map(str::to_owned)
        .collect()
}

fn wait_for_stop_close(env: &Env) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while closed_stop_panes(env).is_empty() {
        assert!(
            Instant::now() < deadline,
            "the stop never tried to close a pane"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn agent_owner(id: &str, process: &std::process::Child) -> rimz::pane::RuntimeOwner {
    rimz::store::runtime::process_owner(rimz::pane::RuntimeOwnerKind::Agent, id, process.id())
}

/// An agent process that ignores SIGTERM (an ignored signal stays ignored across `exec`).
fn term_ignoring_process(env: &Env) -> std::process::Child {
    let ready = env.project_root.join("term-ignoring.ready");
    let mut cmd = std::process::Command::new("sh");
    scrub_launch_identity(&mut cmd);
    let child = cmd
        .args(["-c", r#"trap "" TERM; : > "$0"; exec sleep 347"#])
        .arg(&ready)
        .spawn()
        .expect("spawn a SIGTERM-ignoring process");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the process never got ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

/// An agent process that exits a second after its SIGTERM, as a loaded host can delay one.
fn slow_term_process(env: &Env) -> std::process::Child {
    let ready = env.project_root.join("slow-term.ready");
    let mut cmd = std::process::Command::new("sh");
    scrub_launch_identity(&mut cmd);
    let child = cmd
        .args([
            "-c",
            r#"trap 'sleep 1; kill "$!"; exit 0' TERM; sleep 347 & : > "$0"; wait"#,
        ])
        .arg(&ready)
        .spawn()
        .expect("spawn a slow-to-exit process");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the process never got ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

fn register_stop_agent(env: &Env, id: &str, pane: &str, owner: Option<rimz::pane::RuntimeOwner>) {
    append_lifecycle(
        env,
        "claude",
        "SessionStart",
        id,
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some(id.to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
            observation.runtime_owner = owner;
        },
    );
}

/// The reported incident: the agent's newest supervised run is over and records a pane that
/// is gone, while the agent is alive in its own listed pane. The stop closes the pane the
/// multiplexer says hosts the agent, and succeeds once its process is gone.
#[test]
fn stop_closes_the_agents_listed_pane_when_its_ended_run_names_a_gone_one() {
    use rimz::store::run::{RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut process = dummy_agent_process();
    register_stop_agent(
        &env,
        "repro",
        TRACE_PANE,
        Some(agent_owner("repro", &process)),
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let mut run = RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("repro".into());
    run.agent_name = Some("repro".to_owned());
    run.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    run.status = RunStatus::Completed;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let panes = list_stop_panes(&env, &[3]);

    let stop = stop_command(&env, &panes, 2000)
        .args(["agents", "stop", "@repro"])
        .output()
        .unwrap();
    assert_eq!(closed_stop_panes(&env), [TRACE_PANE], "{stop:?}");
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout).trim(),
        "stopped @claude (@repro) (claude); resume: rimz agents resume @repro"
    );
    assert!(process.try_wait().unwrap().is_some(), "its process is gone");
}

/// With no program in the pane to go on, the owner's process chain decides the lookup: a
/// pane whose root is on the chain (the test process, the owner's parent) takes the message
/// and the stop, and a pane whose root is another live process takes neither. A proven pane
/// whose foreground names another provider's program takes neither too. The raw Zellij
/// listing carries no pid, so the root comes from the cached topology.
#[test]
fn the_owners_process_chain_and_the_panes_foreground_decide_whether_a_pane_hosts_it() {
    for (on_chain, command) in [(true, "zsh"), (false, "zsh"), (true, "codex")] {
        let proven = on_chain && command == "zsh";
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let mut process = dummy_agent_process();
        let mut other = dummy_agent_process();
        register_stop_agent(
            &env,
            "chain",
            TRACE_PANE,
            Some(agent_owner("chain", &process)),
        );
        let root = if on_chain {
            std::process::id()
        } else {
            other.id()
        };
        let workspace = env.resolve_workspace(&env.project_root);
        crate::common::room::seed_live_zellij_room(
            &env.runtime_paths(),
            &workspace.session_name,
            vec![
                serde_json::from_value(json!({
                    "id": 3, "tab_id": 1, "pane_command": command, "pane_pid": root,
                }))
                .unwrap(),
            ],
        );
        let panes = env.project_root.join("stop-panes.json");
        std::fs::write(
            &panes,
            json!([{
                "id": 3, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": command,
            }])
            .to_string(),
        )
        .unwrap();

        let sent = stop_command(&env, &panes, 2000)
            .args(["message", "@chain", "--", "are you there"])
            .output()
            .unwrap();
        assert!(sent.status.success(), "{sent:?}");
        let message = &env.store().list_messages().unwrap()[0];
        let expected = if proven {
            MessageStatus::Sent
        } else {
            MessageStatus::Queued
        };
        assert_eq!(
            message.status, expected,
            "on_chain={on_chain} {command} {message:?}"
        );

        let stop = stop_command(&env, &panes, 2000)
            .args(["agents", "stop", "@chain"])
            .output()
            .unwrap();
        if proven {
            assert!(stop.status.success(), "{stop:?}");
            assert_eq!(closed_stop_panes(&env), [TRACE_PANE], "{stop:?}");
            assert!(process.try_wait().unwrap().is_some(), "its process is gone");
        } else {
            assert!(!stop.status.success(), "{stop:?}");
            assert!(
                String::from_utf8_lossy(&stop.stderr).contains(&format!(
                    "RimZ found no pane for it in this room and did not signal its process {}",
                    process.id()
                )),
                "{stop:?}"
            );
            assert!(closed_stop_panes(&env).is_empty(), "{stop:?}");
            assert!(process.try_wait().unwrap().is_none(), "its process runs on");
        }
        for child in [&mut process, &mut other] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A `kind` row of launch `launch`, bound to `pane` when given, under `owner`.
fn launch_stop_agent(
    env: &Env,
    kind: &str,
    id: &str,
    launch: &str,
    pane: Option<&str>,
    owner: Option<rimz::pane::RuntimeOwner>,
    state: AgentLaunchState,
) {
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            workspace.session_name,
            &AgentKind::new_unchecked(kind),
            AgentLaunchPayload {
                agent_id: id.into(),
                launch_id: Some(launch.into()),
                system_prompt_digest: None,
                agent_name: "repro".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state,
                run_id: None,
                pane_id: pane.map(|pane| PaneId::from_parts(MuxName::Zellij, pane)),
                runtime_owner: owner,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
}

/// A running claude run of `launch` (stamped, when given) for session `agent_id`, whose saved
/// pane is one no listing has.
fn stop_run_record(
    env: &Env,
    launch: Option<&str>,
    agent_id: Option<&str>,
) -> rimz::store::run::RunRecord {
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.launch_id = launch.map(Into::into);
    run.agent_id = agent_id.map(Into::into);
    run.agent_name = Some("repro".to_owned());
    run.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    run
}

fn run_status(env: &Env, run: &rimz::store::run::RunRecord) -> rimz::store::run::RunStatus {
    rimz::harness::run::load(env.store().paths(), &run.run_id)
        .unwrap()
        .status
}

/// The handoff's reproduction, through each entry that stops a run: the run's saved pane is
/// gone while its agent is alive in another listed pane. The stop closes that pane and ends
/// the agent's process, never succeeding with the agent still running.
#[test]
fn a_run_stop_ends_its_agent_in_whatever_pane_hosts_it() {
    for path in ["run id", "stdin line", "timeout helper"] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let mut process = dummy_agent_process();
        launch_stop_agent(
            &env,
            "claude",
            "repro-session",
            "launch_repro",
            Some(TRACE_PANE),
            Some(agent_owner("repro-session", &process)),
            AgentLaunchState::Bound,
        );
        let mut run = stop_run_record(&env, Some("launch_repro"), Some("repro-session"));
        let panes = list_stop_panes(&env, &[3]);
        let mut command = stop_command(&env, &panes, 2000);
        let stop = match path {
            "run id" => command
                .args(["agents", "stop", run.run_id.as_str()])
                .output()
                .unwrap(),
            "stdin line" => {
                let mut child = command
                    .args(["agents", "stop", "-"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                writeln!(child.stdin.take().unwrap(), "{}", run.run_id).unwrap();
                child.wait_with_output().unwrap()
            }
            _ => {
                run.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(1));
                rimz::harness::run::create(env.store().paths(), &run).unwrap();
                let request = rimz::harness::run_timeout::RunTimeoutRequest {
                    workspace_id: env.workspace_id.clone(),
                    run_id: run.run_id.clone(),
                    interrupted_at: None,
                    turn_started_at: None,
                };
                command
                    .current_dir(&env.project_root)
                    .args(rimz::child_process::agent_helper_argv(
                        "run-timeout",
                        &request,
                    ))
                    .output()
                    .unwrap()
            }
        };
        assert_eq!(closed_stop_panes(&env), [TRACE_PANE], "{path}: {stop:?}");
        assert!(stop.status.success(), "{path}: {stop:?}");
        let receipt = match path {
            "run id" => "stopped repro (run)".to_owned(),
            "stdin line" => format!("stopped {} (run)", run.run_id),
            _ => String::new(),
        };
        assert_eq!(
            String::from_utf8_lossy(&stop.stdout).trim(),
            receipt,
            "{path}"
        );
        assert!(
            process.try_wait().unwrap().is_some(),
            "{path}: its process is gone"
        );
        assert!(run_status(&env, &run).is_terminal(), "{path}");
    }
}

/// A stamped run's agent restarted into a new session, or molted to another kind: the stop
/// reaches the launch's holder, and the run it settles is the one it was given.
#[test]
fn a_run_stop_reaches_its_launchs_holder_after_a_restart_or_a_molt() {
    for run_kind in ["claude", "codex"] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        launch_stop_agent(
            &env,
            run_kind,
            "first-session",
            "launch_repro",
            None,
            None,
            AgentLaunchState::Bound,
        );
        append_lifecycle(
            &env,
            run_kind,
            "SessionEnd",
            "first-session",
            LifecycleSignal::Ended,
            |_| {},
        );
        let mut process = dummy_agent_process();
        launch_stop_agent(
            &env,
            "claude",
            "second-session",
            "launch_repro",
            Some(TRACE_PANE),
            Some(agent_owner("second-session", &process)),
            AgentLaunchState::Bound,
        );
        let mut run = stop_run_record(&env, Some("launch_repro"), Some("first-session"));
        run.kind = AgentKind::new_unchecked(run_kind);
        rimz::harness::run::create(env.store().paths(), &run).unwrap();
        // A newer run of the same launch, which a stop that picked by row would settle instead.
        let other = stop_run_record(&env, Some("launch_repro"), Some("second-session"));
        let panes = list_stop_panes(&env, &[3]);
        let stop = stop_command(&env, &panes, 2000)
            .args(["agents", "stop", run.run_id.as_str()])
            .output()
            .unwrap();
        assert_eq!(
            closed_stop_panes(&env),
            [TRACE_PANE],
            "{run_kind}: {stop:?}"
        );
        assert!(stop.status.success(), "{run_kind}: {stop:?}");
        assert!(
            process.try_wait().unwrap().is_some(),
            "{run_kind}: the holder's process is gone"
        );
        assert_eq!(
            run_status(&env, &run),
            rimz::store::run::RunStatus::Canceled,
            "{run_kind}"
        );
        assert_eq!(
            run_status(&env, &other),
            rimz::store::run::RunStatus::Running,
            "{run_kind}: the other run is not the one given"
        );
    }
}

/// What a run stop leaves alone: a namesake of another launch, a pane its record saved that
/// another agent now holds, and nothing at all when the run names no row. A stamped launch
/// that never bound has its reservation cancelled.
#[test]
fn a_run_stop_touches_only_its_own_launch() {
    for case in ["never bound", "namesake", "saved pane reused"] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let mut other = dummy_agent_process();
        launch_stop_agent(
            &env,
            "claude",
            "other-session",
            "launch_other",
            Some(TRACE_PANE),
            Some(agent_owner("other-session", &other)),
            AgentLaunchState::Bound,
        );
        let mut run = match case {
            "namesake" => stop_run_record(&env, Some("launch_repro"), None),
            "saved pane reused" => stop_run_record(&env, None, Some("gone-session")),
            _ => {
                use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};
                let batch = env
                    .store()
                    .begin_agent_launch_batch(
                        &[AgentLaunchRequest {
                            kind: AgentKind::new_unchecked("claude"),
                            login: rimz::store::writer::LaunchLogin::RoomDefault,
                            agent_id: "launch_pending".into(),
                            name: AgentLaunchName::Explicit("pending".into()),
                            launch: Default::default(),
                            run_id: None,
                            prompt: None,
                        }],
                        AgentLaunchScope {
                            session_name: env.resolve_workspace(&env.project_root).session_name,
                            cwd: env.project_root.clone(),
                            branch: None,
                            description: None,
                        },
                    )
                    .unwrap();
                let launch = batch.identities()[0].launch_id().to_string();
                stop_run_record(&env, Some(&launch), None)
            }
        };
        if case == "saved pane reused" {
            run.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            rimz::harness::run::create(env.store().paths(), &run).unwrap();
        }
        let panes = list_stop_panes(&env, &[3]);
        let stop = stop_command(&env, &panes, 2000)
            .args(["agents", "stop", run.run_id.as_str()])
            .output()
            .unwrap();
        assert!(stop.status.success(), "{case}: {stop:?}");
        assert!(closed_stop_panes(&env).is_empty(), "{case}: {stop:?}");
        assert!(
            other.try_wait().unwrap().is_none(),
            "{case}: the other agent runs on"
        );
        assert_eq!(
            run_status(&env, &run),
            rimz::store::run::RunStatus::Canceled,
            "{case}"
        );
        if case == "never bound" {
            let snapshot = env.store().snapshot().unwrap();
            let pending = snapshot
                .agents
                .iter()
                .find(|row| row.agent_id == "launch_pending");
            assert!(
                pending.is_some_and(|row| row.status == rimz::agents::AgentStatus::Failed),
                "the reservation is cancelled: {:?}",
                snapshot.agents
            );
        }
        reap_later(other);
    }
}

/// A session a second launch resumed: the row holds the second launch now, with the first in
/// its prior launches. Stopping the first launch's run is the cancel alone; the second
/// launch's pane, process and run are left alone.
#[test]
fn a_run_stop_leaves_a_launch_that_resumed_its_session_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut second = absorb_into_second_launch(&env);
    let first_run = stop_run_record(&env, Some("launch_first"), Some("shared-session"));
    let second_run = stop_run_record(&env, Some("launch_second"), Some("shared-session"));
    let panes = list_stop_panes(&env, &[3]);
    let stop = stop_command(&env, &panes, 2000)
        .args(["agents", "stop", first_run.run_id.as_str()])
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert!(closed_stop_panes(&env).is_empty(), "{stop:?}");
    assert!(
        second.try_wait().unwrap().is_none(),
        "the second launch runs on"
    );
    assert_eq!(
        run_status(&env, &first_run),
        rimz::store::run::RunStatus::Canceled
    );
    assert_eq!(
        run_status(&env, &second_run),
        rimz::store::run::RunStatus::Running
    );
    reap_later(second);
}

/// A fresh launch resumes the run's session while the stop holds its target: the stop counts
/// the run's agent as hosted nowhere and closes or signals nothing of the new launch.
#[cfg(unix)]
#[test]
fn a_run_stop_leaves_a_launch_that_resumes_its_session_mid_stop_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let first = dummy_agent_process();
    launch_stop_agent(
        &env,
        "claude",
        "shared-session",
        "launch_first",
        Some(TRACE_PANE),
        Some(agent_owner("shared-session", &first)),
        AgentLaunchState::Bound,
    );
    let run = stop_run_record(&env, Some("launch_first"), Some("shared-session"));
    let target = DeliveryRendezvous::new(&env, "stop-target");
    let panes = list_stop_panes(&env, &[3, 5]);
    let stop = stop_command(&env, &panes, 1000)
        .env("RIMZ_TEST_STOP_AFTER_TARGET", &target.path)
        .args(["agents", "stop", run.run_id.as_str()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut held = target.arrive();
    let mut second = resume_in_second_launch(&env, "terminal_5");
    held.write_all(&[0]).unwrap();
    let stop = stop.wait_with_output().unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert!(closed_stop_panes(&env).is_empty(), "{stop:?}");
    assert!(
        second.try_wait().unwrap().is_none(),
        "the second launch runs on"
    );
    assert_eq!(
        run_status(&env, &run),
        rimz::store::run::RunStatus::Canceled
    );
    reap_later(first);
    reap_later(second);
}

/// Stage session `shared-session`, first launched as `launch_first` and ended, then resumed
/// by a fresh launch `launch_second` in the trace pane, and return that launch's process.
fn absorb_into_second_launch(env: &Env) -> std::process::Child {
    launch_stop_agent(
        env,
        "claude",
        "shared-session",
        "launch_first",
        None,
        None,
        AgentLaunchState::Bound,
    );
    append_lifecycle(
        env,
        "claude",
        "SessionEnd",
        "shared-session",
        LifecycleSignal::Ended,
        |_| {},
    );
    resume_in_second_launch(env, TRACE_PANE)
}

/// A fresh launch `launch_second` resumes `shared-session` in `pane`; returns its process.
fn resume_in_second_launch(env: &Env, pane: &str) -> std::process::Child {
    let pane_id = PaneId::from_parts(MuxName::Zellij, pane);
    let process = dummy_agent_process();
    launch_stop_agent(
        env,
        "claude",
        "launch_second",
        "launch_second",
        Some(pane),
        Some(agent_owner("launch_second", &process)),
        AgentLaunchState::Starting,
    );
    // The resume wrapper's attach at the reservation's epoch gives the session row its launch.
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_attached(
            workspace.workspace_id,
            workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentAttachPayload {
                record: None,
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                agent_id: "shared-session".into(),
                isolation: None,
                effective_isolation: None,
                launch_id: Some("launch_second".into()),
                epoch: Some(0),
                login: None,
                pane_id: pane_id.clone(),
                pane_pid: None,
                runtime_owner: agent_owner("shared-session", &process),
            },
        ))
        .unwrap();
    append_lifecycle(
        env,
        "claude",
        "SessionStart",
        "shared-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(pane_id);
            observation.runtime_owner = Some(agent_owner("shared-session", &process));
        },
    );
    let rows = env.store().audit_rows().unwrap();
    let row = rows
        .iter()
        .find(|row| row.agent_id == "shared-session")
        .unwrap();
    assert_eq!(
        (row.launch_id.as_deref(), row.prior_launch_ids.as_slice()),
        (Some("launch_second"), &["launch_first".into()][..]),
        "the second launch absorbed the session: {rows:?}"
    );
    process
}

/// A run stop whose hosting read fails after the cancel: the run is cancelled, the command
/// fails, and its message says so without claiming nothing was stopped.
#[test]
fn a_run_stop_that_cannot_read_the_multiplexer_says_the_run_is_cancelled() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let process = dummy_agent_process();
    launch_stop_agent(
        &env,
        "claude",
        "repro-session",
        "launch_repro",
        Some(TRACE_PANE),
        Some(agent_owner("repro-session", &process)),
        AgentLaunchState::Bound,
    );
    let run = stop_run_record(&env, Some("launch_repro"), Some("repro-session"));
    let stop = traced_rimz(&env, "stop-trace.log")
        .args(["--mux", "zellij"])
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "not json")
        .args(["agents", "stop", run.run_id.as_str()])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(
        text.contains(
            "repro was not stopped: repro: the run is canceled, but the multiplexer could not be \
             read: "
        ),
        "{text}"
    );
    assert!(text.contains("; no pane was closed"), "{text}");
    assert!(!text.contains("nothing was stopped"), "{text}");
    assert!(closed_stop_panes(&env).is_empty(), "{text}");
    assert_eq!(
        run_status(&env, &run),
        rimz::store::run::RunStatus::Canceled
    );
    reap_later(process);
}

#[test]
fn stop_and_focus_print_paste_ready_receipts() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut processes = Vec::new();
    let mut owner = |id: &str| {
        let process = dummy_agent_process();
        let owner = agent_owner(id, &process);
        processes.push(process);
        Some(owner)
    };
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("receipt-pet".to_owned());
            observation.launch.role = Some("receipt-pet".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = owner("receipt-session");
        },
    );
    // Focus acts on the pane the room's listing shows hosting the agent.
    let focus = traced_rimz(&env, "receipt.log")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES_FILE",
            list_stop_panes(&env, &[3]),
        )
        .args(["--mux", "zellij", "agents", "focus", "@receipt-pet"])
        .output()
        .unwrap();
    assert!(focus.status.success(), "{focus:?}");
    assert_eq!(
        String::from_utf8_lossy(&focus.stdout).trim(),
        "focused @receipt-pet"
    );
    let stop = |target: &str| {
        let panes = list_stop_panes(&env, &[3]);
        stop_command(&env, &panes, 2000)
            .args(["agents", "stop", target])
            .output()
            .unwrap()
    };
    let output = stop("@receipt-pet");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "stopped @receipt-pet (claude); resume: rimz agents resume @receipt-pet"
    );
    let show = env
        .rimz()
        .args(["agents", "show", "@receipt-pet", "--json"])
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let report: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(report["agent"]["id"], "receipt-session");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "team-receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("team-pet".to_owned());
            observation.launch.team = Some("forge".to_owned());
            observation.launch.role = Some("coder".to_owned());
            observation.launch.lane = Some(stamped_lane(&env, &env.project_root, "feat-a"));
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = owner("team-receipt-session");
        },
    );
    let output = stop("@coder#feat-a");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "stopped @coder (@team-pet) (claude); resume: rimz agents resume @team-pet"
    );
    // A seat in a RimZ worktree resumes by the name `-w` maps back to its path.
    let repo = env.project_root.file_name().unwrap().to_str().unwrap();
    let worktree = env
        .project_root
        .parent()
        .unwrap()
        .join(format!("{repo}-worktrees"))
        .join("feat-b");
    std::fs::create_dir_all(&worktree).unwrap();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "worktree-receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("worktree-pet".to_owned());
            observation.launch.team = Some("forge".to_owned());
            observation.launch.role = Some("reviewer".to_owned());
            observation.launch.lane = Some(rimz::worktree::own_lane(&env.project_root, &worktree));
            observation.worktree_path = Some(worktree.display().to_string());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = owner("worktree-receipt-session");
        },
    );
    let output = stop("@reviewer#feat-b");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "stopped @reviewer (@worktree-pet) (claude); resume: rimz agents forge.reviewer --continue -w feat-b"
    );
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "named-lane-worktree-receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("named-lane-pet".to_owned());
            observation.launch.team = Some("forge".to_owned());
            observation.launch.role = Some("coder".to_owned());
            observation.launch.lane = Some(stamped_lane(&env, &worktree, "review"));
            observation.worktree_path = Some(worktree.display().to_string());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = owner("named-lane-worktree-receipt-session");
        },
    );
    let output = stop("@coder#review");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "stopped @coder (@named-lane-pet) (claude); resume: rimz agents resume @named-lane-pet"
    );
}

/// A process that outlives the wait after its pane closed gets one SIGTERM: one that dies
/// on it is stopped and offered a resume, even when it dies later than the test override
/// of the wait before the signal; one that ignores it fails the stop, naming its pid, and
/// is left running.
#[test]
fn stop_terms_a_process_that_outlives_its_closed_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut dies = slow_term_process(&env);
    register_stop_agent(&env, "dies", TRACE_PANE, Some(agent_owner("dies", &dies)));
    let panes = list_stop_panes(&env, &[3]);
    let stop = stop_command(&env, &panes, 100)
        .args(["agents", "stop", "@dies"])
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout).trim(),
        "stopped @claude (@dies) (claude); resume: rimz agents resume @dies"
    );
    assert!(dies.try_wait().unwrap().is_some(), "SIGTERM ended it");

    let mut ignores = term_ignoring_process(&env);
    let pid = ignores.id();
    register_stop_agent(
        &env,
        "ignores",
        "terminal_4",
        Some(agent_owner("ignores", &ignores)),
    );
    let panes = list_stop_panes(&env, &[4]);
    let stop = stop_command(&env, &panes, 300)
        .args(["agents", "stop", "@ignores"])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(
        text.contains(&format!(
            "@claude#root (@ignores) was not stopped: @claude#root: its process {pid} is \
             still running \
             after RimZ sent it SIGTERM"
        )),
        "{text}"
    );
    assert!(!String::from_utf8_lossy(&stop.stdout).contains("resume"));
    assert!(ignores.try_wait().unwrap().is_none(), "it is still running");
    ignores.kill().unwrap();
    ignores.wait().unwrap();
}

/// A stop that took a swap's bound reservation for the agent follows it to the session
/// whose registration absorbed it between two of the stop's reads: it closes that
/// session's pane, ends its process, and reports the agent stopped.
#[cfg(unix)]
#[test]
fn stop_follows_a_swap_reservation_to_the_session_that_registers_over_it() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let old = dummy_agent_process();
    let mut new = dummy_agent_process();
    crate::common::wait::register_agent_with_owner(
        &env,
        "sess-old",
        "launch-planner",
        "planner",
        rimz::agents::LaunchParams::default(),
        Some(agent_owner("sess-old", &old)),
    );
    reap_later(old);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let source = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == "sess-old")
        .cloned()
        .unwrap();
    let scope = rimz::store::writer::AgentLaunchScope {
        session_name: workspace.session_name.clone(),
        cwd: env.project_root.clone(),
        branch: None,
        description: None,
    };
    let reservation = store
        .begin_agent_swap(
            &source,
            &rimz::store::writer::AgentLaunchRequest {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "launch_swap".into(),
                name: rimz::store::writer::AgentLaunchName::Explicit("planner".into()),
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                launch: rimz::agents::LaunchParams::default(),
                run_id: None,
                prompt: None,
            },
            scope,
        )
        .unwrap()
        .single_identity()
        .unwrap()
        .clone();
    store
        .bind_agent_launch(
            &reservation,
            &workspace.session_name,
            &env.project_root,
            &PaneId::from_parts(MuxName::Zellij, "terminal_4"),
            None,
        )
        .unwrap();
    let target = DeliveryRendezvous::new(&env, "stop-target");
    let panes = list_stop_panes(&env, &[4]);
    let stop = stop_command(&env, &panes, 3000)
        .env("RIMZ_TEST_STOP_AFTER_TARGET", &target.path)
        .args(["agents", "stop", "@planner"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut held = target.arrive();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-new",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("planner".to_owned());
            observation.launch_id = Some("launch-planner".into());
            observation.launch.epoch = reservation.launch.epoch;
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_4"));
            observation.runtime_owner = Some(agent_owner("sess-new", &new));
        },
    );
    assert!(
        store
            .audit_rows()
            .unwrap()
            .iter()
            .all(|row| row.agent_id != reservation.agent_id),
        "the registration absorbs the reservation"
    );
    held.write_all(&[0]).unwrap();
    let stop = stop.wait_with_output().unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(closed_stop_panes(&env), ["terminal_4"]);
    assert!(new.try_wait().unwrap().is_some(), "SIGTERM ended it");
}

/// An agent no listed pane hosts while its process lives is not stopped, and nothing is
/// signalled: RimZ cannot tell that process belongs to an agent it ended.
#[test]
fn stop_of_an_agent_in_no_pane_with_a_live_process_fails_naming_the_pid() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut process = dummy_agent_process();
    let pid = process.id();
    register_stop_agent(
        &env,
        "elsewhere",
        TRACE_PANE,
        Some(agent_owner("elsewhere", &process)),
    );
    let panes = list_stop_panes(&env, &[]);
    let stop = stop_command(&env, &panes, 100)
        .args(["agents", "stop", "@elsewhere"])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(
        text.contains(&format!(
            "RimZ found no pane for it in this room and did not signal its process {pid}, \
             which is still running"
        )),
        "{text}"
    );
    assert!(closed_stop_panes(&env).is_empty());
    assert!(process.try_wait().unwrap().is_none(), "it is still running");
    process.kill().unwrap();
    process.wait().unwrap();
}

/// A pane that is listed again after its first two closes is closed a third time, and once
/// it is gone the stop ends the owner. The stop closes again only within its owner-exit
/// bound, and each pass spawns the fake zellij several times, so the bound is wide enough
/// for slow spawns under gate load (8 s against the 1 s the two reclose waits need).
#[test]
fn stop_recloses_a_pane_that_reappears_after_its_first_close() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut owner = dummy_agent_process();
    register_stop_agent(
        &env,
        "returns",
        TRACE_PANE,
        Some(agent_owner("returns", &owner)),
    );
    let panes = list_stop_panes(&env, &[3]);
    let shim = crate::common::write_path_shim(
        &env.home_root.join("reappearing-pane"),
        "zellij",
        r#""$RIMZ_TEST_TRACE" "$@" || exit "$?"
for arg do
    if [ "$arg" = close-pane ]; then
        returns=0
        if [ -e "$RIMZ_TEST_RETURNED" ]; then read -r returns < "$RIMZ_TEST_RETURNED"; fi
        if [ "$returns" -lt 2 ]; then
            printf '%s\n' "$((returns + 1))" > "$RIMZ_TEST_RETURNED"
            printf '%s' '[{"id":3,"is_plugin":false,"tab_id":1,"pane_command":"claude"}]' > "$RIMZ_TEST_ZELLIJ_LIST_PANES_FILE"
        fi
    fi
done
"#,
    );
    let stop = stop_command(&env, &panes, 8000)
        .env("RIMZ_ZELLIJ_BIN", shim)
        .env("RIMZ_TEST_TRACE", zellij_trace_shim())
        .env("RIMZ_TEST_RETURNED", env.home_root.join("returned"))
        .args(["agents", "stop", "@returns"])
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(
        closed_stop_panes(&env),
        [TRACE_PANE, TRACE_PANE, TRACE_PANE]
    );
    assert!(owner.try_wait().unwrap().is_some(), "its process is gone");
}

/// A pane that stays listed is closed again until the owner-exit bound passes, and the stop
/// fails without signalling the hosted owner. The bound leaves room for one reclose under
/// slow zellij spawns (5 s against the 0.5 s reclose wait).
#[test]
fn stop_bounds_repeated_closes_of_a_reappearing_pane_without_signalling_its_owner() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut owner = dummy_agent_process();
    register_stop_agent(
        &env,
        "returns",
        TRACE_PANE,
        Some(agent_owner("returns", &owner)),
    );
    let started = Instant::now();
    let stop = traced_rimz(&env, "stop-trace.log")
        .args(["--mux", "zellij", "agents", "stop", "@returns"])
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "5000")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":3,"is_plugin":false,"tab_id":1,"pane_command":"claude"}]"#,
        )
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    assert!(started.elapsed() >= Duration::from_millis(5000));
    assert!(
        String::from_utf8_lossy(&stop.stderr).contains("a pane still hosts it: zellij:terminal_3")
    );
    assert!(
        closed_stop_panes(&env).len() >= 2,
        "a listed pane is closed again"
    );
    assert!(
        owner.try_wait().unwrap().is_none(),
        "a hosted owner must not be signalled"
    );
    owner.kill().unwrap();
    owner.wait().unwrap();
}

#[test]
fn stop_cancels_a_never_bound_launch_without_recording_a_session_end() {
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};
    for already_failed in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let workspace = env.resolve_workspace(&env.project_root);
        let batch = store
            .begin_agent_launch_batch(
                &[AgentLaunchRequest {
                    kind: AgentKind::new_unchecked("claude"),
                    login: rimz::store::writer::LaunchLogin::RoomDefault,
                    agent_id: "launch_never_bound".into(),
                    name: AgentLaunchName::Explicit("unbound".into()),
                    launch: Default::default(),
                    run_id: None,
                    prompt: None,
                }],
                AgentLaunchScope {
                    session_name: workspace.session_name,
                    cwd: env.project_root.clone(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap();
        if already_failed {
            store.fail_agent_launch_batch(&batch).unwrap();
        }
        let before = store.read_events().unwrap().len();
        let panes = list_stop_panes(&env, &[]);
        for _ in 0..2 {
            let stop = stop_command(&env, &panes, 100)
                .args(["agents", "stop", "@unbound"])
                .output()
                .unwrap();
            assert!(stop.status.success(), "{stop:?}");
            assert!(String::from_utf8_lossy(&stop.stdout).starts_with("stopped "));
            let row = store.snapshot().unwrap().agents[0].clone();
            assert_eq!(row.status, rimz::agents::AgentStatus::Failed);
            assert!(row.ended_at.is_none());
            assert_eq!(
                store.read_events().unwrap().len(),
                before + usize::from(!already_failed)
            );
        }
        assert!(closed_stop_panes(&env).is_empty());
    }
}

/// An agent whose process RimZ does not know is stopped only once its end is recorded:
/// without one the stop fails in the user's words; an end recorded while the stop waits
/// makes it a stop.
#[test]
fn stop_of_an_unknown_process_succeeds_only_once_its_end_is_recorded() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_stop_agent(&env, "silent", TRACE_PANE, None);
    let panes = list_stop_panes(&env, &[3]);
    let stop = stop_command(&env, &panes, 100)
        .args(["agents", "stop", "@silent"])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(
        text.contains(
            "@claude#root (@silent) was not stopped: @claude#root: RimZ could not \
             confirm its process is gone; the stop succeeds once the agent's end is recorded"
        ),
        "{text}"
    );
    assert_eq!(closed_stop_panes(&env), [TRACE_PANE]);

    register_stop_agent(&env, "ending", "terminal_4", None);
    let panes = list_stop_panes(&env, &[4]);
    let child = stop_command(&env, &panes, 30_000)
        .args(["agents", "stop", "@ending"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while closed_stop_panes(&env).len() < 2 {
        assert!(Instant::now() < deadline, "the stop never closed the pane");
        std::thread::sleep(Duration::from_millis(20));
    }
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "ending",
        LifecycleSignal::Ended,
        |_| {},
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "stopped @ending (claude); resume: rimz agents resume @ending"
    );
}

/// A stop whose first read of the multiplexer fails changes nothing, even with a pushed
/// topology on disk that lists the agent's pane: no run cancelled, no pane closed, the
/// idle stop still armed; the reason names the failure.
#[test]
fn stop_whose_mux_read_fails_changes_nothing() {
    use rimz::store::run::{RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pid = env.agent_owner_pid();
    register_stop_agent(
        &env,
        "unread",
        TRACE_PANE,
        Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "unread",
            pid,
        )),
    );
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        vec![rimz::mux::zellij::pane_topology::PaneTopologyPane {
            id: 3,
            is_plugin: false,
            is_fullscreen: false,
            is_held: false,
            exited: false,
            is_suppressed: false,
            is_floating: false,
            tab_position: 0,
            tab_viewed: true,
            stable_tab_id: None,
            tab_name: Some("main".to_owned()),
            pane_columns: Some(100),
            pane_x: Some(0),
            title: Some("claude".to_owned()),
            pane_command: Some("claude".to_owned()),
            pane_cwd: None,
            pane_pid: None,
            terminal_command: Some("claude".to_owned()),
        }],
    );
    let mut run = RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("unread".into());
    run.status = RunStatus::Running;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let armed = || rimz::store::idle_stop::read(env.store().paths()).len();
    let request = traced_rimz(&env, "stop-trace.log")
        .args(["agents", "stop", "@unread", "--when-idle"])
        .output()
        .unwrap();
    assert!(request.status.success(), "{request:?}");
    assert_eq!(armed(), 1);
    let subscribed = || crate::common::wait::wait_instances(&env).0.len();
    run_success(
        env.rimz()
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "unread")
            .args(["watch", "pr=merged"]),
        "arm the agent's wait",
    );
    assert_eq!(subscribed(), 1);

    let failed_query = crate::common::write_path_shim(
        &env.home_root.join("query-fails"),
        "zellij",
        r#"case "$*" in
    *list-panes*) printf '%s' 'simulated authoritative query failure' >&2; exit 1;;
esac
exec "$RIMZ_TEST_TRACE" "$@"
"#,
    );
    for failure in 0..3 {
        let mut command = traced_rimz(&env, "stop-trace.log");
        if failure == 2 {
            command
                .env("PATH", env.home_root.join("no-binaries"))
                .env("RIMZ_ZELLIJ_BIN", env.home_root.join("no-zellij"))
                .env_remove("TMUX")
                .env_remove("ZELLIJ");
        } else {
            command.args(["--mux", "zellij"]);
            if failure == 1 {
                command
                    .env("RIMZ_ZELLIJ_BIN", &failed_query)
                    .env("RIMZ_TEST_TRACE", zellij_trace_shim());
            } else {
                command.env("RIMZ_TEST_ZELLIJ_LIST_PANES", "not json");
            }
        }
        let stop = command
            .args(["agents", "stop", "@unread"])
            .output()
            .unwrap();
        assert!(!stop.status.success(), "{stop:?}");
        let text = String::from_utf8_lossy(&stop.stderr);
        assert!(
            text.contains(
                "@claude#root (@unread) was not stopped: @claude#root: the multiplexer \
                 could not be read: "
            ),
            "{text}"
        );
        if failure == 1 {
            assert!(
                text.contains("simulated authoritative query failure"),
                "{text}"
            );
        }
        assert!(text.contains("; nothing was stopped"), "{text}");
        assert!(closed_stop_panes(&env).is_empty(), "{text}");
        assert_eq!(
            rimz::harness::run::load(env.store().paths(), &run.run_id)
                .unwrap()
                .status,
            RunStatus::Running
        );
        assert_eq!(armed(), 1);
        assert_eq!(subscribed(), 1);
    }
}

#[test]
fn stop_waits_only_for_the_closed_pane_of_a_shared_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("claude");
    let pid = env.agent_owner_pid();
    let mut receipt_process = dummy_agent_process();
    for (id, name, pane, owner) in [
        (
            "receipt-session",
            "receipt-pet",
            TRACE_PANE,
            agent_owner("receipt-session", &receipt_process),
        ),
        (
            "other-session",
            "other-pet",
            "terminal_4",
            rimz::store::runtime::process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "other-session",
                pid,
            ),
        ),
    ] {
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            id,
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some(name.to_owned());
                observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
                observation.runtime_owner = Some(owner.clone());
            },
        );
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                workspace.session_name.clone(),
                &kind,
                AgentLaunchPayload {
                    agent_id: id.into(),
                    launch_id: Some("launch_shared".into()),
                    system_prompt_digest: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                    runtime_owner: Some(owner),
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    }
    append_lifecycle(
        &env,
        "claude",
        "UserPromptSubmit",
        "other-session",
        LifecycleSignal::TurnStarted { turn_id: None },
        |_| {},
    );
    let projection = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    assert_eq!(projection.agents.len(), 2);
    assert!(
        projection
            .agents
            .iter()
            .all(|agent| agent.ended_at.is_none())
    );
    assert_eq!(
        rimz::address::launch_row(&projection.agents, &kind, &"receipt-session".into())
            .unwrap()
            .agent_id,
        "other-session"
    );

    let panes = list_stop_panes(&env, &[3, 4]);
    let child = stop_command(&env, &panes, 10_000)
        .args(["agents", "stop", "@receipt-session"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_stop_close(&env);
    receipt_process.kill().unwrap();
    receipt_process.wait().unwrap();
    let ended = Instant::now();
    let stop = child.wait_with_output().unwrap();
    let elapsed = ended.elapsed();
    assert!(stop.status.success(), "{stop:?}");
    let receipt = String::from_utf8_lossy(&stop.stdout);
    assert_eq!(
        receipt.trim(),
        "stopped @receipt-pet (claude); resume: rimz agents resume @receipt-pet"
    );
    assert!(elapsed < Duration::from_secs(5), "stop took {elapsed:?}");
    assert_eq!(closed_stop_panes(&env), [TRACE_PANE]);
    assert_eq!(
        rimz::proc::process_liveness(pid, None),
        rimz::proc::ProcessLiveness::Live,
        "the other row's process is untouched"
    );
}

#[test]
fn stop_non_resumable_agent_omits_resume_clause() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let process = dummy_agent_process();
    let owner = agent_owner("launch_receipt-session", &process);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "launch_receipt-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("receipt-pet".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = Some(owner);
        },
    );
    let panes = list_stop_panes(&env, &[3]);
    let stop = stop_command(&env, &panes, 2000)
        .args(["agents", "stop", "@receipt-pet"])
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout).trim(),
        "stopped @claude (@receipt-pet) (claude)"
    );
    reap_later(process);
}

/// A stop says which pane stays open: a root whose close fails was not stopped, is not
/// signalled, and keeps its idle-stop request; a root that closed while its child failed
/// was stopped and retired, and the command still fails naming the child; a stdin batch
/// that names the stopped root still stops the rest and exits 1.
#[test]
fn stop_reports_a_pane_left_open_and_a_child_that_failed() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut process = dummy_agent_process();
    let owner = agent_owner("parent", &process);
    let register = |id: &'static str, parent: Option<&'static str>| {
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            id,
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some(id.to_owned());
                let Some(parent) = parent else {
                    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
                    observation.runtime_owner = Some(owner.clone());
                    return;
                };
                observation.launch.parent_agent_id = Some(parent.into());
                observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                observation.launch.launch_depth = Some(1);
            },
        );
    };
    register("parent", None);
    register("child", Some("parent"));
    let panes = list_stop_panes(&env, &[3]);
    let stop = |args: &[&str], fail_close: bool| {
        let mut command = stop_command(&env, &panes, 300);
        if fail_close {
            command.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1");
        }
        let output = command
            .args(["agents", "stop"])
            .args(args)
            .output()
            .expect("agents stop");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr),
        )
    };
    let armed = || rimz::store::idle_stop::read(env.store().paths()).len();
    let subscribed = || crate::common::wait::wait_instances(&env).0.len();
    assert!(stop(&["@parent", "--when-idle"], false).0);
    run_success(
        env.rimz()
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "parent")
            .args(["watch", "pr=merged"]),
        "arm the parent's wait",
    );
    assert_eq!(subscribed(), 1);

    let (ok, text) = stop(&["@parent"], true);
    assert!(!ok, "{text}");
    assert!(text.contains("@parent#root was not stopped: "), "{text}");
    assert!(
        text.contains(
            "@parent#root: a pane still hosts it: zellij:terminal_3; closing it failed: "
        ),
        "{text}"
    );
    assert!(
        text.contains("simulated zellij close-pane failure"),
        "{text}"
    );
    assert!(process.try_wait().unwrap().is_none(), "no SIGTERM: {text}");
    assert_eq!(armed(), 1, "a root left open keeps its request");
    assert_eq!(subscribed(), 1, "a root left open keeps its subscriptions");

    let (ok, text) = stop(&["@parent", "--all"], true);
    assert!(!ok, "{text}");
    assert!(text.contains("error @parent: "), "{text}");
    assert!(!text.contains("stopped @parent"), "{text}");
    assert_eq!(armed(), 1);
    assert_eq!(subscribed(), 1);

    let (ok, text) = stop(&["@parent"], false);
    assert!(!ok, "{text}");
    assert!(text.contains("@parent#root stopped, but: "), "{text}");
    assert!(
        text.contains("@child") && text.contains("RimZ could not confirm its process is gone"),
        "{text}"
    );
    assert_eq!(armed(), 0, "a root that closed is retired");
    assert_eq!(
        subscribed(),
        0,
        "a root that closed retires its subscriptions"
    );
    assert!(process.try_wait().unwrap().is_some(), "SIGTERM ended it");

    // `late` has its own pane and owner, so its stop can confirm its process is gone.
    let late = dummy_agent_process();
    register_stop_agent(&env, "late", "terminal_4", Some(agent_owner("late", &late)));
    reap_later(late);
    let panes = list_stop_panes(&env, &[4]);
    let mut command = stop_command(&env, &panes, 1000);
    command
        .args(["agents", "stop", "-", "--all"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("agents stop -");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"@parent\n@late\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("error @parent: "), "{text}");
    assert!(text.contains("stopped @late"), "the batch goes on: {text}");
}

/// A failed close counts as a stop once a fresh read finds the agent's process dead, the
/// session ending while the stop waits; an agent whose pane stays listed keeps the
/// failure, naming the pane, and its process is not signalled.
#[test]
fn stop_counts_a_failed_close_of_an_agent_that_ends_with_its_owner_as_stopped() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut owner = dummy_agent_process();
    let lifecycle = |id: &'static str, pane: &str, pid: u32, signal| {
        let owner =
            rimz::store::runtime::process_owner(rimz::pane::RuntimeOwnerKind::Agent, id, pid);
        let event = match signal {
            LifecycleSignal::Registered => "SessionStart",
            _ => "SessionEnd",
        };
        append_lifecycle(&env, "claude", event, id, signal, |observation| {
            observation.agent_name = Some(id.to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
            observation.runtime_owner = Some(owner.clone());
        });
    };
    lifecycle(
        "ending",
        TRACE_PANE,
        owner.id(),
        LifecycleSignal::Registered,
    );
    let lingering = env.agent_owner_pid();
    lifecycle(
        "lingering",
        "terminal_4",
        lingering,
        LifecycleSignal::Registered,
    );
    let armed = || rimz::store::idle_stop::read(env.store().paths()).len();
    let panes = list_stop_panes(&env, &[3, 4]);
    let stop = |target: &str, bound_ms: u64| {
        stop_command(&env, &panes, bound_ms)
            .env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1")
            .args(["agents", "stop", target])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("agents stop")
    };

    let child = stop("@ending", 30_000);
    wait_for_stop_close(&env);
    lifecycle("ending", TRACE_PANE, owner.id(), LifecycleSignal::Ended);
    owner.kill().unwrap();
    owner.wait().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "stopped @ending (claude); resume: rimz agents resume @ending\n",
        "{output:?}"
    );

    let output = stop("@lingering", 300).wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains(
            "@claude#root (@lingering) was not stopped: @claude#root: a pane still hosts it: \
             zellij:terminal_4"
        ),
        "{text}"
    );
    assert_eq!(
        rimz::proc::process_liveness(lingering, None),
        rimz::proc::ProcessLiveness::Live,
        "no SIGTERM"
    );
    assert_eq!(armed(), 0);
}

/// A close whose call fails after the multiplexer dropped the pane is still this stop's
/// close: the owner that outlives the hangup gets the one SIGTERM, and the stop succeeds.
#[test]
fn stop_terms_the_owner_of_a_pane_whose_close_errored_after_it_left() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut owner = dummy_agent_process();
    register_stop_agent(
        &env,
        "erred",
        TRACE_PANE,
        Some(agent_owner("erred", &owner)),
    );
    let panes = list_stop_panes(&env, &[3]);
    let shim = crate::common::write_path_shim(
        &env.home_root.join("close-errs-after"),
        "zellij",
        r#""$RIMZ_TEST_TRACE" "$@" || exit "$?"
for arg do
    if [ "$arg" = close-pane ]; then
        printf '%s' 'simulated client timeout after the close' >&2
        exit 1
    fi
done
"#,
    );
    let stop = stop_command(&env, &panes, 1000)
        .env("RIMZ_ZELLIJ_BIN", shim)
        .env("RIMZ_TEST_TRACE", zellij_trace_shim())
        .args(["agents", "stop", "@erred"])
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert_eq!(
        String::from_utf8_lossy(&stop.stdout).trim(),
        "stopped @claude (@erred) (claude); resume: rimz agents resume @erred"
    );
    assert_eq!(closed_stop_panes(&env), [TRACE_PANE]);
    assert!(owner.try_wait().unwrap().is_some(), "SIGTERM ended it");
}

/// A subagent whose process outlives its stop keeps an unended row, so the next stop of
/// its parent still reaches it and fails naming it.
#[test]
fn a_subagent_that_survives_its_stop_stays_unended_for_its_parents_stop() {
    use rimz::store::run::{RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let parent = dummy_agent_process();
    let parent_owner = agent_owner("parent", &parent);
    reap_later(parent);
    let mut child = term_ignoring_process(&env);
    let child_pid = child.id();
    let child_owner = agent_owner("child", &child);
    for (id, pane, owner, of) in [
        ("parent", TRACE_PANE, parent_owner, None),
        ("child", "terminal_4", child_owner, Some("parent")),
    ] {
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            id,
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some(id.to_owned());
                observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
                observation.runtime_owner = Some(owner.clone());
                if let Some(parent) = of {
                    observation.launch.parent_agent_id = Some(parent.into());
                    observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                    observation.launch.launch_depth = Some(1);
                }
            },
        );
    }
    let workspace = env.resolve_workspace(&env.project_root);
    let mut run = RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.agent_name = Some("child".to_owned());
    run.subagent = true;
    run.status = RunStatus::Completed;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let panes = list_stop_panes(&env, &[3, 4]);
    let child_ended = || {
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .iter()
            .find(|agent| agent.agent_id == "child")
            .unwrap()
            .ended_at
    };

    let stop = stop_command(&env, &panes, 300)
        .args(["agents", "stop", "@child"])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(
        text.contains(&format!(
            "its process {child_pid} is still running after RimZ sent it SIGTERM"
        )),
        "{text}"
    );
    assert_eq!(
        child_ended(),
        None,
        "a surviving child's end is not recorded"
    );

    let stop = stop_command(&env, &panes, 300)
        .args(["agents", "stop", "@parent"])
        .output()
        .unwrap();
    assert!(!stop.status.success(), "{stop:?}");
    let text = String::from_utf8_lossy(&stop.stderr);
    assert!(text.contains("@parent#root stopped, but: @child"), "{text}");
    assert!(
        text.contains(&format!(
            "RimZ found no pane for it in this room and did not signal its process {child_pid}"
        )),
        "{text}"
    );
    assert_eq!(child_ended(), None);
    assert!(child.try_wait().unwrap().is_none(), "the child still runs");
    child.kill().unwrap();
    child.wait().unwrap();
}

/// On tmux, a room session the server no longer has, or no server at all, hosts nothing:
/// the stop judges the agent instead of failing on the read. A denied socket stays a read
/// that failed.
#[test]
fn stop_reads_a_gone_tmux_session_as_hosting_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let mut process = dummy_agent_process();
    let pid = process.id();
    register_stop_agent(
        &env,
        "orphaned",
        TRACE_PANE,
        Some(agent_owner("orphaned", &process)),
    );
    let bin = env.home_root.join("gone-tmux");
    crate::common::write_path_shim(
        &bin,
        "tmux",
        r#"case "$*" in
    *list-panes*) printf '%s\n' "$RIMZ_TEST_TMUX_STDERR" >&2; exit 1;;
    *-V*) echo 'tmux 3.5';;
esac
"#,
    );
    for (stderr, gone) in [
        ("can't find session: rimz-room", true),
        ("can't find window: rimz-room", true),
        ("no server running on /tmp/rimz-gone/default", true),
        (
            "error connecting to /tmp/rimz-gone/default (No such file or directory)",
            true,
        ),
        (
            "error connecting to /tmp/rimz-gone/default (Permission denied)",
            false,
        ),
    ] {
        let stop = env
            .rimz()
            .env("PATH", crate::common::path_with_front(&bin))
            .env("RIMZ_TEST_TMUX_STDERR", stderr)
            .args(["--mux", "tmux", "agents", "stop", "@orphaned"])
            .output()
            .unwrap();
        assert!(!stop.status.success(), "{stop:?}");
        let text = String::from_utf8_lossy(&stop.stderr);
        let expected = if gone {
            format!(
                "@claude#root (@orphaned) was not stopped: @claude#root: RimZ found \
                 no pane for it in this room and did not signal its process {pid}, which is still \
                 running"
            )
        } else {
            "@claude#root (@orphaned) was not stopped: @claude#root: the multiplexer \
             could not be read: "
                .to_owned()
        };
        assert!(text.contains(&expected), "{stderr}: {text}");
        assert_eq!(
            text.contains("the multiplexer could not be read"),
            !gone,
            "{stderr}: {text}"
        );
    }
    assert!(process.try_wait().unwrap().is_none(), "it is still running");
    process.kill().unwrap();
    process.wait().unwrap();
}

/// Hosted and unhosted ended-but-OS-live stragglers:
/// - `agents focus @name` reaches a hosted straggler pane by containment without exposing ended
///   rows in normal `agents list`.
/// - `agents stop @name` and `agents stop <pane_id>` close hosted straggler panes and end their
///   processes.
/// - `agents stop @name` on an unhosted straggler sends token-verified SIGTERM and succeeds, while
///   an unended unhosted agent still refuses without signaling.
#[cfg(unix)]
#[test]
fn straggler_agents_stop_and_focus_by_name_and_pane_id_hosted_and_unhosted() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let workspace = env.resolve_workspace(&env.project_root);

    let mut hosted_by_name = dummy_agent_process();
    let mut hosted_by_pane = dummy_agent_process();
    let mut unhosted_straggler = dummy_agent_process();
    let mut unended_unhosted = dummy_agent_process();

    // Register all four agents, then end the first three so they become live stragglers.
    for (id, pane, proc) in [
        ("hosted-name", "terminal_3", &hosted_by_name),
        ("hosted-pane", "terminal_4", &hosted_by_pane),
        ("unhosted-strag", "terminal_9", &unhosted_straggler),
        ("unended-live", "terminal_10", &unended_unhosted),
    ] {
        register_stop_agent(&env, id, pane, Some(agent_owner(id, proc)));
    }
    for (id, proc) in [
        ("hosted-name", &hosted_by_name),
        ("hosted-pane", &hosted_by_pane),
        ("unhosted-strag", &unhosted_straggler),
    ] {
        append_lifecycle(
            &env,
            "claude",
            "SessionEnd",
            id,
            LifecycleSignal::Ended,
            |observation| {
                observation.runtime_owner = Some(agent_owner(id, proc));
            },
        );
    }

    // Seed topology with `pane_pid` containment for panes 3 and 4 only; panes 9 and 10 are absent.
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        vec![
            serde_json::from_value(json!({
                "id": 3,
                "tab_id": 1,
                "pane_command": "claude",
                "pane_pid": hosted_by_name.id(),
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "id": 4,
                "tab_id": 1,
                "pane_command": "claude",
                "pane_pid": hosted_by_pane.id(),
            }))
            .unwrap(),
        ],
    );
    let panes = list_stop_panes(&env, &[3, 4]);

    // 1. Ended stragglers stay invisible in `agents list`.
    let listed = stop_command(&env, &panes, 200)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .args(["agents", "list"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    let listed_out = String::from_utf8_lossy(&listed.stdout);
    assert!(
        !listed_out.contains("hosted-name")
            && !listed_out.contains("hosted-pane")
            && !listed_out.contains("unhosted-strag"),
        "ended stragglers must remain hidden from normal agents list:\n{listed_out}"
    );

    // 2. `agents focus @hosted-name` falls back to containment-matched pane `terminal_3`.
    let focus = stop_command(&env, &panes, 200)
        .args(["agents", "focus", "@hosted-name"])
        .output()
        .unwrap();
    assert!(focus.status.success(), "{focus:?}");
    let trace = std::fs::read_to_string(env.project_root.join("stop-trace.log")).unwrap();
    assert!(
        trace.contains("focus-pane-id\tterminal_3"),
        "focus must reach straggler pane terminal_3:\n{trace}"
    );

    // 3. `agents stop @hosted-name` closes terminal_3 and ends its process.
    let stop_name = stop_command(&env, &panes, 200)
        .args(["agents", "stop", "@hosted-name"])
        .output()
        .unwrap();
    assert!(stop_name.status.success(), "{stop_name:?}");
    assert_eq!(closed_stop_panes(&env), ["terminal_3"], "{stop_name:?}");
    assert!(
        hosted_by_name.try_wait().unwrap().is_some(),
        "hosted straggler process must exit after stop"
    );

    // 4. `agents stop zellij:terminal_4` resolves the straggler by pane id, closes it, and ends it.
    let stop_pane = stop_command(&env, &panes, 200)
        .args(["agents", "stop", "zellij:terminal_4"])
        .output()
        .unwrap();
    assert!(stop_pane.status.success(), "{stop_pane:?}");
    assert_eq!(
        closed_stop_panes(&env),
        ["terminal_3", "terminal_4"],
        "{stop_pane:?}"
    );
    assert!(
        hosted_by_pane.try_wait().unwrap().is_some(),
        "pane-id targeted straggler process must exit after stop"
    );

    // 5. Unhosted straggler receives token-verified SIGTERM and succeeds.
    let stop_unhosted = stop_command(&env, &panes, 200)
        .args(["agents", "stop", "@unhosted-strag"])
        .output()
        .unwrap();
    assert!(stop_unhosted.status.success(), "{stop_unhosted:?}");
    assert!(
        unhosted_straggler.try_wait().unwrap().is_some(),
        "unhosted straggler process must be signaled and dead"
    );

    // 6. Unended unhosted agent keeps existing no-signal refusal behavior.
    let stop_unended = stop_command(&env, &panes, 200)
        .args(["agents", "stop", "@unended-live"])
        .output()
        .unwrap();
    assert!(!stop_unended.status.success(), "{stop_unended:?}");
    assert!(
        String::from_utf8_lossy(&stop_unended.stderr).contains(&format!(
            "RimZ found no pane for it in this room and did not signal its process {}",
            unended_unhosted.id()
        )),
        "{stop_unended:?}"
    );
    assert!(
        unended_unhosted.try_wait().unwrap().is_none(),
        "unended unhosted process must not be signaled"
    );

    for child in [
        &mut hosted_by_name,
        &mut hosted_by_pane,
        &mut unhosted_straggler,
        &mut unended_unhosted,
    ] {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// A same-PID `/clear` predecessor (including bare legacy `<ticks>` vs tagged `ns:<ino>:<ticks>`
/// across a reload) is never classified as a straggler by `agents stop` and never signals the
/// live successor process.
#[cfg(unix)]
#[test]
fn same_pid_clear_successor_is_never_classified_as_straggler_or_signaled() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let workspace = env.resolve_workspace(&env.project_root);

    let mut process = dummy_agent_process();
    let tagged_owner = agent_owner("cleared-new", &process);
    let tagged_start = tagged_owner
        .process_start
        .clone()
        .expect("tagged start token");
    let bare_ticks = tagged_start
        .rsplit_once(':')
        .map_or(tagged_start.as_str(), |(_, ticks)| ticks)
        .to_owned();
    let bare_owner = rimz::pane::RuntimeOwner {
        process_start: Some(bare_ticks),
        ..tagged_owner.clone()
    };

    // Old session ended on `/clear` with bare start token; new session is unended with tagged
    // token.
    register_stop_agent(&env, "cleared-old", "terminal_3", Some(bare_owner.clone()));
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "cleared-old",
        LifecycleSignal::Ended,
        |observation| {
            observation.runtime_owner = Some(bare_owner);
        },
    );
    register_stop_agent(&env, "cleared-new", "terminal_3", Some(tagged_owner));

    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        vec![
            serde_json::from_value(json!({
                "id": 3,
                "tab_id": 1,
                "pane_command": "claude",
                "pane_pid": process.id(),
            }))
            .unwrap(),
        ],
    );
    let panes = list_stop_panes(&env, &[3]);

    let stop = stop_command(&env, &panes, 200)
        .args(["agents", "stop", "@cleared-old"])
        .output()
        .unwrap();
    assert!(
        !stop.status.success(),
        "stopping a /clear predecessor must refuse rather than targeting the live successor: {stop:?}"
    );
    assert!(
        closed_stop_panes(&env).is_empty(),
        "pane hosting the /clear successor must stay open"
    );
    assert!(
        process.try_wait().unwrap().is_none(),
        "the shared OS process of the live /clear successor must never be signaled"
    );

    let _ = process.kill();
    let _ = process.wait();
}

/// An idle stop re-reads its request once the stop's first hosting read is in: a request
/// withdrawn while that read ran closes nothing and records no assist.
#[test]
fn idle_stop_withdrawn_during_the_hosting_read_closes_nothing() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_id = PaneId::from_parts(MuxName::Zellij, TRACE_PANE);
    let mut process = dummy_agent_process();
    let owner = agent_owner("provider-session", &process);
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "Stop",
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        append_lifecycle(
            &env,
            "claude",
            event,
            "provider-session",
            signal,
            |observation| {
                observation.pane_id = Some(pane_id.clone());
                observation.runtime_owner = Some(owner.clone());
            },
        );
    }
    let store = env.store();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut pane = agent_pane(&env, "claude");
    pane.session_name = session.clone();
    let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![pane],
        rimz::utils::time::unix_now_ms(),
        session.clone(),
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().pane_frame_path(),
        &frame,
    )
    .unwrap();
    run_success(
        traced_rimz(&env, "withdraw-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(["agents", "stop", "@claude", "--when-idle", "0s"]),
        "arm the idle stop",
    );
    assert_eq!(rimz::store::idle_stop::read(store.paths()).len(), 1);
    // The room's authoritative listing withdraws the request while the stop reads it.
    let shim = crate::common::write_path_shim(
        &env.home_root.join("withdraw-on-read"),
        "zellij",
        r#"case "$*" in
    *list-panes*)
        if [ ! -e "$RIMZ_TEST_WITHDRAWN" ]; then
            : > "$RIMZ_TEST_WITHDRAWN"
            "$RIMZ_TEST_RIMZ" agents stop @claude --when-idle off >/dev/null || exit "$?"
        fi;;
esac
exec "$RIMZ_TEST_TRACE" "$@"
"#,
    );
    let helper = env
        .rimz()
        .env("RIMZ_ZELLIJ_BIN", shim)
        .env("RIMZ_TEST_TRACE", zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.project_root.join("withdraw-trace.log"),
        )
        .env("RIMZ_TEST_RIMZ", env.rimz().get_program())
        .env("RIMZ_TEST_WITHDRAWN", env.home_root.join("withdrawn"))
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh"}]"#,
        )
        .args(rimz::child_process::agent_helper_argv(
            "idle-stop",
            &IdleStopHelperRequest {
                workspace_id: env.workspace_id.clone(),
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "provider-session".into(),
                pane_id: pane_id.clone(),
                label: "@claude".into(),
            },
        ))
        .output()
        .unwrap();
    assert!(helper.status.success(), "{helper:?}");
    assert!(
        env.home_root.join("withdrawn").exists(),
        "the stop read the room"
    );
    assert!(rimz::store::idle_stop::read(store.paths()).is_empty());
    let trace = std::fs::read_to_string(env.project_root.join("withdraw-trace.log")).unwrap();
    assert!(!trace.contains("close-pane"), "{trace}");
    let stats = run_success(
        env.rimz().args(["stats", "--assists", "--all", "--json"]),
        "assist stats",
    );
    let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert!(
        stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["assist"] != "idle_stop"),
        "{stats}"
    );
    assert!(process.try_wait().unwrap().is_none(), "it is still running");
    process.kill().unwrap();
    process.wait().unwrap();
}

/// An idle stop withdrawn during the stop's hosting read leaves a staying
/// session run open; once an unwithdrawn stop passes that check, the session
/// run settles completed rather than canceled.
#[test]
fn idle_stop_withdrawn_during_the_hosting_read_leaves_session_run_open() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    use rimz::store::run::{RunLifecycle, RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_id = PaneId::from_parts(MuxName::Zellij, TRACE_PANE);
    let mut process = dummy_agent_process();
    let owner = agent_owner("provider-session", &process);
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "Stop",
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        append_lifecycle(
            &env,
            "claude",
            event,
            "provider-session",
            signal,
            |observation| {
                observation.pane_id = Some(pane_id.clone());
                observation.runtime_owner = Some(owner.clone());
            },
        );
    }
    let store = env.store();
    let kind = AgentKind::new_unchecked("claude");
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "stay".to_owned(),
        env.project_root.clone(),
    );
    run.lifecycle = RunLifecycle::Session;
    run.agent_id = Some("provider-session".into());
    run.status = RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).expect("create session run");

    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut pane = agent_pane(&env, "claude");
    pane.session_name = session.clone();
    let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![pane],
        rimz::utils::time::unix_now_ms(),
        session.clone(),
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().pane_frame_path(),
        &frame,
    )
    .unwrap();
    let arm = || {
        run_success(
            traced_rimz(&env, "withdraw-session-trace.log")
                .env("RIMZ_TEST_PANE_LIST", &fixture)
                .args(["agents", "stop", "@claude", "--when-idle", "0s"]),
            "arm the idle stop",
        );
    };
    arm();
    assert_eq!(rimz::store::idle_stop::read(store.paths()).len(), 1);
    let request = IdleStopHelperRequest {
        workspace_id: env.workspace_id.clone(),
        kind: kind.clone(),
        agent_id: "provider-session".into(),
        pane_id: pane_id.clone(),
        label: "@claude".into(),
    };
    // Withdraw the request while the stop reads the room's pane listing.
    let shim = crate::common::write_path_shim(
        &env.home_root.join("withdraw-session-on-read"),
        "zellij",
        r#"case "$*" in
    *list-panes*)
        if [ ! -e "$RIMZ_TEST_WITHDRAWN" ]; then
            : > "$RIMZ_TEST_WITHDRAWN"
            "$RIMZ_TEST_RIMZ" agents stop @claude --when-idle off >/dev/null || exit "$?"
        fi;;
esac
exec "$RIMZ_TEST_TRACE" "$@"
"#,
    );
    let helper = env
        .rimz()
        .env("RIMZ_ZELLIJ_BIN", shim)
        .env("RIMZ_TEST_TRACE", zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.project_root.join("withdraw-session-trace.log"),
        )
        .env("RIMZ_TEST_RIMZ", env.rimz().get_program())
        .env("RIMZ_TEST_WITHDRAWN", env.home_root.join("withdrawn"))
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh"}]"#,
        )
        .args(rimz::child_process::agent_helper_argv(
            "idle-stop",
            &request,
        ))
        .output()
        .unwrap();
    assert!(helper.status.success(), "{helper:?}");
    assert!(
        env.home_root.join("withdrawn").exists(),
        "the stop read the room"
    );
    assert!(rimz::store::idle_stop::read(store.paths()).is_empty());
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        RunStatus::Running,
        "a withdrawn idle stop must leave the staying session run open"
    );
    assert!(process.try_wait().unwrap().is_none(), "it is still running");

    // Re-arm and run without withdrawing: the stop settles the session run at
    // rest (`Completed`) before closing the pane.
    arm();
    run_success(
        traced_rimz(&env, "withdraw-session-complete.log")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(rimz::child_process::agent_helper_argv(
                "idle-stop",
                &request,
            )),
        "idle stop completes session run",
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        RunStatus::Completed,
        "an unwithdrawn idle stop settles the staying session run at rest"
    );
    let _ = process.kill();
    let _ = process.wait();
}

/// An idle stop never cancels a run, even when two open session runs exist for the agent.
#[test]
fn idle_stop_with_two_open_session_runs_cancels_neither() {
    use rimz::harness::idle_stop::IdleStopHelperRequest;
    use rimz::store::run::{RunLifecycle, RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_id = PaneId::from_parts(MuxName::Zellij, TRACE_PANE);
    let mut process = dummy_agent_process();
    let owner = agent_owner("provider-session", &process);
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        (
            "UserPromptSubmit",
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "Stop",
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        append_lifecycle(
            &env,
            "claude",
            event,
            "provider-session",
            signal,
            |observation| {
                observation.pane_id = Some(pane_id.clone());
                observation.runtime_owner = Some(owner.clone());
            },
        );
    }
    let store = env.store();
    let kind = AgentKind::new_unchecked("claude");

    let mut older = RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "older stay".to_owned(),
        env.project_root.clone(),
    );
    older.lifecycle = RunLifecycle::Session;
    older.agent_id = Some("provider-session".into());
    older.status = RunStatus::Running;
    older.started_at = jiff::Timestamp::from_second(1_000).unwrap();
    rimz::harness::run::create(store.paths(), &older).expect("create older session run");

    let mut newer = RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "newer stay".to_owned(),
        env.project_root.clone(),
    );
    newer.lifecycle = RunLifecycle::Session;
    newer.agent_id = Some("provider-session".into());
    newer.status = RunStatus::Running;
    newer.started_at = jiff::Timestamp::from_second(2_000).unwrap();
    rimz::harness::run::create(store.paths(), &newer).expect("create newer session run");

    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut pane = agent_pane(&env, "claude");
    pane.session_name = session.clone();
    let fixture = env.write_pane_fixture(std::slice::from_ref(&pane));
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![pane],
        rimz::utils::time::unix_now_ms(),
        session.clone(),
    );
    rimz::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().pane_frame_path(),
        &frame,
    )
    .unwrap();
    run_success(
        traced_rimz(&env, "two-session-idle-stop.log")
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(["agents", "stop", "@claude", "--when-idle", "0s"]),
        "arm the idle stop",
    );
    let request = IdleStopHelperRequest {
        workspace_id: env.workspace_id.clone(),
        kind: kind.clone(),
        agent_id: "provider-session".into(),
        pane_id: pane_id.clone(),
        label: "@claude".into(),
    };
    run_success(
        traced_rimz(&env, "two-session-idle-stop.log")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env("RIMZ_TEST_PANE_LIST", &fixture)
            .args(rimz::child_process::agent_helper_argv(
                "idle-stop",
                &request,
            )),
        "idle stop with two open session runs",
    );
    assert!(
        rimz::store::idle_stop::read(store.paths()).is_empty(),
        "the stop retires the session's request"
    );
    let newer_after = rimz::harness::run::load(store.paths(), &newer.run_id).unwrap();
    let older_after = rimz::harness::run::load(store.paths(), &older.run_id).unwrap();
    assert_eq!(
        newer_after.status,
        RunStatus::Completed,
        "newer session run settles at rest: {newer_after:?}"
    );
    assert_ne!(
        older_after.status,
        RunStatus::Canceled,
        "an idle stop must never cancel the older open session run: {older_after:?}"
    );
    let _ = process.kill();
    let _ = process.wait();
}

/// An orphan whose run pane stays open is not stamped ended: the repair
/// fails and the next sweep finds it again.
#[test]
fn orphan_repair_records_no_end_while_the_run_pane_stays_open() {
    use rimz::store::run::{RunRecord, RunStatus};
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let kind = AgentKind::new_unchecked("claude");
    let process = dummy_agent_process();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "child",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = Some(agent_owner("child", &process));
            observation.launch.parent_agent_id = Some("gone".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        },
    );
    let store = env.store();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.status = RunStatus::Completed;
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).expect("create run");
    let session = env.resolve_workspace(&env.project_root).session_name;

    // The helper finds the store by workspace id, which needs the committed
    // workspace record a store-writing command leaves.
    run_success(
        env.rimz().args(["events", "emit", "orphan.test"]),
        "events emit",
    );
    let request = rimz::harness::orphan_sweep::OrphanSubagentRequest {
        workspace_id: env.workspace_id.clone(),
        child_kind: kind,
        child_agent_id: "child".into(),
        parent_agent_id: "gone".into(),
    };
    let output = traced_rimz(&env, "orphan-trace.log")
        .env("RIMZ_TEST_SUBAGENT_ORPHAN_GRACE_MS", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        )
        .env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"}]"#,
        )
        .args(rimz::child_process::agent_helper_argv(
            "orphan-subagent",
            &request,
        ))
        .output()
        .expect("orphan repair");

    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    assert_eq!(agents.len(), 1);
    assert!(agents[0].ended_at.is_none(), "{:?}", agents[0].ended_at);
    let failed = env
        .diag_records(&session)
        .into_iter()
        .find_map(|record| match record.event {
            rimz::diag::record::DiagEvent::SubagentOrphanRepairFailed { error, .. } => Some(error),
            _ => None,
        })
        .expect("a repair-failed diagnostic");
    assert!(
        failed.contains("a pane still hosts it: zellij:terminal_3"),
        "{failed}"
    );
    reap_later(process);
}

#[test]
fn orphan_repair_records_one_end_with_and_without_a_run() {
    use rimz::store::run::{RunRecord, RunStatus};

    // The third case's parent row ended while its child still ran: the repair
    // cancels the run for that reason. A missing parent row records none.
    for (with_run, parent_ended) in [(false, false), (true, false), (true, true)] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        if parent_ended {
            for (event, signal) in [
                ("SessionStart", LifecycleSignal::Registered),
                ("SessionEnd", LifecycleSignal::Ended),
            ] {
                append_lifecycle(&env, "claude", event, "gone", signal, |_| {});
            }
        }
        // The child sits in a listed pane with a process of its own, which the stop ends.
        let mut process = dummy_agent_process();
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            "child",
            LifecycleSignal::Registered,
            |observation| {
                observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
                observation.runtime_owner = Some(agent_owner("child", &process));
                observation.launch.parent_agent_id = Some("gone".into());
                observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                observation.launch.launch_depth = Some(1);
            },
        );
        let store = env.store();
        let kind = AgentKind::new_unchecked("claude");
        if with_run {
            let mut run = RunRecord::new(
                env.workspace_id.clone(),
                kind.clone(),
                rimz::agents::PermissionMode::Auto,
                "task".to_owned(),
                env.project_root.clone(),
            );
            run.agent_id = Some("child".into());
            run.status = if parent_ended {
                RunStatus::Running
            } else {
                RunStatus::Completed
            };
            run.subagent = true;
            rimz::harness::run::create(store.paths(), &run).unwrap();
        }
        run_success(
            env.rimz().args(["events", "emit", "orphan.test"]),
            "events emit",
        );
        let session = env.resolve_workspace(&env.project_root).session_name;
        let request = rimz::harness::orphan_sweep::OrphanSubagentRequest {
            workspace_id: env.workspace_id.clone(),
            child_kind: kind,
            child_agent_id: "child".into(),
            parent_agent_id: "gone".into(),
        };
        let output = traced_rimz(&env, "orphan-trace.log")
            .env("RIMZ_TEST_SUBAGENT_ORPHAN_GRACE_MS", "0")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES_FILE",
                list_stop_panes(&env, &[3]),
            )
            .args(rimz::child_process::agent_helper_argv(
                "orphan-subagent",
                &request,
            ))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if with_run {
            let run = &rimz::harness::run::list(store.paths()).unwrap()[0];
            assert_eq!(
                (run.status, run.cancel_reason),
                if parent_ended {
                    (
                        RunStatus::Canceled,
                        Some(rimz::store::run::CancelReason::ParentEnded),
                    )
                } else {
                    (RunStatus::Completed, None)
                }
            );
        }
        let agents = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let child = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == "child")
            .unwrap();
        assert!(child.ended_at.is_some(), "{agents:?}");
        let events = env.read_events();
        let ends = events
            .iter()
            .filter_map(|event| match event.kind() {
                rimz::store::event::EventKind::AgentLifecycle(payload)
                    if payload.observation.signal == LifecycleSignal::Ended
                        && payload.observation.agent_id.as_deref() == Some("child") =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(ends.len(), 1, "{events:?}");
        assert_eq!(
            ends[0].event_name.as_deref(),
            Some(if with_run {
                "rimz.subagent-stopped"
            } else {
                "rimz.subagent-orphan-reaped"
            })
        );
        assert!(env.diag_records(&session).iter().any(|record| matches!(
            record.event,
            rimz::diag::record::DiagEvent::SubagentOrphanReaped { .. }
        )));
        let closed = std::fs::read_to_string(env.project_root.join("orphan-trace.log")).unwrap();
        assert_eq!(closed.matches("\tclose-pane\t").count(), 1, "{closed}");
        assert!(
            process.try_wait().unwrap().is_some(),
            "the stop ended the child's process"
        );
    }
}

/// An orphan whose run is a same-kind namesake's, found by name on an unstamped run: the
/// repair ends the orphan's own card and never the namesake's.
#[test]
fn orphan_repair_never_ends_a_namesake_whose_run_it_found_by_name() {
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "namesake",
        LifecycleSignal::Registered,
        |observation| observation.agent_name = Some("otter".to_owned()),
    );
    let mut process = dummy_agent_process();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "child",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.runtime_owner = Some(agent_owner("child", &process));
            observation.launch.parent_agent_id = Some("gone".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        },
    );
    let store = env.store();
    let kind = AgentKind::new_unchecked("claude");
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        kind.clone(),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some("namesake".into());
    run.agent_name = Some("otter".to_owned());
    run.status = RunStatus::Running;
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let request = rimz::harness::orphan_sweep::OrphanSubagentRequest {
        workspace_id: env.workspace_id.clone(),
        child_kind: kind,
        child_agent_id: "child".into(),
        parent_agent_id: "gone".into(),
    };
    let output = traced_rimz(&env, "orphan-trace.log")
        .env("RIMZ_TEST_SUBAGENT_ORPHAN_GRACE_MS", "0")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES_FILE",
            list_stop_panes(&env, &[3]),
        )
        .args(rimz::child_process::agent_helper_argv(
            "orphan-subagent",
            &request,
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let ended = |id: &str| {
        agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == id)
            .unwrap()
            .ended_at
            .is_some()
    };
    assert!(ended("child"), "{agents:?}");
    assert!(
        !ended("namesake"),
        "the namesake's card stays live: {agents:?}"
    );
    assert!(
        process.try_wait().unwrap().is_some(),
        "the stop ended the orphan's process"
    );
}

#[test]
fn cache_keepalive_rechecks_and_terminalizes_a_miss_with_an_assist() {
    use crate::common::wait::{register_calling_agent, wait_ok};
    use rimz::harness::cache_keepalive::CacheKeepaliveRequest;
    // The capped case's real request sits 220s before a keepalive turn that
    // anchors the ping: under a 4m maximum a ping 1s after that turn would
    // start at 221s and is allowed, and a helper 25s past the anchor (246s)
    // delivers it as the last one.
    // An unreadable listing is blocked too: the one-shot ping ends on the lookup's miss.
    for (blocked, unreadable, capped) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        register_calling_agent(&env);
        wait_ok(
            &env,
            &["config", "set", "harness.prompt_cache_ttl.claude", "61s"],
        );
        wait_ok(&env, &["config", "set", "harness.keep_warm_min_ttl", "off"]);
        if capped {
            wait_ok(
                &env,
                &["config", "set", "harness.cache_keepalive_max", "4m"],
            );
        }
        wait_ok(&env, &["watch", "pr=merged"]);
        let store = env.store();
        let anchor = jiff::Timestamp::now() - Duration::from_secs(if capped { 25 } else { 0 });
        let turn = |offset: i64, prompt: Option<&str>| {
            (
                offset,
                prompt.map(str::to_owned),
                LifecycleSignal::TurnStarted { turn_id: None },
            )
        };
        let ended = |offset: i64| {
            (
                offset,
                None,
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            )
        };
        let turns = if capped {
            vec![
                turn(-220, None),
                ended(-220),
                turn(
                    0,
                    Some(
                        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
                    ),
                ),
                ended(0),
            ]
        } else {
            vec![turn(0, None), ended(0)]
        };
        for (offset, prompt, signal) in turns {
            let mut observation =
                AgentLifecycleObservation::new(Some("provider-session".into()), signal);
            observation.prompt = rimz::agents::SanitizedPrompt::new(prompt.as_deref());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            let mut event = EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "rimz-test",
                "claude",
                "test",
                &observation,
            );
            event.timestamp = anchor + jiff::SignedDuration::from_secs(offset);
            store.append_event(&event).unwrap();
        }
        let session = rimz::workspace::record::read(&store.paths().workspace_record)
            .unwrap()
            .session_name;
        let mut pane = agent_pane(&env, "claude");
        pane.session_name = session.clone();
        let fixture = env.write_pane_fixture(if blocked && !unreadable {
            &[]
        } else {
            std::slice::from_ref(&pane)
        });
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            session.clone(),
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &store.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let mut request = CacheKeepaliveRequest {
            workspace_id: env.workspace_id.clone(),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "provider-session".into(),
            pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
            anchor: anchor - Duration::from_secs(1),
            label: "@planner".into(),
            forced: false,
        };
        let send = |request: &CacheKeepaliveRequest| {
            run_success(
                traced_rimz(&env, "keepalive-trace.log")
                    .env("RIMZ_TEST_PANE_LIST", &fixture)
                    .args(rimz::child_process::agent_helper_argv(
                        "cache-keepalive",
                        request,
                    )),
                "cache keepalive",
            )
        };
        send(&request);
        assert!(
            store.list_messages().unwrap().is_empty(),
            "moved anchor must not send"
        );
        request.anchor = anchor;
        let current = run_success(
            env.rimz()
                .args(["sidebar", "snapshot", "--no-produce", "--json"]),
            "published snapshot",
        );
        let current: rimz::store::snapshot::SidebarSnapshot =
            serde_json::from_slice(&current.stdout).unwrap();
        assert!(
            request
                .target(
                    &current,
                    store.runtime_paths(),
                    &toml::from_str(
                        "keep_warm_min_ttl = 'off'\n[prompt_cache_ttl]\nclaude = \"61s\""
                    )
                    .unwrap(),
                    &Default::default(),
                    jiff::Timestamp::now()
                )
                .is_some(),
            "fixture must be eligible: agents {:?}, panes {:?}",
            current
                .agents
                .iter()
                .map(|agent| (
                    &agent.agent_id,
                    agent.effective_status(current.now),
                    agent.last_request_at(),
                    &agent.pending_waits
                ))
                .collect::<Vec<_>>(),
            current.agent_panes
        );
        if unreadable {
            std::fs::write(&fixture, "not a listing").unwrap();
        }
        send(&request);
        let (mut messages, history) = store.list_messages_and_history().unwrap();
        messages.extend(history);
        let ping = messages
            .iter()
            .find(|message| {
                matches!(
                    message.sender,
                    MessageSender::Harness {
                        notice: HarnessNotice::CacheKeepalive
                    }
                )
            })
            .expect("keepalive record");
        assert_eq!(
            ping.status,
            if blocked {
                MessageStatus::Errored
            } else {
                MessageStatus::Sent
            }
        );
        assert!(ping.text.contains("pr=merged"), "{}", ping.text);
        assert_eq!(
            ping.text.ends_with(
                "\nKeepalive limit 4m reached: this is the last ping until your next turn."
            ),
            capped,
            "{}",
            ping.text
        );
        assert_eq!(ping.gate, DeliveryGate::Done);
        let output = run_success(
            env.rimz().args(["stats", "--assists", "--all", "--json"]),
            "assist stats",
        );
        let stats: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let assist = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["assist"] == "cache_keepalive")
            .expect("keepalive assist");
        assert_eq!(assist["delivered"], !blocked);
        if unreadable {
            let reason = ping.last_error.as_deref().unwrap_or_default();
            assert!(
                reason.starts_with("stuck: receiver pane unreadable: "),
                "{ping:?}"
            );
            assert_eq!(assist["error"], reason, "{assist}");
            assert!(
                !trace_lines(&env.project_root.join("keepalive-trace.log"))
                    .iter()
                    .any(|line| line.contains("\taction\twrite")),
                "nothing typed under an unreadable listing"
            );
        }
        assert_eq!(assist["waits"], 1);
        assert_eq!(assist["capped"], capped);
        if blocked {
            assert!(
                !store
                    .list_pending_messages()
                    .unwrap()
                    .iter()
                    .any(|message| message.message_id == ping.message_id),
                "miss cannot deliver at a later boundary"
            );
        } else {
            assert!(
                trace_lines(&env.project_root.join("keepalive-trace.log"))
                    .iter()
                    .any(|line| is_paste(
                        line,
                        &format!(
                            "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\n{}",
                            ping.text
                        )
                    )),
                "typed header reached the pane"
            );
        }
    }
}

#[test]
fn deliver_helper_settles_before_reading_state() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-settle",
        "feature-settle",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let message_id = queue_add(&env, "@claude", "continue");
    let started = Instant::now();
    run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "600")
            .args(["message", "deliver", "--message-id", &message_id]),
        "settled delivery helper",
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(600),
        "elapsed: {elapsed:?}"
    );
}

#[test]
fn queue_add_for_bound_agent_does_not_enumerate_panes() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-rollup", "feature-rollup", &[]);

    let trace_log = env.project_root.join("zellij-queue-rollup-trace.log");
    run_success(
        traced_rimz(&env, "zellij-queue-rollup-trace.log").args([
            "--mux",
            "zellij",
            "message",
            "@claude",
            "--",
            "cached path",
        ]),
        "message",
    );
    let trace = trace_lines(&trace_log);
    assert!(
        trace.is_empty(),
        "queue success path must not call zellij: {trace:?}"
    );
}

#[test]
fn parent_message_to_ended_child_reports_missing_conversation() {
    assert_ended_child_resume_refusal(false);
}

#[test]
fn parent_message_to_ended_child_refuses_a_login_without_hooks() {
    assert_ended_child_resume_refusal(true);
}

#[cfg(unix)]
#[test]
fn parent_message_to_ended_child_home_cwd_refusal_names_the_child_fix() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "parent",
        LifecycleSignal::Registered,
        |observation| observation.agent_name = Some("parent".to_owned()),
    );
    let transcript = env.project_root.join("child.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "child".into(),
                launch_id: Some("launch_child".into()),
                agent_name: "otter".into(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some("parent".into()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    isolation: Some(rimz::config::Isolation::Host),
                    lane: Some(stamped_lane(&env, &env.home_root, "home")),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Starting,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.home_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "child",
        LifecycleSignal::Ended,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
            observation.launch.isolation = Some(rimz::config::Isolation::Host);
            observation.worktree_path = Some(env.home_root.display().to_string());
            observation.launch.lane = Some(stamped_lane(&env, &env.home_root, "home"));
            observation.transcript_path = Some(transcript.display().to_string());
        },
    );
    let trace = env.project_root.join("home-resume-mux.log");
    let output = traced_rimz(&env, &trace)
        .args(["--mux", "zellij", "message", "@otter#home", "follow up"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("cannot resume @otter"), "{stderr}");
    assert!(stderr.contains("home directory"), "{stderr}");
    assert!(stderr.contains(env.home_root.to_str().unwrap()), "{stderr}");
    assert!(
        stderr.contains("the child cannot move, so launch a new child with `--cwd <DIR>`"),
        "{stderr}"
    );
    assert!(store.list_pending_messages().unwrap().is_empty());
    assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
    let audit = store.runtime_projection(rimz::RuntimeScope::Audit).unwrap();
    let child = audit
        .agents
        .iter()
        .find(|agent| agent.agent_id == "child")
        .unwrap();
    assert!(child.ended_at.is_some(), "{child:?}");
    let calls = trace_lines(&trace);
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("\tnew-pane\t") && !call.contains("\tnew-tab\t")),
        "resume refusal must not launch a pane: {calls:?}"
    );
}

#[test]
fn parent_message_to_stopped_pane_gone_child_reaches_resume_refusal() {
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "parent",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("parent".to_owned());
        },
    );
    // The child's wrapper owns its row, as `attach_own_launch_pane` records it; the stop
    // cancels the run and its one SIGTERM ends the owner.
    let child_process = dummy_agent_process();
    let child_owner = agent_owner("child", &child_process);
    reap_later(child_process);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "child",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
            observation.launch.isolation = Some(rimz::config::Isolation::Host);
            observation.transcript_path =
                Some(env.project_root.join("missing.jsonl").display().to_string());
            observation.runtime_owner = Some(child_owner.clone());
        },
    );
    let store = env.store();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.agent_name = Some("otter".to_owned());
    run.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    run.status = RunStatus::Running;
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let panes = env.write_pane_fixture(&[]);
    let as_parent = || {
        let mut command = traced_rimz(&env, "stopped-child-trace.log");
        command
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "parent")
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]");
        command
    };
    run_success(
        as_parent().args(["subagents", "stop", "otter"]),
        "subagents stop",
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        RunStatus::Canceled
    );

    // Check the consumer first: without the end stamp this succeeds and queues forever.
    let output = as_parent()
        .args(["message", "@otter", "follow up"])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "stdout={}; stderr={}; pending={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        store.list_pending_messages().unwrap()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot resume @otter") && stderr.contains("no recorded conversation"),
        "{stderr}"
    );
    assert!(store.list_pending_messages().unwrap().is_empty());
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    assert!(
        agents
            .iter()
            .find(|agent| agent.agent_id == "child")
            .unwrap()
            .ended_at
            .is_some(),
        "{agents:?}"
    );
    let events = env.read_events();
    let ends = events
        .iter()
        .filter_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentLifecycle(payload)
                if payload
                    .observation
                    .agent_id
                    .as_ref()
                    .is_some_and(|id| id == "child")
                    && payload.observation.signal == LifecycleSignal::Ended =>
            {
                Some(payload)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ends.len(), 1, "{events:?}");
    assert_eq!(ends[0].event_name.as_deref(), Some("rimz.subagent-stopped"));
}

#[test]
fn a_stopped_subagent_waits_with_the_spend_its_transcript_priced() {
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let transcript = env.project_root.join("otter.jsonl");
    let row = json!({
        "timestamp":jiff::Timestamp::now().to_string(), "sessionId":"child", "costUSD":0.75,
        "requestId":"req-otter", "message":{"id":"msg-otter", "model":"claude-sonnet-4-6",
            "usage":{"input_tokens":120,"output_tokens":30}}
    });
    std::fs::write(&transcript, format!("{row}\n")).unwrap();
    let transcript = transcript.display().to_string();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "parent",
        LifecycleSignal::Registered,
        |observation| observation.agent_name = Some("parent".to_owned()),
    );
    // The child's wrapper owns its row, as `attach_own_launch_pane` records it; the stop
    // cancels the run and its one SIGTERM ends the owner.
    let child_process = dummy_agent_process();
    let child_owner = agent_owner("child", &child_process);
    reap_later(child_process);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "child",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
            observation.launch.isolation = Some(rimz::config::Isolation::Host);
            observation.transcript_path = Some(transcript.clone());
            observation.runtime_owner = Some(child_owner.clone());
        },
    );
    let store = env.store();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.agent_name = Some("otter".to_owned());
    run.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    run.transcript_path = Some(transcript);
    run.status = RunStatus::Running;
    run.subagent = true;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let panes = env.write_pane_fixture(&[]);
    let as_parent = || {
        let mut command = traced_rimz(&env, "stopped-spend-trace.log");
        command
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "parent")
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{session} [Created 1s ago]\n"),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]");
        command
    };
    run_success(
        as_parent().args(["subagents", "stop", "otter"]),
        "subagents stop",
    );

    // A canceled child makes the wait exit nonzero, and its report prints the
    // run's cost and no token figures, so the tokens are read off the record.
    let waited = as_parent()
        .args(["subagents", "wait", "otter", "--json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&waited.stdout).unwrap();
    assert_eq!(json["otter"]["status"], "canceled", "{json}");
    assert_eq!(json["otter"]["cost"], 0.75, "{json}");
    let stopped = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (stopped.input_tokens, stopped.output_tokens),
        (Some(120), Some(30))
    );
}

fn assert_ended_child_resume_refusal(unhooked: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    for id in ["parent", "peer"] {
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            id,
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some(id.to_owned());
            },
        );
    }
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "child",
        LifecycleSignal::Ended,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
            observation.launch.isolation = Some(rimz::config::Isolation::Host);
            observation.transcript_path =
                Some(env.project_root.join("missing.jsonl").display().to_string());
        },
    );
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let child = audit
        .agents
        .iter()
        .find(|agent| agent.agent_id == "child")
        .unwrap();
    assert!(child.ended_at.is_some(), "{child:?}");
    if unhooked {
        std::fs::write(env.project_root.join("missing.jsonl"), "{}\n").unwrap();
        std::fs::remove_file(env.agent_config_path("claude")).unwrap();
    }
    for caller in [Some("parent"), Some("peer"), None] {
        let mut command = env.rimz();
        if let Some(caller) = caller {
            command
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(rimz::harness::launch::ENV_AGENT_ID, caller);
        }
        let output = command
            .args(["message", "@otter", "follow up"])
            .output()
            .expect("message");
        assert!(
            !output.status.success(),
            "caller={caller:?}; stdout={}; stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        if caller == Some("parent") {
            assert!(
                stderr.contains(if unhooked {
                    "cannot resume @otter: RimZ hooks are missing for claude account `default`"
                } else {
                    "no recorded conversation"
                }),
                "{stderr}"
            );
            assert!(
                !unhooked || stderr.contains("; run `rimz hooks install claude`"),
                "{stderr}"
            );
        } else {
            assert!(!stderr.contains("cannot resume"), "{stderr}");
        }
        assert!(env.store().list_pending_messages().unwrap().is_empty());
    }
}

#[test]
fn parent_message_to_a_limit_failed_child_without_a_conversation_says_so_before_the_refill() {
    use rimz::store::run::{LimitFailure, LimitFailureCause, RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "parent",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("parent".to_owned());
        },
    );
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "child",
        LifecycleSignal::Ended,
        |observation| {
            observation.agent_name = Some("otter".to_owned());
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
            observation.launch.isolation = Some(rimz::config::Isolation::Host);
            observation.transcript_path =
                Some(env.project_root.join("missing.jsonl").display().to_string());
        },
    );
    let store = env.store();
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".to_owned(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.agent_name = Some("otter".to_owned());
    run.status = RunStatus::Failed;
    run.subagent = true;
    run.limit_failure = Some(LimitFailure {
        cause: LimitFailureCause::RefillKnown,
        refill_at: None,
        label: Some("Usage limit reached".to_owned()),
        refill_stated: false,
    });
    rimz::harness::run::create(store.paths(), &run).unwrap();
    publish_claude_refill(&env, jiff::Timestamp::now() + Duration::from_secs(108 * 60));
    let output = traced_rimz(&env, env.project_root.join("limit-refusal-mux.log"))
        .args(["--mux", "zellij", "message", "@otter", "follow up"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(!stderr.contains("not sent:"), "{stderr}");
    assert!(
        stderr.contains("cannot resume @otter") && stderr.contains("no recorded conversation"),
        "{stderr}"
    );
}

/// Publishes a spent five-hour window on the default Claude account that refills at `reset`.
fn publish_claude_refill(env: &Env, reset: jiff::Timestamp) {
    env.runtime_paths().ensure_dirs().unwrap();
    env.publish_rate_limits(&rimz::agents::account::RateLimitsCache {
        entries: [(
            rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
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

/// Sends `message` to a limit-failed child whose refill is ahead, twice, and checks each
/// attempt is refused alone: exit 1, the one `not sent:` line, nothing queued, no pane opened,
/// and one unresolved-message record carrying that line.
fn assert_limit_refusals(env: &Env, message: &mut std::process::Command, trace: &Path) {
    let store = env.store();
    let bounces_before = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "message.errored")
        .count();
    for attempt in 1..=2 {
        let output = message.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "attempt {attempt}: {stderr}");
        let line = stderr
            .trim_end()
            .strip_prefix("error: ")
            .unwrap_or_else(|| panic!("one error line: {stderr}"));
        let rest = line
            .strip_prefix("not sent: @otter's provider limit refills in ")
            .unwrap_or_else(|| panic!("the refusal names the refill: {stderr}"));
        let wait = rest
            .strip_suffix("; send it again then.")
            .unwrap_or_else(|| panic!("the refusal ends with its instruction: {stderr}"));
        assert!(
            wait.starts_with("1h48m (at ") || wait.starts_with("1h47m (at "),
            "{stderr}"
        );
        assert!(wait.ends_with(')') && !line.contains('\n'), "{stderr}");
        assert!(store.list_pending_messages().unwrap().is_empty());
        let bounces = env
            .read_events()
            .into_iter()
            .filter(|event| event.method == "message.errored")
            .collect::<Vec<_>>();
        assert_eq!(bounces.len(), bounces_before + attempt, "{bounces:?}");
        assert_eq!(
            bounces[bounces_before + attempt - 1].params_value()["reason"],
            line,
            "{bounces:?}"
        );
    }
    let calls = trace_lines(trace);
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("\tnew-pane\t") && !call.contains("\tnew-tab\t")),
        "a refused message must not open a pane: {calls:?}"
    );
}

#[cfg(unix)]
#[test]
fn parent_message_to_resumed_child_waits_for_installed_registration() {
    assert_parent_message_resumes_child(None, None);
}

#[cfg(unix)]
#[test]
fn parent_message_resumes_a_team_role_child_on_its_agent_profile() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::TeamRole);
}

#[cfg(unix)]
#[test]
fn parent_message_recreates_missing_empty_dir_before_resuming_child() {
    assert_parent_message_resumes_child(Some(true), None);
}

#[cfg(unix)]
#[test]
fn parent_message_recreates_empty_dir_and_reapplies_the_recorded_target() {
    assert_parent_follow_up_case(Some(true), None, ResumeFollowUpCase::Fallback);
}

#[cfg(unix)]
#[test]
fn parent_message_refuses_revoked_empty_dir_grant_before_opening() {
    assert_parent_message_resumes_child(Some(false), None);
}

#[cfg(unix)]
#[test]
fn parent_message_resumes_child_in_its_own_trusted_repo() {
    assert_parent_message_resumes_child(None, Some(true));
}

#[cfg(unix)]
#[test]
fn parent_message_resumes_child_in_its_own_trusted_non_git_directory() {
    assert_parent_message_resumes_child(None, Some(false));
}

#[cfg(unix)]
fn assert_parent_message_resumes_child(empty_grant: Option<bool>, foreign_repo: Option<bool>) {
    assert_parent_follow_up_case(empty_grant, foreign_repo, ResumeFollowUpCase::Ordinary);
}

#[cfg(unix)]
#[test]
fn parent_message_child_follow_up_does_not_run_middleware() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::RejectingMiddleware);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResumeFollowUpCase {
    Ordinary,
    RejectingMiddleware,
    Fallback,
    TeamRole,
    Late,
    InFlight,
    RegistrationWindow,
    EndedDuringRetry,
    SplitFailed,
    AfterSelf,
    LimitRefused,
    /// The resumed provider reports no session, stays silent, and exits 1 once its
    /// pane is typed into, as Claude did in each recorded failed resume.
    SilentResumeDiesOnPaste,
    /// The resumed provider reports no session and exits 1 on its own before anything is
    /// typed into its pane.
    SilentResumeDiesAlone,
    /// A `--steer` follow-up whose resumed provider reports its session only after more than
    /// one delivery window.
    StartsLate,
    /// The child's checkout holds a lost language-server row whose lease holder lives.
    LostLanguageServer,
}

impl ResumeFollowUpCase {
    const fn silent_resume(self) -> bool {
        matches!(
            self,
            Self::SilentResumeDiesOnPaste | Self::SilentResumeDiesAlone
        )
    }

    /// The launch profile the child row carries: the silent resumes run a profile whose name
    /// differs from its kind, so the fresh launch their failure names must be the profile's.
    const fn profile(self) -> Option<&'static str> {
        match self {
            Self::TeamRole => Some("reviewer"),
            Self::SilentResumeDiesOnPaste | Self::SilentResumeDiesAlone => Some("implementer"),
            _ => None,
        }
    }

    const fn short_window(self) -> bool {
        self.silent_resume() || matches!(self, Self::StartsLate)
    }

    const fn register_limit(self) -> Duration {
        match self {
            Self::SilentResumeDiesAlone => Duration::from_secs(60),
            _ => SILENT_RESUME_REGISTER_LIMIT,
        }
    }
}

/// How long a silent resume's delivery window lasts in these tests, and so how long the
/// provider-start hold of the unchanged tree waits before it types.
const SILENT_RESUME_WINDOW: Duration = Duration::from_millis(1500);
/// The silent resume's registration deadline, which the send receipt promises.
const SILENT_RESUME_REGISTER_LIMIT: Duration = Duration::from_secs(8);

#[test]
fn parent_message_to_a_resume_that_never_starts_is_never_typed_and_fails_at_the_deadline() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::SilentResumeDiesOnPaste);
}

#[test]
fn parent_message_to_a_resume_that_exits_before_it_starts_fails_at_the_exit() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::SilentResumeDiesAlone);
}

#[test]
fn parent_steer_to_a_late_starting_resume_waits_for_its_session_start() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::StartsLate);
}

#[cfg(unix)]
#[test]
fn parent_message_resume_revives_the_childs_lost_language_server() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::LostLanguageServer);
}

#[test]
fn parent_message_survives_late_child_registration() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::Late);
}

#[test]
fn parent_message_queues_second_follow_up_without_second_pane() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::InFlight);
}

#[test]
fn parent_message_follow_ups_share_one_resume_deadline() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::RegistrationWindow);
}

#[test]
fn parent_message_retry_opens_a_pane_when_the_child_ends_while_it_waits() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::EndedDuringRetry);
}

#[test]
fn parent_message_split_failure_errors_the_queued_follow_up() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::SplitFailed);
}

#[test]
fn parent_message_reports_condition_error_without_a_recipient_miss() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::AfterSelf);
}

#[test]
fn parent_message_to_a_limit_failed_child_is_refused_until_the_refill() {
    assert_parent_follow_up_case(None, None, ResumeFollowUpCase::LimitRefused);
}

fn assert_parent_follow_up_case(
    empty_grant: Option<bool>,
    foreign_repo: Option<bool>,
    case: ResumeFollowUpCase,
) {
    use crate::common::{
        CommandTimeoutExt, exec_args, path_with_front, write_long_lived_agent_shim,
    };
    use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};

    let env = Env::new();
    if foreign_repo.is_some() {
        if crate::common::git::git_missing() {
            return;
        }
        crate::common::git::init_repo(&env.project_root);
    }
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    if case == ResumeFollowUpCase::RejectingMiddleware {
        let mw_dir = env.rimz_home().join("middleware");
        std::fs::create_dir_all(&mw_dir).unwrap();
        std::fs::write(
            mw_dir.join("deny.js"),
            "export default function () { return reject('must not run on child follow-up'); }\n",
        )
        .unwrap();
        std::fs::write(
            env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
        )
        .unwrap();
    }
    if case == ResumeFollowUpCase::TeamRole {
        crate::common::write_definition(
            &env,
            "agents",
            "reviewer",
            "description: Review\nharness: claude\ntools: [Read]\nallowed-tools: [Read]",
            "Review the changes.",
        );
    }
    if case.silent_resume() {
        crate::common::write_definition(
            &env,
            "subagents",
            "implementer",
            "description: Implement\nharness: claude\ntools: [Read]\nallowed-tools: [Read]",
            "Implement the task.",
        );
    }
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let cwd = if empty_grant.is_some() {
        store.paths().empty_agent_dir("otter")
    } else if let Some(git) = foreign_repo {
        let cwd = env.home_root.join("child-directory");
        std::fs::create_dir_all(&cwd).unwrap();
        if git {
            crate::common::git::init_repo(&cwd);
        }
        cwd
    } else {
        env.project_root.clone()
    };
    let checkout = empty_grant.map(|_| env.project_root.display().to_string());
    let channel = foreign_repo.map(|_| "child-directory");
    if empty_grant.is_none() {
        crate::common::trust_claude_project(&env, &cwd);
    }
    if empty_grant == Some(true) {
        std::fs::write(env.home_root.join(".claude.json"), serde_json::to_vec(&serde_json::json!({"projects": {store.paths().empty_dir_root().display().to_string(): {"hasTrustDialogAccepted": true}}})).unwrap()).unwrap();
    }
    let transcript = env.project_root.join("child.jsonl");
    std::fs::write(&transcript, "{}\n").unwrap();
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "parent",
        LifecycleSignal::Registered,
        |o| {
            o.agent_name = Some("parent".into());
            o.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_1"));
        },
    );
    let shim = write_long_lived_agent_shim(&env, "claude");
    std::os::unix::fs::symlink(zellij_trace_shim(), shim.join("zellij")).unwrap();
    let mut parent_pane = agent_pane(&env, "claude");
    parent_pane.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_1");
    let panes = env.write_pane_fixture(&[parent_pane.clone()]);
    let trace = env.project_root.join("resume-trace.log");
    let launched_run = foreign_repo.map(|_| {
        crate::common::room::seed_live_zellij_room(
            store.runtime_paths(),
            &workspace.session_name,
            serde_json::from_value(json!([
                {"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},
                {"id":2,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"}
            ]))
            .unwrap(),
        );
        let launch_trace = env.project_root.join("child-launch.log");
        let presence = env.project_root.join("presence.wasm");
        std::fs::write(&presence, b"test-presence").unwrap();
        let binder =
            crate::common::room::bind_child_panes(&store, &launch_trace, &workspace.session_name);
        let output = traced_rimz(&env, &launch_trace)
            .args([
                "--mux",
                "zellij",
                "subagents",
                "claude",
                "initial task",
                "--cwd",
            ])
            .arg(&cwd)
            .args(["--isolation", "host"])
            .env("PATH", path_with_front(&shim))
            .env("SHELL", crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]))
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":2,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"}]"#)
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "parent")
            .env("ZELLIJ_PANE_ID", "1")
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
            .bounded_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        drop(binder);
        let runs = rimz::harness::run::list(store.paths()).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].worktree_path, cwd);
        runs.into_iter().next().unwrap()
    });
    let (child_name, launch_id) = if let Some(run) = &launched_run {
        let agents = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let child = agents
            .iter()
            .find(|agent| agent.name == run.agent_name)
            .unwrap();
        (
            child.name.clone().unwrap(),
            child.launch_id.clone().unwrap(),
        )
    } else {
        ("otter".into(), AgentSessionId::from("launch_child"))
    };
    if foreign_repo.is_some() {
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            "child",
            LifecycleSignal::Registered,
            |o| {
                o.agent_name = Some(child_name.clone());
                o.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_3"));
                o.worktree_path = Some(cwd.display().to_string());
            },
        );
    }
    store
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "child".into(),
                launch_id: Some(launch_id.clone()),
                agent_name: child_name.clone(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    checkout: checkout.clone(),
                    add_dirs: if case == ResumeFollowUpCase::Fallback {
                        vec![env.project_root.display().to_string()]
                    } else {
                        Vec::new()
                    },
                    untrusted_checkout: case == ResumeFollowUpCase::Fallback,
                    channel: channel.map(str::to_owned),
                    // The launcher decides the lane at the checkout an empty-dir child
                    // was placed for, else at its cwd.
                    lane: Some(
                        rimz::worktree::own_lane(
                            &env.project_root,
                            checkout.as_deref().map_or(cwd.as_path(), Path::new),
                        )
                        .adopt(channel),
                    ),
                    parent_agent_id: Some("parent".into()),
                    parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                    launch_depth: Some(1),
                    isolation: Some(rimz::config::Isolation::Host),
                    profile: case.profile().map(str::to_owned),
                    role: (case == ResumeFollowUpCase::TeamRole).then(|| "reviewer".into()),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Starting,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(cwd.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    append_lifecycle(
        &env,
        "claude",
        "SessionEnd",
        "child",
        LifecycleSignal::Ended,
        |o| {
            o.agent_name = Some(child_name.clone());
            o.worktree_path = Some(cwd.display().to_string());
            o.transcript_path = Some(transcript.display().to_string());
        },
    );
    let mut run = launched_run.unwrap_or_else(|| {
        rimz::store::run::RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "finished task".into(),
            cwd.clone(),
        )
    });
    run.agent_id = Some("child".into());
    run.agent_name = Some(child_name.clone());
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Completed;
    run.joined_at = Some(jiff::Timestamp::now());
    run.last_message = Some("previous answer".into());
    if case == ResumeFollowUpCase::LimitRefused {
        run.status = rimz::store::run::RunStatus::Failed;
        run.limit_failure = Some(rimz::store::run::LimitFailure {
            cause: rimz::store::run::LimitFailureCause::RefillKnown,
            refill_at: None,
            label: Some("Usage limit reached".to_owned()),
            refill_stated: false,
        });
    }
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let previous_answer = rimz::harness::run::publish_response(store.paths(), &run)
        .unwrap()
        .unwrap();
    let target = channel.map_or_else(
        || format!("@{child_name}"),
        |channel| format!("@{child_name}#{channel}"),
    );
    let mut send_command = traced_rimz(&env, &trace);
    // The resume opens the child's pane through the shim, which a staged listing would hide.
    send_command
        .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
        .args(["--mux", "zellij", "message"])
        .args((case == ResumeFollowUpCase::StartsLate).then_some("--steer"))
        .args([target.as_str(), "follow up"])
        .env("PATH", path_with_front(&shim))
        .env(
            "SHELL",
            crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
        )
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "parent")
        .env("ZELLIJ_PANE_ID", "1")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let register_limit = Duration::from_secs(60);
    if case == ResumeFollowUpCase::RegistrationWindow {
        send_command.env(
            "RIMZ_MESSAGE_REGISTER_TIMEOUT_MS",
            register_limit.as_millis().to_string(),
        );
    }
    if case == ResumeFollowUpCase::SplitFailed {
        send_command.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB", "1");
    }
    if case.silent_resume() {
        send_command.env(
            "RIMZ_MESSAGE_REGISTER_TIMEOUT_MS",
            case.register_limit().as_millis().to_string(),
        );
    }
    if case == ResumeFollowUpCase::AfterSelf {
        send_command.args(["--after", &target]);
    }
    if case == ResumeFollowUpCase::LimitRefused {
        publish_claude_refill(
            &env,
            jiff::Timestamp::now() + Duration::from_secs(108 * 60 - 30),
        );
        assert_limit_refusals(&env, &mut send_command, &trace);
        // With the refill behind it, the same message resumes the child as any other.
        publish_claude_refill(&env, jiff::Timestamp::now() - Duration::from_secs(60));
    }
    let lost_lsp = (case == ResumeFollowUpCase::LostLanguageServer)
        .then(|| crate::lsp::lost_row_for_relaunch(&env));
    let sender = send_command.spawn().unwrap();
    if case == ResumeFollowUpCase::AfterSelf {
        let output = sender.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{output:?}");
        assert!(
            stderr.contains(&format!(
                "--after `{target}` names the message recipient; use --on to gate on the recipient's turn"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("cannot resume"), "{stderr}");
        assert!(
            !stderr.to_ascii_lowercase().contains("available agents"),
            "{stderr}"
        );
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(store.list_pending_messages().unwrap().is_empty());
        assert!(store.list_message_history().unwrap().is_empty());
        let errors = env
            .read_events()
            .into_iter()
            .filter(|event| event.method == "message.errored")
            .collect::<Vec<_>>();
        assert!(errors.is_empty(), "no unresolved-message event: {errors:?}");
        let trace = std::fs::read_to_string(&trace).unwrap_or_default();
        assert!(
            !trace.contains("\tnew-tab\t") && !trace.contains("\tnew-pane\t"),
            "{trace}"
        );
        return;
    }
    if case == ResumeFollowUpCase::SplitFailed {
        let output = sender.wait_with_output().unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(store.list_pending_messages().unwrap().is_empty());
        let history = store.list_message_history().unwrap();
        assert_eq!(
            history.len(),
            1,
            "split failure must settle its durable record: {output:?}"
        );
        assert_eq!(history[0].status, MessageStatus::Errored);
        let errors = env
            .read_events()
            .into_iter()
            .filter(|event| event.method == "message.errored")
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1, "no extra unresolved-message event");
        assert_eq!(
            errors[0].params_value()["message_id"],
            history[0].message_id.as_str()
        );
        return;
    }
    if empty_grant == Some(false) {
        let output = sender.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(stderr.contains("trust decision"), "{stderr}");
        let trace = std::fs::read_to_string(&trace).unwrap_or_default();
        assert!(
            !trace.contains("\tnew-tab\t") && !trace.contains("\tnew-pane\t"),
            "{trace}"
        );
        assert!(store.list_pending_messages().unwrap().is_empty());
        return;
    }
    let mut sender = Some(sender);
    let early_output = if matches!(
        case,
        ResumeFollowUpCase::Late
            | ResumeFollowUpCase::InFlight
            | ResumeFollowUpCase::RegistrationWindow
            | ResumeFollowUpCase::EndedDuringRetry
    ) {
        let output = sender.take().unwrap().wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "the bind wait must not reject a kept follow-up: {output:?}"
        );
        let records = store.list_pending_messages().unwrap();
        assert_eq!(records.len(), 1);
        let register_by = records[0]
            .register_by
            .expect("a resume follow-up carries its registration deadline");
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(
            receipt.contains("is resuming")
                && receipt.contains("delivers once its provider starts a session")
                && receipt.contains("fails if"),
            "{receipt}"
        );
        assert!(receipt.contains(&register_by.to_string()), "{receipt}");
        if case != ResumeFollowUpCase::Late {
            let before = std::fs::read_to_string(&trace).unwrap();
            let follow_up = |text: &str| {
                let mut command = traced_rimz(&env, &trace);
                command
                    .args(["--mux", "zellij", "message"])
                    .args(if case == ResumeFollowUpCase::InFlight {
                        &["--steer", "--force"][..]
                    } else {
                        &[]
                    })
                    .args([target.as_str(), text])
                    .env("PATH", path_with_front(&shim))
                    .env(
                        "SHELL",
                        crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
                    )
                    .env("RIMZ_TEST_PANE_LIST", &panes)
                    .env("RIMZ_AGENT_KIND", "claude")
                    .env("RIMZ_AGENT_ID", "parent")
                    .env("ZELLIJ_PANE_ID", "1")
                    .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name);
                if case == ResumeFollowUpCase::RegistrationWindow {
                    command.env(
                        "RIMZ_MESSAGE_REGISTER_TIMEOUT_MS",
                        register_limit.as_millis().to_string(),
                    );
                }
                command
            };
            let mut retry = follow_up("second follow up");
            let ends_again = case == ResumeFollowUpCase::EndedDuringRetry;
            let retry_output = if ends_again {
                retry_after_child_ends_again(&env, &mut retry, &child_name, &cwd);
                None
            } else {
                Some(run_success(&mut retry, "queue second follow-up"))
            };
            let after = std::fs::read_to_string(&trace).unwrap();
            let opens = |log: &str| {
                log.lines()
                    .filter(|line| line.contains("\tnew-tab\t") || line.contains("\tnew-pane\t"))
                    .count()
            };
            assert_eq!(opens(&before), 1);
            if ends_again {
                assert_eq!(
                    opens(&after),
                    2,
                    "a follow-up queued before the child's latest end cannot suppress the retry's pane: {after}"
                );
                return;
            }
            assert_eq!(
                opens(&after),
                1,
                "a pending resume cannot open another pane: {after}"
            );
            let records = store.list_pending_messages().unwrap();
            assert_eq!(
                records
                    .iter()
                    .map(|record| record.text.as_str())
                    .collect::<Vec<_>>(),
                ["follow up", "second follow up"]
            );
            assert!(
                !records[1].force,
                "a forced steer that resumes the child waits for an open prompt"
            );
            if case == ResumeFollowUpCase::RegistrationWindow {
                assert_eq!(
                    records[1].register_by,
                    Some(register_by),
                    "a joining follow-up must share the resume's registration deadline"
                );
                let receipt = String::from_utf8_lossy(&retry_output.as_ref().unwrap().stdout);
                assert!(receipt.contains(&register_by.to_string()), "{receipt}");
                // Lapse the shared deadline without waiting it out. Only `register_by` moves:
                // an earlier `enqueued_at` would predate the child's end and drop the records
                // from the join for another reason.
                let lapsed = jiff::Timestamp::now() - Duration::from_secs(1);
                for mut record in records {
                    assert_eq!(
                        record.register_by,
                        Some(register_by),
                        "every pending follow-up carries the shared deadline"
                    );
                    record.register_by = Some(lapsed);
                    store.queue_message(&record, "rimz-test").unwrap();
                }
                run_success(&mut follow_up("third follow up"), "start a new resume");
                let after = std::fs::read_to_string(&trace).unwrap();
                assert_eq!(
                    opens(&after),
                    2,
                    "a lapsed resume must not hold the next follow-up: {after}"
                );
                let records = store.list_pending_messages().unwrap();
                assert_eq!(records.len(), 3);
                assert_eq!(records[2].text, "third follow up");
                assert_eq!(
                    records[2].register_by,
                    Some(records[2].enqueued_at + register_limit)
                );
            }
            return;
        }
        Some(output)
    } else {
        None
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = std::fs::read_to_string(&trace).unwrap_or_default();
        if log.contains("\tnew-tab\t") || log.contains("\tnew-pane\t") {
            break;
        }
        assert!(
            sender.as_mut().unwrap().try_wait().unwrap().is_none(),
            "sender exited before opening: {:?}",
            sender.take().unwrap().wait_with_output().unwrap()
        );
        assert!(
            Instant::now() < deadline,
            "resume did not open a pane: {log}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some((directory, previous)) = &lost_lsp {
        crate::lsp::assert_relaunch_revived(&env, directory, previous);
        let mut sender = sender.take().unwrap();
        sender.kill().unwrap();
        sender.wait().unwrap();
        return;
    }
    // The trace mux records opens rather than executing them; start the same exec wrapper in the
    // requested child pane.
    assert!(
        cwd.is_dir(),
        "child resume must recreate its recorded empty directory before opening a pane"
    );
    if case == ResumeFollowUpCase::Fallback {
        let log = std::fs::read_to_string(&trace).unwrap();
        let args = log
            .lines()
            .find(|line| line.contains("\tnew-tab\t"))
            .unwrap()
            .split('\t')
            .collect::<Vec<_>>();
        let path = args
            .windows(2)
            .find(|pair| pair[0] == "--layout")
            .unwrap_or_else(|| panic!("no resumed layout: {log}"))[1];
        let layout = std::fs::read_to_string(path).unwrap();
        let layout: kdl::KdlDocument = layout.parse().unwrap();
        let mut documents = vec![&layout];
        let mut payload = None;
        while let Some(document) = documents.pop() {
            for node in document.nodes() {
                if let Some(children) = node.children() {
                    if let Some(args) = children.get("args") {
                        let argv = args
                            .entries()
                            .iter()
                            .filter_map(|entry| entry.value().as_string())
                            .collect::<Vec<_>>();
                        if let Some(pair) = argv.windows(2).find(|pair| pair[0] == "--request-file")
                        {
                            payload = Some(std::fs::read_to_string(pair[1]).unwrap());
                        }
                    }
                    documents.push(children);
                }
            }
        }
        let payload = payload.expect("resumed pane carries the exec request");
        let decoded = rimz::harness::launch::decode_exec_request("claude", None, &payload).unwrap();
        assert_eq!(
            decoded.identity.params.add_dirs,
            [env.project_root.display().to_string()]
        );
        assert!(decoded.identity.params.untrusted_checkout);
        let output = env
            .rimz()
            .args(["agents", "explain", "@otter", "--json"])
            .env(
                "SHELL",
                crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
            )
            .env("PATH", path_with_front(&shim))
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            plan["prompt"]["reminder"]
                .as_str()
                .unwrap()
                .contains("- target:")
        );
    }
    env.write_pane_fixture(&[parent_pane, agent_pane(&env, "claude")]);
    let records = store.list_messages().unwrap();
    let message = records
        .iter()
        .find(|record| record.text == "follow up")
        .unwrap();
    assert_eq!(message.status, MessageStatus::Queued);
    let mut request = ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        action: ExecAction::Resume {
            session_id: "child".into(),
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
        follow_up_message: Some(message.message_id.clone()),
        reminder_section: None,
        identity: ExecIdentity::default(),
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    };
    request.identity.name = Some(child_name.clone());
    request.identity.name_explicit = true;
    request.identity.launch_id = Some(launch_id.to_string());
    request.identity.params = LaunchParams {
        checkout,
        add_dirs: if case == ResumeFollowUpCase::Fallback {
            vec![env.project_root.display().to_string()]
        } else {
            Vec::new()
        },
        untrusted_checkout: case == ResumeFollowUpCase::Fallback,
        channel: channel.map(str::to_owned),
        parent_agent_id: Some("parent".into()),
        parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
        launch_depth: Some(1),
        isolation: Some(rimz::config::Isolation::Host),
        profile: case
            .profile()
            .filter(|_| case.silent_resume())
            .map(str::to_owned),
        ..LaunchParams::default()
    };
    let mut wrapper = traced_rimz(&env, &trace)
        .current_dir(&cwd)
        .envs(rimz::room::pane_identity_env(
            &workspace,
            if foreign_repo.is_some() {
                &cwd
            } else {
                &env.project_root
            },
            channel,
        ))
        .args(exec_args(&env, &request))
        .args(["--mux", "zellij"])
        .env("SHELL", "/definitely/not/a/shell")
        .env(
            "PATH",
            path_with_front(&if case.silent_resume() {
                silent_resume_shim(&env, &trace, case)
            } else {
                shim.clone()
            }),
        )
        .env("ZELLIJ_PANE_ID", "3")
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        .envs(case.short_window().then(|| {
            (
                "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                SILENT_RESUME_WINDOW.as_millis().to_string(),
            )
        }))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let output = early_output.or_else(|| Some(sender.take().unwrap().wait_with_output().unwrap()));
    if let Some(output) = &output {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("is resuming"));
    }
    let zellij = zellij_trace_shim();
    // Provider PID publication follows the wrapper's resume stamp and pane binding.
    let deadline = Instant::now() + Duration::from_secs(60);
    let provider_pid = loop {
        let record = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        if let Some(pid) = record.provider_pid {
            break pid.to_string();
        }
        assert!(
            Instant::now() < deadline,
            "wrapper never recorded the resumed provider PID: {record:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let shown = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", "show", message.message_id.as_str()]),
        "show resumed queue",
    );
    assert!(
        String::from_utf8_lossy(&shown.stdout)
            .contains("'s resumed provider to start a session; fails if none has started by"),
        "{}",
        String::from_utf8_lossy(&shown.stdout)
    );
    let hook_env = [
        ("ZELLIJ_PANE_ID", "3"),
        ("RIMZ_AGENT_PID", provider_pid.as_str()),
        ("RIMZ_RUN_ID", run.run_id.as_str()),
        ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ("RIMZ_TEST_PANE_LIST", panes.to_str().unwrap()),
        ("RIMZ_ZELLIJ_BIN", zellij.to_str().unwrap()),
        ("RIMZ_TEST_ZELLIJ_LOG", trace.to_str().unwrap()),
    ];
    if case.silent_resume() {
        // A second message on the card waits behind the follow-up with no deadline of its own.
        let mut second = message.clone();
        second.message_id = MessageId::new();
        second.text = "second follow up".into();
        second.register_by = None;
        store.queue_message(&second, "rimz-test").unwrap();
        let mut tracked_ids = vec![message.message_id.clone(), second.message_id.clone()];
        if case == ResumeFollowUpCase::SilentResumeDiesOnPaste {
            // Wait past the timed provider-start window, then queue a compaction command: it
            // outranks the follow-up and must still wait for the resumed provider's start.
            std::thread::sleep(SILENT_RESUME_WINDOW + Duration::from_millis(200));
            run_success(
                traced_rimz(&env, &trace)
                    .env("RIMZ_TEST_PANE_LIST", &panes)
                    .env(
                        "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                        SILENT_RESUME_WINDOW.as_millis().to_string(),
                    )
                    .args(["agents", "compact", &format!("@{child_name}")]),
                "compact silent resume past timed window",
            );
            let (live, history) = store.list_messages_and_history().unwrap();
            tracked_ids.push(
                live.into_iter()
                    .chain(history)
                    .find(|record| record.body == MessageBody::Command)
                    .expect("compaction command record")
                    .message_id,
            );
        }
        assert_silent_resume_outcome(
            &env,
            &trace,
            &panes,
            &tracked_ids,
            &child_name,
            case,
            wrapper,
        );
        return;
    }
    let mut starts_late_command_id = None;
    if case == ResumeFollowUpCase::StartsLate {
        // Wait past one delivery window while the provider stays silent, queue a compaction
        // command, and sweep past a second delivery window: neither may be typed before start.
        std::thread::sleep(SILENT_RESUME_WINDOW + Duration::from_millis(200));
        run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env(
                    "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                    SILENT_RESUME_WINDOW.as_millis().to_string(),
                )
                .args(["agents", "compact", &format!("@{child_name}")]),
            "compact late-starting resume past timed window",
        );
        let (live, history) = store.list_messages_and_history().unwrap();
        starts_late_command_id = Some(
            live.into_iter()
                .chain(history)
                .find(|record| record.body == MessageBody::Command)
                .expect("compaction command record")
                .message_id,
        );
        let until = Instant::now() + SILENT_RESUME_WINDOW + Duration::from_millis(500);
        while Instant::now() < until {
            let _ = traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env(
                    "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                    SILENT_RESUME_WINDOW.as_millis().to_string(),
                )
                .args(["message", "sweep"])
                .output()
                .unwrap();
            std::thread::sleep(Duration::from_millis(250));
        }
        let typed = trace_lines(&trace)
            .into_iter()
            .filter(|line| line.contains(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t")))
            .collect::<Vec<_>>();
        assert!(
            typed.is_empty(),
            "a follow-up and compaction command must wait for the resumed provider's own session start: {typed:?}"
        );
    }
    let registered = env.run_installed_hook_in_pane("claude", &json!({"hook_event_name":"SessionStart", "session_id":"child", "source":"resume", "cwd":cwd}).to_string(), &hook_env);
    assert!(registered.status.success());
    if let Some(command_id) = starts_late_command_id {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let record = store
                .list_messages()
                .unwrap()
                .into_iter()
                .find(|record| record.message_id == command_id)
                .unwrap();
            if record.status == MessageStatus::Sent
                && trace_lines(&trace).iter().any(|line| is_enter_key(line))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "detached registration delivery did not send compaction command: {record:?}; show={:?}",
                traced_rimz(&env, &trace)
                    .env("RIMZ_TEST_PANE_LIST", &panes)
                    .args(["message", "show", command_id.as_str()])
                    .output()
                    .unwrap(),
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            trace_lines(&trace)
                .iter()
                .any(|line| line.contains(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t"))),
            "compaction command must be written once the resumed provider reports"
        );
        let pre = env.run_installed_hook_in_pane(
            "claude",
            &json!({"hook_event_name": "PreCompact", "session_id": "child", "cwd": cwd})
                .to_string(),
            &hook_env,
        );
        assert!(pre.status.success());
        std::fs::write(&trace, "").unwrap();
        let post = env.run_installed_hook_in_pane(
            "claude",
            &json!({"hook_event_name": "PostCompact", "session_id": "child", "trigger": "manual", "cwd": cwd}).to_string(),
            &hook_env,
        );
        assert!(post.status.success());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let record = store
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|record| record.message_id == message.message_id)
            .unwrap();
        if record.status == MessageStatus::Sent
            && trace_lines(&trace).iter().any(|line| is_enter_key(line))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detached registration delivery did not send: {record:?}; show={:?}; hook={registered:?}; agents={:?}",
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .args(["message", "show", message.message_id.as_str()])
                .output()
                .unwrap(),
            store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .unwrap()
                .agents,
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let submitted = if foreign_repo.is_some() {
        "Type: AGENT_MESSAGE\nFrom: @claude#root\nContent:\nfollow up"
    } else {
        "Type: AGENT_MESSAGE\nFrom: @claude\nContent:\nfollow up"
    };
    assert_text_then_enter(&trace, submitted);
    let started = env.run_installed_hook_in_pane(
        "claude",
        &json!({"hook_event_name":"UserPromptSubmit", "session_id":"child", "prompt":submitted})
            .to_string(),
        &hook_env,
    );
    assert!(started.status.success());
    assert!(
        store
            .list_message_history()
            .unwrap()
            .iter()
            .any(|record| record.message_id == message.message_id
                && record.status == MessageStatus::Delivered)
    );
    let reopened = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(reopened.follow_ups, 1);
    assert_eq!(
        std::fs::read_to_string(previous_answer).unwrap(),
        "previous answer\n"
    );
    wrapper.kill().unwrap();
    wrapper.wait().unwrap();
}

/// A resumed `claude` stand-in that answers `--version`, reports no session, and exits 1:
/// once anything is pasted into its pane, read from the trace the pane writes go to, or for
/// `SilentResumeDiesAlone` once the test writes [`silent_resume_exit_marker`].
#[cfg(unix)]
fn silent_resume_shim(env: &Env, trace: &Path, case: ResumeFollowUpCase) -> PathBuf {
    let dir = env.home_root.join("silent-resume-bin");
    let exit_when = if case == ResumeFollowUpCase::SilentResumeDiesAlone {
        format!("[ -e '{}' ]", silent_resume_exit_marker(env).display())
    } else {
        format!("grep -q -F -e \"$pat\" '{}' 2>/dev/null", trace.display())
    };
    crate::common::write_path_shim(
        &dir,
        "claude",
        &format!(
            "[ \"$1\" = --version ] && exit 1\npat=$(printf '\\taction\\twrite\\t--pane-id\\t{TRACE_PANE}\\t')\nwhile :; do\n  {exit_when} && exit 1\n  sleep 0.05\ndone",
        ),
    );
    dir
}

#[cfg(unix)]
fn silent_resume_exit_marker(env: &Env) -> PathBuf {
    env.home_root.join("silent-resume-exit")
}

/// Sweep a silent resume's follow-up until it settles, the way the room's host sweep would,
/// then assert that it was never typed into the pane, that it failed with a reason that names
/// what happened and a fresh launch, that the parent was told so, and that the supervisor let
/// the pane go.
#[cfg(unix)]
fn assert_silent_resume_outcome(
    env: &Env,
    trace: &Path,
    panes: &Path,
    message_ids: &[MessageId],
    child_name: &str,
    case: ResumeFollowUpCase,
    mut wrapper: std::process::Child,
) {
    if case == ResumeFollowUpCase::SilentResumeDiesAlone {
        std::fs::write(silent_resume_exit_marker(env), "").unwrap();
    }
    let read = |message_id: &MessageId| {
        let (live, history) = env.store().list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .find(|record| &record.message_id == message_id)
            .unwrap()
    };
    let deadline = Instant::now() + case.register_limit() + Duration::from_secs(20);
    let settled = loop {
        let records: Vec<MessageRecord> = message_ids.iter().map(read).collect();
        if records.iter().all(|record| record.status.is_terminal()) || Instant::now() >= deadline {
            break records;
        }
        let _ = traced_rimz(env, trace)
            .env("RIMZ_TEST_PANE_LIST", panes)
            .env(
                "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                SILENT_RESUME_WINDOW.as_millis().to_string(),
            )
            .args(["message", "sweep"])
            .output()
            .unwrap();
        std::thread::sleep(Duration::from_millis(250));
    };
    let shown = traced_rimz(env, trace)
        .env("RIMZ_TEST_PANE_LIST", panes)
        .args(["message", "show", message_ids[0].as_str()])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    let typed = trace_lines(trace)
        .into_iter()
        .filter(|line| line.contains(&format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t")))
        .collect::<Vec<_>>();
    let wrapper_exit = {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = wrapper.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= until {
                let _ = wrapper.kill();
                let _ = wrapper.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let events = env
        .read_events()
        .into_iter()
        .map(|e| format!("{} {} {}", e.timestamp, e.method, e.params_value()))
        .collect::<Vec<_>>()
        .join("\n");
    let context = format!(
        "events:\n{events}\nrecords: {settled:?}\nwrapper exit: {wrapper_exit:?}\ntyped: {typed:?}\nmessage show:\n{shown}"
    );
    assert!(
        typed.is_empty(),
        "nothing may be typed into a resumed provider that never started:\n{context}"
    );
    let (status, what) = if case == ResumeFollowUpCase::SilentResumeDiesAlone {
        (
            MessageStatus::Archived,
            "exited with code 1 before it took the follow-up".to_owned(),
        )
    } else {
        (
            MessageStatus::Expired,
            format!(
                "did not start a session by {}",
                settled[0].register_by.unwrap()
            ),
        )
    };
    let notices = env.store().list_messages().unwrap();
    for record in &settled {
        let receiver = record
            .address
            .as_deref()
            .map_or_else(|| format!("@{child_name}"), str::to_owned);
        let reason = format!(
            "{receiver}'s resumed claude {what}; launch a fresh child with rimz subagents <profile> <task>"
        );
        assert_eq!(record.status, status, "{context}");
        assert_eq!(
            record.last_error.as_deref(),
            Some(reason.as_str()),
            "{context}"
        );
        if matches!(record.sender, MessageSender::Agent { .. }) {
            assert!(
                notices
                    .iter()
                    .any(|notice| notice.agent_id.as_str() == "parent"
                        && notice.text.contains(&record.message_id.shown())
                        && notice.text.contains(&format!("Reason: {reason}\n"))),
                "the parent must be told why {} failed:\n{context}",
                record.message_id
            );
        }
    }
    assert!(
        wrapper_exit.is_some(),
        "the supervisor must release the held pane:\n{context}"
    );
}

#[test]
fn message_add_does_not_resolve_reaped_dead_owner_agent() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-audit-reviewer",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("quiet-reviewer".to_owned());
            observation.launch.role = Some("reviewer".to_owned());
            observation.worktree_branch = Some("audit-work".to_owned());
            observation.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "sess-audit-reviewer",
                u32::MAX,
                Some("dead-process".to_owned()),
            ));
        },
    );
    assert!(
        env.store()
            .snapshot_cached()
            .expect("runtime snapshot")
            .agents
            .is_empty(),
        "runtime projection should expel the dead-owner agent"
    );
    assert!(
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("audit projection")
            .agents
            .iter()
            .any(|agent| { agent.agent_id == "sess-audit-reviewer" && agent.ended_at.is_some() }),
        "write-path reap should retain an ended audit row before address fallback"
    );

    let out = env
        .rimz()
        .args(["message", "@reviewer", "--", "handoff"])
        .output()
        .expect("message");
    assert!(
        !out.status.success(),
        "dead-owner ghost should not queue through audit fallback\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert!(pending.is_empty());
}

#[test]
fn deliver_leaves_ineligible_message_unclaimed() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-deliver", "feature-d", &[]);

    let message_id = queue_add(&env, "@claude", "next task");

    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-deliver",
            "worktree_branch": "feature-d",
        }),
        &[],
    );

    run_success(
        env.rimz().env("RIMZ_MESSAGE_SETTLE_MS", "0").args([
            "message",
            "deliver",
            "--message-id",
            &message_id,
        ]),
        "message deliver",
    );

    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].status, MessageStatus::Queued);
    assert_eq!(pending[0].attempts, 0, "no-pane miss must not claim");
    assert!(pending[0].last_attempt_at.is_none());
}

#[test]
fn message_steer_queued_record_respects_waiting_force_and_overrides_gate() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-steer-queued", "steer-queued", pane_env);
    let message_id = queue_add(&env, "@claude", "push now");
    push_pending_agent_ask(&env, "sess-steer-queued");
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-steer-queued-trace.log");

    let blocked = traced_rimz(&env, "zellij-steer-queued-trace.log")
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .args(["message", "steer", &message_id])
        .output()
        .expect("message steer");
    assert!(!blocked.status.success());
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(stderr.contains("is waiting on your input") && stderr.contains("--force"));
    let queued = message_by_id(&env, &MessageId::parse(&message_id).expect("message id"));
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);
    assert!(trace_lines(&trace_log).is_empty());

    let steered = run_success(
        traced_rimz(&env, "zellij-steer-queued-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "steer", &message_id, "--force"]),
        "forced message steer",
    );
    let stdout = String::from_utf8_lossy(&steered.stdout);
    assert!(stdout.contains(&format!(
        "sent to {} ({})",
        named(&env, "sess-steer-queued", "@claude"),
        short_id(&message_id)
    )));
    assert_text_then_keys(&trace_log, &user_message("push now"), &["24", "19"]);
    assert_eq!(
        message_by_id(&env, &MessageId::parse(&message_id).expect("message id")).status,
        MessageStatus::Sent
    );
}

#[test]
fn turn_ended_reserved_pane_names_the_provider_error() {
    const REASON: &str = concat!(
        "ended its turn on a provider error, but a background approval may still be open in ",
        "its pane; check the pane or pass --force"
    );
    const LABEL: &str = "@claude#steer-ended";
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-steer-ended", "steer-ended", pane_env);
    let message_id = queue_add(&env, "@claude", "push now");
    push_pending_agent_ask(&env, "sess-steer-ended");
    seed_turn_error(
        &env,
        "sess-steer-ended",
        TurnErrorClass::PausedOverloaded,
        true,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-steer-ended-trace.log");

    let queued = traced_rimz(&env, "zellij-steer-ended-trace.log")
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .args(["message", "steer", &message_id])
        .output()
        .expect("message steer");
    assert!(!queued.status.success());
    let stderr = String::from_utf8_lossy(&queued.stderr);
    assert!(
        stderr.contains(&format!("@claude ({}) {REASON}", short_id(&message_id))),
        "{stderr}"
    );
    assert!(!stderr.contains("waiting on your input"), "{stderr}");

    let fresh = traced_rimz(&env, "zellij-steer-ended-trace.log")
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .args(["message", "--steer", "@claude", "--", "nudge"])
        .output()
        .expect("fresh steer");
    assert!(!fresh.status.success());
    let stderr = String::from_utf8_lossy(&fresh.stderr);
    assert!(stderr.contains(REASON), "{stderr}");
    assert!(!stderr.contains("waiting on your input"), "{stderr}");

    let parked = run_success(
        traced_rimz(&env, "zellij-steer-ended-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "later"]),
        "boundary send",
    );
    let receipt = String::from_utf8_lossy(&parked.stdout);
    let parked_id = receipt
        .split(['(', ')'])
        .find(|part| part.starts_with("msg_"))
        .expect("receipt names the message id");
    assert!(
        receipt.contains(&format!(
            "queued for {named} ({parked_id}) — {named} ended its turn on a provider error; its \
             pane is held until its next activity in case a background approval is still open\n  \
             check it: rimz pane capture {LABEL}      send now: rimz message steer {parked_id} \
             --force",
            named = named(&env, "sess-steer-ended", LABEL),
        )),
        "{receipt}"
    );
    assert!(!receipt.contains("asks show"), "{receipt}");

    let shown = run_success(
        env.rimz().args(["message", "show", &message_id]),
        "message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown
            .lines()
            .any(|line| line.trim() == "ask:      held after a provider error"),
        "{shown}"
    );
    assert!(!shown.contains("waiting in pane"), "{shown}");
    assert!(!shown.contains("asks show"), "{shown}");
    assert!(trace_lines(&trace_log).iter().all(|line| is_mux_read(line)));
    assert_eq!(
        message_by_id(&env, &MessageId::parse(&message_id).expect("message id")).status,
        MessageStatus::Queued
    );
}

#[test]
fn a_refused_model_holds_every_message_kind_until_its_record_clears() {
    const SENTENCE: &str = "Claude Fable 5.2 is not available on your plan. Switch models with /model to keep working.";
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_resting_agent(&env, "sess-refused", "refused", pane_env);
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.model_id = Some("claude-fable-5-2".to_owned());
    rimz::store::agent_context::write_record(
        &env.runtime_paths(),
        &rimz::agents::context::record::AgentContextRecord::new("claude", "sess-refused", context),
    )
    .expect("seed context");
    crate::common::wait::publish_claude_5h_resetting_at(
        &env,
        40,
        jiff::Timestamp::now() + jiff::SignedDuration::from_hours(3),
    );
    let record_path = rimz::agents::RateLimitsCache::shared_path(&env.runtime_paths())
        .with_file_name("model_refusals.v1.json");
    let refused_at = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(1);
    std::fs::write(
        &record_path,
        json!({"logins": {"claude@default": {"fable 5.2": {
            "refused_at": refused_at,
            "label": SENTENCE,
        }}}})
        .to_string(),
    )
    .expect("seed refusal record");
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-refused-trace.log");
    let send = |args: &[&str]| {
        let out = run_success(
            traced_rimz(&env, "zellij-refused-trace.log")
                .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
                .arg("message")
                .args(args),
            "held send",
        );
        let receipt = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            receipt.contains(
                "the provider refuses Fable 5.2 on claude@default: \"Claude Fable 5.2 is not \
                 available on your plan. Switch models with /model to keep working.\"; it goes in \
                 once the agent's model changes or a turn on that model and account succeeds"
            ),
            "{args:?}: {receipt}"
        );
        let shown = receipt
            .split(['(', ')'])
            .find(|part| part.starts_with("msg_"))
            .expect("receipt names the message id")
            .to_owned();
        stored_message_id(&env, &shown)
    };
    let held = [
        send(&["@claude", "--", "done gate"]),
        send(&["--on", "any", "@claude", "--", "any gate"]),
        send(&["--steer", "@claude", "--", "steered"]),
        send(&["--interrupt", "@claude", "--", "interrupted"]),
        send(&["--steer", "--force", "@claude", "--", "forced"]),
    ];
    assert!(
        trace_lines(&trace_log).iter().all(|line| is_mux_read(line)),
        "nothing is typed into a refused agent"
    );
    for id in &held {
        let id = MessageId::parse(id).expect("message id");
        assert_eq!(message_by_id(&env, &id).status, MessageStatus::Queued);
    }
    let shown = run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "show", &held[0]]),
        "message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("the provider refuses Fable 5.2"), "{shown}");

    std::fs::remove_file(&record_path).expect("clear the record");
    run_success(
        traced_rimz(&env, "zellij-refused-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep after the record clears",
    );
    assert!(
        trace_lines(&trace_log)
            .iter()
            .any(|line| line.contains("\taction\twrite\t--pane-id\t")),
        "the held head goes in once the record clears"
    );
}

/// A refusal a sibling's read confirms while a send waits to write holds that send: the hold is
/// read again under the pane lock, after the waits, not taken from the read made before them.
#[test]
fn a_refusal_recorded_during_the_write_wait_holds_the_send() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_resting_agent(&env, "sess-late-refusal", "late-refusal", pane_env);
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.model_id = Some("claude-fable-5-2".to_owned());
    rimz::store::agent_context::write_record(
        &env.runtime_paths(),
        &rimz::agents::context::record::AgentContextRecord::new(
            "claude",
            "sess-late-refusal",
            context,
        ),
    )
    .expect("seed context");
    crate::common::wait::publish_claude_5h_resetting_at(
        &env,
        40,
        jiff::Timestamp::now() + jiff::SignedDuration::from_hours(3),
    );
    run_success(
        env.rimz()
            .args(["config", "set", "harness.smart_compact", "off"]),
        "send without a seat line",
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("late-refusal.log");
    let before = DeliveryRendezvous::new(&env, "late-refusal-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "@claude", "--", "after the refusal"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    let record_path = rimz::agents::RateLimitsCache::shared_path(&env.runtime_paths())
        .with_file_name("model_refusals.v1.json");
    std::fs::write(
        &record_path,
        json!({"logins": {"claude@default": {"fable 5.2": {
            "refused_at": jiff::Timestamp::now(),
            "label": "Claude Fable 5.2 is not available on your plan.",
        }}}})
        .to_string(),
    )
    .expect("seed refusal record");
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("the provider refuses Fable 5.2 on claude@default"),
        "{output:?}"
    );
    let lines = trace_lines(&trace);
    assert!(
        lines.iter().all(|line| is_mux_read(line)),
        "nothing is typed into an agent refused during the wait: {lines:?}"
    );
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].status, MessageStatus::Queued);
}

#[test]
fn steer_queues_when_durable_agent_has_no_live_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-steer-audit",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("steady-reviewer".to_owned());
            observation.launch.role = Some("reviewer".to_owned());
            observation.worktree_branch = Some("audit-steer".to_owned());
        },
    );

    let out = run_success(
        env.rimz()
            .args(["message", "--steer", "@reviewer", "--", "please review"]),
        "steer durable fallback",
    );
    let message_id = queued_id_from_stdout(&env, &out.stdout);
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message_id.as_str(), message_id);
    assert_eq!(pending[0].agent_id.as_str(), "sess-steer-audit");
}

/// The submit keys stay discrete key events after the bracketed paste.
#[test]
fn steer_submit_keys_are_discrete_writes() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-steer-enter",
        "feature-se",
        &[("ZELLIJ_PANE_ID", "3")],
    );

    let trace_log = env.project_root.join("zellij-steer-trace.log");
    run_success(
        traced_rimz(&env, "zellij-steer-trace.log")
            .args(["message", "--steer", "@claude", "--", "y"]),
        "steer",
    );

    assert_text_then_keys(&trace_log, &user_message("y"), send_now_keys("claude"));
    let session = env.resolve_workspace(&env.project_root).session_name;
    let lines = trace_lines(&trace_log);
    assert!(
        lines
            .iter()
            .filter(|line| line.contains("\taction\twrite\t"))
            .all(|line| line.contains(&format!("\t--session\t{session}\taction\twrite\t"))),
        "the paste and the submit key name the room's session {session}; trace: {lines:?}"
    );
}

#[test]
fn agent_broadcast_sends_to_peers_without_itself() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let [caller, peer] = LiveAgentFixture::pair_in_channel(&env, "agent-gather");
    caller.stamp_launch_identity(&env, "launch-agent-gather", "planner");

    let out = traced_rimz(&env, "zellij-agent-broadcast-trace.log")
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch-agent-gather")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "planner")
        .args(["message", "@all", "status?"])
        .output()
        .expect("run agent fanout send");
    assert!(out.status.success(), "agent fanout send failed: {out:?}");
    let store = env.store();
    let (live, history) = store.list_messages_and_history().unwrap();
    let records = live.into_iter().chain(history).collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "one record per peer: {records:?}");
    assert_eq!(
        records[0].agent_id.as_str(),
        peer.session_id,
        "the caller never receives a message leg"
    );
}

#[test]
fn sweep_delivers_any_but_not_done_on_a_spent_provider_pause() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let agent = LiveAgentFixture::single(&env, "sweep-spent-pause");
    agent.start(&env, "work");
    seed_turn_error(
        &env,
        &agent.session_id,
        TurnErrorClass::PausedRateLimit,
        false,
    );
    let login = rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"));
    env.publish_rate_limits(&rimz::agents::RateLimitsCache {
        entries: [(
            login.into(),
            rimz::agents::RateLimitCacheEntry {
                limits: AgentRateLimits {
                    windows: vec![RateLimitWindow {
                        used_percentage: Some(100),
                        resets_at: Some(jiff::Timestamp::now() - Duration::from_secs(1)),
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    });
    let store = env.store();
    let snapshot = store.snapshot().expect("snapshot");
    let receiver = snapshot
        .agents
        .iter()
        .find(|row| row.agent_id.as_str() == agent.session_id)
        .expect("paused receiver");
    let messages = [
        (DeliveryGate::Any, "retry now"),
        (DeliveryGate::Any, "and check the result"),
        (DeliveryGate::Done, "only after success"),
    ]
    .map(|(gate, text)| {
        let message = MessageRecord::new(env.workspace_id.clone(), receiver, text.to_owned(), gate);
        store.queue_message(&message, "rimz-test").expect("queue");
        message
    });
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    run_success(
        traced_rimz(&env, "zellij-sweep-spent-pause.log")
            .env("RIMZ_TEST_PANE_LIST", pane_fixture)
            .args(["message", "sweep"]),
        "sweep spent pause",
    );
    let queue = store.list_messages().expect("messages");
    let statuses = messages.map(|message| {
        queue
            .iter()
            .find(|row| row.message_id == message.message_id)
            .expect("message")
            .status
    });
    assert_eq!(
        statuses,
        [
            MessageStatus::Sent,
            MessageStatus::Sent,
            MessageStatus::Queued
        ]
    );
}

#[test]
fn steer_sends_a_file_with_cr_newlines_inside_the_paste() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(
        &env,
        "sess-file",
        "feature-file",
        &[("ZELLIJ_PANE_ID", "3")],
    );

    let prompt_file = env.project_root.join("prompt.txt");
    std::fs::write(&prompt_file, "keep \\n literal\nand a real break\n")
        .expect("write prompt file");

    let trace_log = env.project_root.join("zellij-file-trace.log");
    run_success(
        traced_rimz(&env, "zellij-file-trace.log").args([
            "message",
            "--steer",
            "@claude",
            "--file",
            prompt_file.to_str().expect("utf-8 path"),
        ]),
        "steer --file",
    );

    // Header and body newlines are logical text: the independent trace matcher
    // below requires each one to arrive as CR inside the bracketed paste.
    assert_text_then_keys(
        &trace_log,
        &user_message("keep \\n literal\nand a real break"),
        send_now_keys("claude"),
    );
}

#[test]
fn steer_combines_inline_text_with_piped_stdin() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(
        &env,
        "sess-stdin",
        "feature-stdin",
        &[("ZELLIJ_PANE_ID", "3")],
    );

    let trace_log = env.project_root.join("zellij-stdin-trace.log");
    let mut cmd = traced_rimz(&env, "zellij-stdin-trace.log");
    cmd.args(["message", "--steer", "@claude", "--stdin", "review this"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = env
        .spawn_payload(cmd, "diff --git a/file b/file\n-old\n+new\n")
        .wait_with_output()
        .expect("wait for piped message");
    assert!(
        out.status.success(),
        "piped steer failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert_text_then_keys(
        &trace_log,
        &user_message("review this\n\n<stdin>\ndiff --git a/file b/file\n-old\n+new\n</stdin>"),
        send_now_keys("claude"),
    );
}

#[test]
fn message_ignores_an_open_empty_stdin_without_the_flag() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-open-stdin", "feature-open-stdin", &[]);

    let mut cmd = env.rimz();
    cmd.args(["message", "@claude", "hi"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn message with open stdin");
    let open_stdin = child.stdin.take().expect("child stdin");
    let out = wait_with_output_bounded(child, Duration::from_secs(2));
    drop(open_stdin);

    assert!(
        out.status.success(),
        "message failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("waiting on piped stdin"),
        "old wait notice survived: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "hi");
}

#[cfg(unix)]
#[test]
fn message_warns_when_ignoring_buffered_stdin() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-buffered-stdin", "feature-buffered-stdin", &[]);
    let (read_end, write_end) = nix::unistd::pipe().expect("pipe");
    nix::unistd::write(&write_end, b"ignored context\n").expect("prefill pipe");

    let mut cmd = env.rimz();
    cmd.args(["message", "@claude", "hi"])
        .stdin(Stdio::from(read_end))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().expect("spawn message with buffered stdin");
    let out = wait_with_output_bounded(child, Duration::from_secs(2));
    drop(write_end);

    assert!(
        out.status.success(),
        "message failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("stdin has data but --stdin was not passed; ignoring it"),
        "missing ignored-stdin hint: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "hi");
}

#[test]
fn message_me_resolves_launch_and_process_ancestry() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let [caller, peer] = LiveAgentFixture::pair(&env, "me");
    caller.stamp_launch_identity(&env, "launch-me", "planner");
    peer.stamp_launch_identity(&env, "launch-me-peer", "reviewer");
    caller.start(&env, "work");
    run_success(
        env.rimz()
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "launch-me")
            .env(rimz::harness::launch::ENV_AGENT_NAME, "reviewer")
            .env("ZELLIJ_PANE_ID", peer.pane_id)
            .args(["message", "@me", "launch identity"]),
        "message self by authoritative launch id",
    );
    let messages = env.store().list_messages().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id, caller.session_id);
    assert_eq!(messages[0].kind.as_str(), "claude");

    let mut provider = std::process::Command::new("sh");
    provider
        .args([
            "-c",
            "read _; \"$0\" message @me 'ancestry identity'; exit $?",
        ])
        .arg(env.rimz_bin());
    let command = env.rimz();
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            provider.env(key, value);
        } else {
            provider.env_remove(key);
        }
    }
    if let Some(dir) = command.get_current_dir() {
        provider.current_dir(dir);
    }
    scrub_bare_agent_identity(&mut provider);
    provider.env("ZELLIJ_PANE_ID", "terminal_5");
    let mut provider = provider
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stand-in provider");
    register_running_agent_owned_by(
        &env,
        "claude",
        "sess-me-ancestor",
        "project",
        &[("ZELLIJ_PANE_ID", "terminal_5")],
        provider.id(),
    );
    provider
        .stdin
        .take()
        .expect("provider stdin")
        .write_all(b"\n")
        .expect("signal provider");
    let output = wait_with_output_bounded(provider, Duration::from_secs(2));
    assert!(
        output.status.success(),
        "ancestry self-send failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let messages = env.store().list_messages().expect("messages");
    let message = messages
        .iter()
        .find(|message| message.text == "ancestry identity")
        .expect("ancestry self message");
    assert_eq!(message.agent_id, "sess-me-ancestor");
    assert!(
        matches!(&message.sender, MessageSender::Agent { kind, .. } if kind.as_str() == "claude")
    );
}

#[test]
fn message_me_rejects_unidentified_shell_and_snapshot_only_owner() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let caller = LiveAgentFixture::single(&env, "me-shell");
    caller.stamp_launch_identity(&env, "launch-me-shell", "planner");
    caller.start(&env, "work");
    let store = env.store();
    let mut snapshot = store.snapshot_cached().expect("snapshot");
    let agent = std::sync::Arc::make_mut(&mut snapshot.agents)
        .iter_mut()
        .find(|agent| agent.agent_id == caller.session_id)
        .expect("caller row");
    agent.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        caller.session_id.clone(),
        std::process::id(),
        rimz::proc::process_start_token(std::process::id()),
    ));
    for snapshot_only_owner in [false, true] {
        if snapshot_only_owner {
            rimz::disk::atomic::write_temp_then_rename_cache(
                &store.paths().latest_snapshot().unwrap(),
                &snapshot,
            )
            .expect("seed snapshot-only owner");
            assert!(
                store
                    .snapshot_cached()
                    .expect("poisoned snapshot")
                    .agents
                    .iter()
                    .any(|agent| {
                        agent
                            .runtime_owner
                            .as_ref()
                            .is_some_and(|owner| owner.pid == std::process::id())
                    })
            );
            assert!(
                store
                    .runtime_projection(rimz::RuntimeScope::Audit)
                    .expect("durable owners")
                    .agents
                    .iter()
                    .all(|agent| {
                        agent
                            .runtime_owner
                            .as_ref()
                            .is_none_or(|owner| owner.pid != std::process::id())
                    })
            );
        }
        let mut command = env.rimz();
        scrub_bare_agent_identity(&mut command);
        let output = command
            .env("ZELLIJ_PANE_ID", caller.pane_id)
            .args(["message", "@me", "must not queue"])
            .output()
            .expect("shell self-send");
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(
                "@me requires an agent RimZ can identify; run this command from an agent pane"
            ),
            "snapshot-only owner {snapshot_only_owner}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(store.list_messages().expect("messages").is_empty());
    }
}

#[test]
fn message_me_rejects_stale_identity_and_unregistered_session() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let caller = LiveAgentFixture::single(&env, "me-stale");
    caller.stamp_launch_identity(&env, "launch-me-stale", "planner");
    caller.start(&env, "work");
    for (kind, launch_id) in [("claude", "missing-launch"), ("codex", "launch-me-stale")] {
        let output = env
            .rimz()
            .env(rimz::harness::launch::ENV_AGENT_KIND, kind)
            .env(rimz::harness::launch::ENV_AGENT_ID, launch_id)
            .env("ZELLIJ_PANE_ID", caller.pane_id)
            .args(["message", "@me", "must not queue"])
            .output()
            .expect("stale identity self-send");
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("@me requires an agent RimZ can identify")
        );
    }
    run_hook(
        &env,
        json!({"hook_event_name": "SessionEnd", "session_id": caller.session_id}),
        &[("ZELLIJ_PANE_ID", caller.pane_id)],
    );
    let output = env
        .rimz()
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch-me-stale")
        .args(["agents", "show", "@me"])
        .output()
        .expect("ended caller resolution");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("the calling agent has ended"));

    seed_provisional_codex_launch(&env, "launch_me", "starting", None, "terminal_5", None);
    let output = env
        .rimz()
        .env(rimz::harness::launch::ENV_AGENT_KIND, "codex")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch_me")
        .args(["message", "@me", "must not queue"])
        .output()
        .expect("provisional caller resolution");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("the calling agent is still starting")
    );
    assert!(env.store().list_messages().expect("messages").is_empty());
}

#[test]
fn bare_resumed_agent_message_is_attributed_by_process_ancestry() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    let receiver_owner = dummy_agent_process();
    let receiver_owner_pid = receiver_owner.id();
    reap_later(receiver_owner);
    register_running_agent_owned_by(
        &env,
        "codex",
        "sess-codex-bare-receiver",
        "project",
        &[("ZELLIJ_PANE_ID", TRACE_PANE)],
        receiver_owner_pid,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);

    let trace_name = "zellij-bare-resumed-agent-trace.log";
    let mut traced = traced_rimz(&env, trace_name);
    traced.env("RIMZ_TEST_PANE_LIST", pane_fixture);
    let mut provider = std::process::Command::new("sh");
    provider
        .args([
            "-c",
            "read _; \"$0\" message --steer @sess-codex-bare-receiver -- ping; exit $?",
        ])
        .arg(env.rimz_bin());
    for (key, value) in traced.get_envs() {
        if let Some(value) = value {
            provider.env(key, value);
        } else {
            provider.env_remove(key);
        }
    }
    if let Some(dir) = traced.get_current_dir() {
        provider.current_dir(dir);
    }
    scrub_bare_agent_identity(&mut provider);
    let mut provider = provider
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stand-in provider");

    register_running_agent_owned_by(
        &env,
        "claude",
        "sess-claude-bare",
        "project",
        &[("ZELLIJ_PANE_ID", "terminal_4")],
        provider.id(),
    );
    provider
        .stdin
        .take()
        .expect("provider stdin")
        .write_all(b"\n")
        .expect("signal provider");
    let output = wait_with_output_bounded(provider, Duration::from_secs(2));
    assert!(
        output.status.success(),
        "stand-in provider failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let sent = env
        .read_events()
        .into_iter()
        .rev()
        .find(|event| event.method == "message.sent")
        .expect("sent event");
    let params = sent.params_value();
    assert_eq!(params["sender"]["origin"], "agent");
    assert_eq!(params["sender"]["kind"], "claude");
    let sender_name = params["sender"]["name"].as_str().expect("sender petname");
    let sender_handle = format!("@{sender_name}");
    let delivered = format!("Type: AGENT_MESSAGE\nFrom: {sender_handle} (claude)\nContent:\nping");
    let trace_log = env.project_root.join(trace_name);
    assert_text_then_enter(&trace_log, &delivered);

    run_hook_for_owner(
        &env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-codex-bare-receiver",
            "prompt": delivered,
            "worktree_branch": "project",
        }),
        &[("ZELLIJ_PANE_ID", TRACE_PANE)],
        receiver_owner_pid,
    );
    let entries = rimz::transcript::read_all(env.store().paths()).expect("read transcript");
    let message = entries
        .iter()
        .find(|entry| {
            entry.agent_id.as_str() == "sess-codex-bare-receiver"
                && entry.entry == rimz::transcript::TranscriptKind::Message
        })
        .expect("receiver message entry");
    assert_eq!(message.from.as_deref(), Some(sender_handle.as_str()));
    assert_eq!(message.text, "ping");

    let rendered = run_success(
        env.rimz().args(["transcript", "#root"]),
        "receiver transcript",
    );
    let rendered = String::from_utf8_lossy(&rendered.stdout);
    assert!(
        rendered.contains(&format!("{sender_handle} → @codex")),
        "{rendered}"
    );
}

#[test]
fn steer_formats_human_and_agent_senders_and_no_from_stays_verbatim() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(
        &env,
        "sess-from-steer",
        "feature-from-steer",
        &[("ZELLIJ_PANE_ID", "3")],
    );

    let trace_log = env.project_root.join("zellij-from-steer-user-trace.log");
    run_success(
        traced_rimz(&env, "zellij-from-steer-user-trace.log").args([
            "message",
            "--steer",
            "@claude",
            "--",
            "from human",
        ]),
        "steer from human",
    );
    assert_text_then_keys(
        &trace_log,
        &user_message("from human"),
        send_now_keys("claude"),
    );

    let trace_log = env.project_root.join("zellij-from-steer-agent-trace.log");
    let out = run_success(
        traced_rimz(&env, "zellij-from-steer-agent-trace.log")
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_NAME", "swift-otter")
            .args(["message", "--steer", "@claude", "--", "ping"]),
        "steer from agent",
    );
    assert_single_sigil_sent(&out.stdout);
    assert_text_then_keys(
        &trace_log,
        "Type: AGENT_MESSAGE\nFrom: @swift-otter (codex)\nContent:\nping",
        send_now_keys("claude"),
    );
    let sent = env
        .read_events()
        .into_iter()
        .rev()
        .find(|event| event.method == "message.sent")
        .expect("sent event");
    let params = sent.params_value();
    assert_eq!(params["sender"]["origin"], "agent");
    assert_eq!(params["sender"]["kind"], "codex");
    assert_eq!(params["sender"]["name"], "swift-otter");
    assert_eq!(params["text_len"], "ping".len());
    assert_eq!(params["status"], "sent");

    let trace_log = env.project_root.join("zellij-from-steer-no-from-trace.log");
    run_success(
        traced_rimz(&env, "zellij-from-steer-no-from-trace.log")
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_NAME", "swift-otter")
            .args(["message", "--steer", "@claude", "--no-from", "--", "exact"]),
        "steer --no-from from agent",
    );
    assert_text_then_keys(&trace_log, "exact", send_now_keys("claude"));
    let sent = env
        .read_events()
        .into_iter()
        .rev()
        .find(|event| event.method == "message.sent")
        .expect("no-from sent event");
    assert_eq!(sent.params_value()["sender"]["origin"], "system");
}

#[test]
fn reply_wanted_marks_the_header_and_confirms_under_its_sender() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-marked", "feature-marked", pane_env);
    let marked = "Type: AGENT_MESSAGE\nFrom: @swift-otter (codex), wants a reply\nContent:\n";
    let from_agent = |log: &str| {
        let mut cmd = traced_rimz(&env, log);
        cmd.env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_NAME", "swift-otter");
        cmd
    };

    let out = run_success(
        from_agent("zellij-marked-steer.log").args([
            "message",
            "--steer",
            "--reply-wanted",
            "@claude",
            "--",
            "Did it land?",
        ]),
        "marked steer",
    );
    let message_id = sent_id_from_stdout(&env, &out.stdout);
    let payload = format!("{marked}Did it land?");
    assert_text_then_keys(
        &env.project_root.join("zellij-marked-steer.log"),
        &payload,
        send_now_keys("claude"),
    );

    let shown = run_success(
        env.rimz().args(["message", "show", &message_id, "--json"]),
        "message show --json",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["message"]["reply_wanted"], true, "{shown}");
    let shown = run_success(
        env.rimz().args(["message", "show", &message_id]),
        "message show",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("\n  reply:    wanted\n"), "{shown}");
    let listed = run_success(
        env.rimz().args(["message", "list", "--all", "--json"]),
        "message list --json",
    );
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let rows = listed.as_array().expect("list rows");
    let row = |id: &str| {
        rows.iter()
            .find(|row| row["message_id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {listed}"))
    };
    assert_eq!(row(&message_id)["reply_wanted"], true);

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-marked",
            "prompt": payload,
            "worktree_branch": "feature-marked",
        }),
        pane_env,
    );
    assert_eq!(delivered_message_ids(&env), vec![message_id.clone()]);
    let entries = rimz::transcript::read_all(env.store().paths()).expect("transcript");
    let entry = entries
        .iter()
        .find(|entry| {
            entry.message_id.as_ref().map(ToString::to_string) == Some(message_id.clone())
        })
        .expect("transcript entry for the marked message");
    assert_eq!(entry.entry, rimz::transcript::TranscriptKind::Message);
    assert_eq!(entry.from.as_deref(), Some("@swift-otter"));
    assert_eq!(entry.text, "Did it land?");
    let opened_by =
        rimz::store::agent_context::read_one(&env.runtime_paths(), "claude", "sess-marked")
            .expect("agent context")
            .context
            .turn_opened_by;
    assert_eq!(
        opened_by
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec![message_id]
    );
}

#[test]
fn reply_wanted_rides_fanout_schedule_and_requeue() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(&env, "claude", "sess-mark-a", "mark-a", false, None);
    register_role_agent(&env, "claude", "sess-mark-b", "mark-b", false, None);

    let out = run_success(
        env.rimz()
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_NAME", "swift-otter")
            .args([
                "message",
                "--schedule",
                "60m",
                "--all",
                "--reply-wanted",
                "@claude",
                "--",
                "Did it land?",
            ]),
        "marked scheduled fan-out",
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 2, "{}", String::from_utf8_lossy(&out.stdout));
    assert!(
        pending
            .iter()
            .all(|record| record.reply_wanted && record.not_before.is_some()),
        "{pending:?}"
    );

    let (canceled, leg) = (
        pending[0].message_id.to_string(),
        pending[0].agent_id.clone(),
    );
    run_success(
        env.rimz().args(["message", "cancel", &canceled]),
        "cancel one leg",
    );
    run_success(
        env.rimz().args(["message", "requeue", &canceled]),
        "requeue the canceled leg",
    );
    let pending = env.store().list_pending_messages().expect("pending queue");
    let copy = pending
        .iter()
        .find(|record| record.agent_id == leg && record.message_id.as_str() != canceled)
        .expect("requeued copy");
    assert!(copy.reply_wanted, "{copy:?}");
}

#[test]
fn reply_wanted_refuses_where_no_header_or_inbox_can_carry_it() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-refuse",
        "feature-refuse",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let mut failures = Vec::new();
    for (agent, flags, code, reason) in [
        (
            true,
            vec!["--no-from"],
            2,
            "--reply-wanted needs the message header to carry it, and --no-from sends none; send without --reply-wanted",
        ),
        (
            true,
            vec!["--create"],
            2,
            "--reply-wanted cannot mark a first prompt --create launches an agent with; send without --reply-wanted",
        ),
        (
            true,
            vec!["--create", "--steer"],
            2,
            "--reply-wanted cannot mark a first prompt --create launches an agent with; send without --reply-wanted",
        ),
        (
            false,
            vec![],
            1,
            "--reply-wanted asks for a message back, and a user shell has no inbox one could reach; send without --reply-wanted",
        ),
    ] {
        for target in ["@claude", "@codex"] {
            let log = format!("zellij-refuse{}-{target}.log", flags.concat());
            let mut cmd = traced_rimz(&env, &log);
            if agent {
                cmd.env("RIMZ_AGENT_KIND", "codex")
                    .env("RIMZ_AGENT_NAME", "swift-otter");
            }
            let output = cmd
                .args(["message", "--reply-wanted"])
                .args(&flags)
                .args([target, "--", "Did it land?"])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let trace = trace_lines(&env.project_root.join(&log));
            if output.status.code() != Some(code)
                || !output.stdout.is_empty()
                || stderr.trim() != format!("error: {reason}")
                || trace
                    .iter()
                    .any(|line| line.contains("new-") || is_enter_key(line))
            {
                failures.push(format!(
                    "{flags:?} {target} (agent {agent}): exit {:?}, stdout {:?}, stderr {stderr}, trace {trace:?}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(env.store().list_messages().unwrap().is_empty());
    assert!(env.store().list_message_history().unwrap().is_empty());
}

#[test]
fn agent_broadcast_steer_with_no_from_writes_only_to_the_peer() {
    let env = Env::new();
    env.record(&env.project_root);
    let [caller, _peer] = LiveAgentFixture::pair_in_channel(&env, "agent-steer");
    caller.stamp_launch_identity(&env, "launch-agent-steer", "planner");
    let trace_log = env.project_root.join("zellij-agent-steer-trace.log");

    let out = run_success(
        traced_rimz(&env, "zellij-agent-steer-trace.log")
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "launch-agent-steer")
            .env(rimz::harness::launch::ENV_AGENT_NAME, "planner")
            .args(["message", "--steer", "@all", "--no-from", "--", "peer only"]),
        "agent broadcast steer",
    );

    assert!(String::from_utf8_lossy(&out.stdout).contains("sent to"));
    let lines = trace_lines(&trace_log);
    assert!(
        lines.iter().any(
            |line| line.contains("\taction\twrite\t--pane-id\tterminal_4\t")
                && is_paste_to_any_pane(line, "@all, peer only")
        ),
        "the peer receives the broadcast prefix: {lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\t--pane-id\tterminal_3\t")),
        "the caller pane is untouched: {lines:?}"
    );
}

#[test]
fn solo_agent_broadcast_errors_but_an_exact_self_handle_still_delivers() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let caller = LiveAgentFixture::single(&env, "agent-solo");
    caller.stamp_launch_identity(&env, "launch-agent-solo", "planner");

    let broadcast = traced_rimz(&env, "zellij-agent-solo-broadcast-trace.log")
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch-agent-solo")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "planner")
        .args(["message", "@all", "anyone?"])
        .output()
        .expect("solo broadcast");
    assert_eq!(broadcast.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&broadcast.stderr)
            .contains("no other agents in the current channel"),
        "solo error: {}",
        String::from_utf8_lossy(&broadcast.stderr)
    );

    run_success(
        env.rimz()
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "launch-agent-solo")
            .env(rimz::harness::launch::ENV_AGENT_NAME, "planner")
            .args(["message", "@planner", "deliberate self-send"]),
        "exact self send",
    );
    let message = env
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .next_back()
        .expect("exact self message");
    assert_eq!(message.agent_id, caller.session_id);
    assert_eq!(message.text, "deliberate self-send");
}

#[test]
fn steer_sender_header_ignores_shadowed_co_resident_session() {
    let env = Env::new();
    env.record(&env.project_root);
    register_role_agent(
        &env,
        "claude",
        "sess-prefix-target",
        "reviewer",
        true,
        Some(TRACE_PANE),
    );
    register_role_agent(
        &env,
        "codex",
        "sess-prefix-owner",
        "coder",
        true,
        Some("terminal_4"),
    );
    register_role_agent(
        &env,
        "codex",
        "sess-prefix-shadow",
        "coder",
        true,
        Some("terminal_4"),
    );
    let target_pane = agent_pane(&env, "claude");
    let mut sender_pane = agent_pane(&env, "codex");
    sender_pane.pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_4");
    let pane_fixture = env.write_pane_fixture(&[target_pane, sender_pane]);

    let trace_log = env.project_root.join("zellij-shadowed-sender-trace.log");
    run_success(
        traced_rimz(&env, "zellij-shadowed-sender-trace.log")
            .env("RIMZ_TEST_PANE_LIST", pane_fixture)
            .env("RIMZ_AGENT_KIND", "codex")
            .env("RIMZ_AGENT_NAME", "coder-agent")
            .env("RIMZ_AGENT_ROLE", "coder")
            .args(["message", "--steer", "@reviewer", "--", "re-review"]),
        "steer from reborn agent",
    );
    assert_text_then_keys(
        &trace_log,
        "Type: AGENT_MESSAGE\nFrom: @coder (codex)\nContent:\nre-review",
        send_now_keys("claude"),
    );
}

#[test]
fn boundary_dispatch_sends_when_idle_then_parks_and_delivers_when_running() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-boundary", "feature-boundary", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-boundary",
            "worktree_branch": "feature-boundary",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let trace_log = env.project_root.join("zellij-queue-trace.log");
    let sent = run_success(
        traced_rimz(&env, "zellij-queue-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "go"]),
        "send at open gate",
    );
    assert_single_sigil_sent(&sent.stdout);
    let sent_id = sent_id_from_stdout(&env, &sent.stdout);
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    assert_text_then_enter(&trace_log, &user_message("go"));
    let fresh = message_by_id(&env, &MessageId::parse(&sent_id).expect("message id"));
    assert_eq!(fresh.status, MessageStatus::Sent);
    assert_eq!(fresh.attempts, 1, "fresh live send holds a claim");

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-boundary",
            "prompt": user_message("go"),
            "worktree_branch": "feature-boundary",
        }),
        pane_env,
    );
    assert!(
        env.store()
            .list_message_history()
            .expect("history")
            .iter()
            .any(|message| message.message_id.as_str() == sent_id
                && message.status == MessageStatus::Delivered)
    );

    let queued = run_success(
        env.rimz()
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "later"]),
        "queue while running",
    );
    let queued_id = queued_id_from_stdout(&env, &queued.stdout);
    assert_eq!(
        String::from_utf8_lossy(&queued.stdout).trim(),
        format!(
            "queued for {named} ({id}) — {named} is running; send now: rimz message steer {id}",
            named = named(&env, "sess-boundary", "@claude#feature-boundary"),
            id = short_id(&queued_id),
        )
    );
    assert_eq!(
        message_by_id(&env, &MessageId::parse(&queued_id).expect("message id")).status,
        MessageStatus::Queued
    );
    // The Stop's own detached `message deliver` is the boundary delivery under test.
    let trace_log = env.project_root.join("zellij-deferred-deliver-trace.log");
    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-boundary",
            "worktree_branch": "feature-boundary",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            (
                "RIMZ_TEST_ZELLIJ_LOG",
                trace_log.to_str().expect("trace path"),
            ),
            (
                "RIMZ_TEST_PANE_LIST",
                pane_fixture.to_str().expect("pane fixture path"),
            ),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&trace_log, &user_message("later"));
    assert_text_then_enter(&trace_log, &user_message("later"));
    assert_eq!(
        message_by_id(&env, &MessageId::parse(&queued_id).expect("message id")).status,
        MessageStatus::Sent
    );

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-boundary",
            "prompt": user_message("later"),
            "worktree_branch": "feature-boundary",
        }),
        pane_env,
    );
    assert!(
        env.store()
            .list_message_history()
            .expect("history")
            .iter()
            .any(|message| message.message_id.as_str() == queued_id
                && message.status == MessageStatus::Delivered)
    );
    assert!(env.store().list_messages().expect("messages").is_empty());
    let methods: Vec<_> = env
        .read_events()
        .into_iter()
        .map(|event| event.method)
        .collect();
    for method in ["message.queued", "message.sent", "message.delivered"] {
        assert!(methods.iter().any(|actual| actual == method));
    }
}

#[test]
fn boundary_slash_prompt_parks_behind_sent_prompt_until_turn_ends() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-sent-hold", "feature-sent-hold", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-sent-hold",
            "worktree_branch": "feature-sent-hold",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let card_status = || {
        env.store()
            .snapshot_cached()
            .expect("snapshot")
            .agents
            .iter()
            .find(|agent| agent.kind.as_str() == "claude")
            .expect("claude card")
            .status
    };
    assert_eq!(card_status(), rimz::agents::AgentStatus::Success);

    let trace_log = env.project_root.join("zellij-sent-hold-trace.log");
    let sent = run_success(
        traced_rimz(&env, "zellij-sent-hold-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "go"]),
        "send prompt at open gate",
    );
    let prompt_id = MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).expect("message id");
    assert_text_then_enter(&trace_log, &user_message("go"));
    assert_eq!(message_by_id(&env, &prompt_id).status, MessageStatus::Sent);
    let writes_after_prompt = trace_lines(&trace_log).len();

    let parked = run_success(
        traced_rimz(&env, "zellij-sent-hold-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "/compact"]),
        "park slash prompt behind unacknowledged prompt",
    );
    let command_id = queued_id_from_stdout(&env, &parked.stdout);
    assert_eq!(
        String::from_utf8_lossy(&parked.stdout).trim(),
        format!(
            "queued for {} ({}) — behind {}",
            named(&env, "sess-sent-hold", "@claude#feature-sent-hold"),
            short_id(&command_id),
            prompt_id.shown()
        )
    );
    let command_id = MessageId::parse(&command_id).expect("message id");
    assert_eq!(
        trace_lines(&trace_log)[writes_after_prompt..]
            .iter()
            .filter(|line| line.contains("\taction\twrite"))
            .collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "a parked slash prompt must not reach the pane"
    );
    assert_eq!(
        message_by_id(&env, &command_id).status,
        MessageStatus::Queued
    );
    assert_eq!(message_by_id(&env, &prompt_id).status, MessageStatus::Sent);

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-sent-hold",
            "prompt": user_message("go"),
            "worktree_branch": "feature-sent-hold",
        }),
        pane_env,
    );
    assert!(
        env.store()
            .list_message_history()
            .expect("history")
            .iter()
            .any(|message| message.message_id == prompt_id
                && message.status == MessageStatus::Delivered)
    );
    assert_eq!(card_status(), rimz::agents::AgentStatus::Running);
    assert_eq!(
        message_by_id(&env, &command_id).status,
        MessageStatus::Queued,
        "the acknowledgement must not deliver into the running turn"
    );

    // The Stop's own detached `message deliver` is the boundary delivery under test.
    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-sent-hold",
            "worktree_branch": "feature-sent-hold",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            (
                "RIMZ_TEST_ZELLIJ_LOG",
                trace_log.to_str().expect("trace path"),
            ),
            (
                "RIMZ_TEST_PANE_LIST",
                pane_fixture.to_str().expect("pane fixture path"),
            ),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&trace_log, &user_message("/compact"));
    assert_eq!(message_by_id(&env, &command_id).status, MessageStatus::Sent);
    let lines = trace_lines(&trace_log);
    let prompt_at = lines
        .iter()
        .position(|line| is_paste(line, &user_message("go")))
        .expect("prompt paste");
    let command_at = lines
        .iter()
        .position(|line| is_paste(line, &user_message("/compact")))
        .unwrap_or_else(|| panic!("expected the slash prompt in the pane; trace: {lines:?}"));
    assert!(
        writes_after_prompt <= command_at && prompt_at < command_at,
        "the slash prompt reaches the pane after the prompt; trace: {lines:?}"
    );
}

#[test]
fn busy_queue_confirmation_points_to_the_record_steer_command() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-queue-hint", "feature-queue-hint", pane_env);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let queued = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args([
            "message",
            "@claude",
            "--",
            "send this exact record",
        ]),
        "queue while running",
    );
    let message_id = queued_id_from_stdout(&env, &queued.stdout);
    assert_eq!(
        String::from_utf8_lossy(&queued.stdout).trim(),
        format!(
            "queued for {named} ({id}) — {named} is running; send now: rimz message steer {id}",
            named = named(&env, "sess-queue-hint", "@claude#feature-queue-hint"),
            id = short_id(&message_id),
        )
    );

    let trace_log = env.project_root.join("zellij-queue-hint-trace.log");
    let steered = run_success(
        traced_rimz(&env, "zellij-queue-hint-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "steer", &message_id]),
        "steer hinted record",
    );
    assert_eq!(
        String::from_utf8_lossy(&steered.stdout).trim(),
        format!(
            "sent to {} ({})",
            named(&env, "sess-queue-hint", "@claude"),
            short_id(&message_id)
        )
    );
    assert_text_then_keys(
        &trace_log,
        &user_message("send this exact record"),
        send_now_keys("claude"),
    );
}

/// Steer skips the FIFO check, so an unacknowledged prompt ahead of the record does not hold it.
#[test]
fn steer_sends_a_record_queued_behind_an_unacknowledged_prompt() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-steer-fifo", "feature-steer-fifo", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-steer-fifo",
            "worktree_branch": "feature-steer-fifo",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-steer-fifo-trace.log");
    let sent = run_success(
        traced_rimz(&env, "zellij-steer-fifo-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "go"]),
        "send prompt at open gate",
    );
    let prompt_id = MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).expect("message id");
    assert_eq!(message_by_id(&env, &prompt_id).status, MessageStatus::Sent);

    let parked = run_success(
        traced_rimz(&env, "zellij-steer-fifo-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "second"]),
        "park behind unacknowledged prompt",
    );
    let queued_id = queued_id_from_stdout(&env, &parked.stdout);
    assert_eq!(
        String::from_utf8_lossy(&parked.stdout).trim(),
        format!(
            "queued for {} ({}) — behind {}",
            named(&env, "sess-steer-fifo", "@claude#feature-steer-fifo"),
            short_id(&queued_id),
            prompt_id.shown()
        )
    );
    let lines = trace_lines(&trace_log);
    assert!(
        !lines
            .iter()
            .any(|line| is_paste(line, &user_message("second"))),
        "the parked record must not reach the pane before the steer; trace: {lines:?}"
    );

    let steered = run_success(
        traced_rimz(&env, "zellij-steer-fifo-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "steer", &queued_id]),
        "steer the record behind the sent prompt",
    );
    assert_eq!(
        String::from_utf8_lossy(&steered.stdout).trim(),
        format!(
            "sent to {} ({})",
            named(&env, "sess-steer-fifo", "@claude"),
            short_id(&queued_id)
        )
    );
    let lines = trace_lines(&trace_log);
    assert!(
        lines
            .iter()
            .any(|line| is_paste(line, &user_message("second"))),
        "the steered record reaches the pane; trace: {lines:?}"
    );
    let queued_id = MessageId::parse(&queued_id).expect("message id");
    assert_eq!(message_by_id(&env, &queued_id).status, MessageStatus::Sent);
    assert_eq!(message_by_id(&env, &prompt_id).status, MessageStatus::Sent);

    // A compaction command waiting on a closed `Done` gate (on a `Failed` agent) still holds an
    // older `--on any` prompt during sweeps, and `rimz message steer <id>` types the held prompt.
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-steer-failed", "feature-steer-failed", pane_env);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-steer-failed-trace.log");
    let parked_any = run_success(
        traced_rimz(&env, "zellij-steer-failed-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "--on", "any", "@claude", "--", "recover failed"]),
        "queue --on any prompt while running",
    );
    let any_id =
        MessageId::parse(&queued_id_from_stdout(&env, &parked_any.stdout)).expect("message id");
    run_success(
        traced_rimz(&env, "zellij-steer-failed-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["agents", "compact", "@claude"]),
        "queue compaction behind --on any prompt",
    );
    let compact_id = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.body == MessageBody::Command)
        .expect("compaction command")
        .message_id;
    assert!(compact_id > any_id);
    append_lifecycle(
        &env,
        "claude",
        "Stop",
        "sess-steer-failed",
        LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        },
        |_| {},
    );
    run_success(
        traced_rimz(&env, "zellij-steer-failed-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "sweep"]),
        "sweep failed agent with closed-gate compaction",
    );
    assert!(
        trace_lines(&trace_log).is_empty(),
        "sweep must type nothing while the closed-gate compaction holds the lane: {:?}",
        trace_lines(&trace_log)
    );
    assert_eq!(message_by_id(&env, &any_id).status, MessageStatus::Queued);
    assert_eq!(
        message_by_id(&env, &compact_id).status,
        MessageStatus::Queued
    );
    let steered = run_success(
        traced_rimz(&env, "zellij-steer-failed-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "steer", any_id.as_str()]),
        "steer held --on any prompt past closed-gate compaction",
    );
    assert_eq!(
        String::from_utf8_lossy(&steered.stdout).trim(),
        format!(
            "sent to {} ({})",
            named(&env, "sess-steer-failed", "@claude"),
            any_id.shown()
        )
    );
    assert!(
        trace_lines(&trace_log)
            .iter()
            .any(|line| is_paste(line, &user_message("recover failed"))),
        "steer must paste the held prompt; trace: {:?}",
        trace_lines(&trace_log)
    );
    assert_eq!(message_by_id(&env, &any_id).status, MessageStatus::Sent);
    assert_eq!(
        message_by_id(&env, &compact_id).status,
        MessageStatus::Queued
    );
}

#[test]
fn sweep_cancels_joined_subagent_report_without_pane_write() {
    assert_joined_subagent_report_canceled(false);
}

#[test]
fn sweep_cancels_stalled_notice_for_an_ended_run() {
    assert_ended_run_notice_canceled("sweep", HarnessNotice::SubagentStalled, false);
}

#[test]
fn deliver_cancels_stalled_notice_for_an_ended_run() {
    assert_ended_run_notice_canceled("deliver", HarnessNotice::SubagentStalled, false);
}

#[test]
fn sweep_retires_run_notice_while_the_parent_is_mid_turn() {
    assert_ended_run_notice_canceled("sweep", HarnessNotice::SubagentStalled, true);
}

fn run_notice_fixture(notice: HarnessNotice) -> (Env, MessageRecord, PathBuf) {
    let (env, mut message, pane_fixture) = subagent_report_fixture(&[false]);
    let store = env.store();
    let mut run = rimz::harness::run::list(store.paths()).unwrap().remove(0);
    run.status = rimz::store::run::RunStatus::Running;
    run.completed_at = None;
    run.report_message_id = None;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    message.sender = MessageSender::Harness { notice };
    message.about_run = Some(run.run_id);
    message.text = "child needs attention".to_owned();
    (env, message, pane_fixture)
}

fn run_notice_delivery(
    env: &Env,
    message: &MessageRecord,
    pane_fixture: &Path,
    trace_log: &Path,
    command: &str,
) -> std::process::Command {
    let mut delivery = traced_rimz(env, trace_log);
    delivery
        .env("RIMZ_TEST_PANE_LIST", pane_fixture)
        .env("RIMZ_MESSAGE_SETTLE_MS", "0")
        .args(["message", command]);
    if command == "deliver" {
        delivery.arg("--message-id");
    }
    if command != "sweep" {
        delivery.arg(message.message_id.as_str());
    }
    delivery
}

fn assert_ended_run_notice_canceled(command: &str, notice: HarnessNotice, busy: bool) {
    let (env, message, pane_fixture) = run_notice_fixture(notice);
    queue_messages(&env, &[&message]);
    let store = env.store();
    rimz::harness::run::cancel(
        store.paths(),
        store.runtime_paths(),
        message.about_run.as_ref().unwrap(),
    )
    .unwrap();
    if busy {
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                message.kind.as_str(),
                "UserPromptSubmit",
                &AgentLifecycleObservation::new(
                    Some(message.agent_id.clone()),
                    LifecycleSignal::TurnStarted { turn_id: None },
                ),
            ))
            .unwrap();
    }
    let trace_log = env.project_root.join("run-notice-trace.log");
    run_success(
        &mut run_notice_delivery(&env, &message, &pane_fixture, &trace_log, command),
        "retire notice for an ended run",
    );
    assert_no_report_pane_write(&trace_log);
    assert_run_notice_canceled(&env, &message, 0, "child run canceled before delivery");
}

/// Ends a run by rewriting its record, past the owner close that `harness::run::cancel` runs, as
/// the room reset does: only delivery's own recheck can then retire the run's notices.
fn cancel_run_past_its_owner(env: &Env, run_id: &rimz::ids::RunId) {
    let paths = env.store().paths().clone();
    let mut run = rimz::harness::run::load(&paths, run_id).unwrap();
    run.status = rimz::store::run::RunStatus::Canceled;
    rimz::harness::run::create(&paths, &run).unwrap();
}

fn assert_run_notice_canceled(env: &Env, message: &MessageRecord, attempts: u32, reason: &str) {
    let store = env.store();
    assert!(
        store
            .list_messages()
            .unwrap()
            .iter()
            .all(|row| row.message_id != message.message_id)
    );
    let history = store.list_message_history().unwrap();
    let row = history
        .iter()
        .find(|row| row.message_id == message.message_id)
        .unwrap();
    assert_eq!(row.status, MessageStatus::Canceled);
    assert_eq!(row.attempts, attempts);
    assert_eq!(row.last_sent_at, None);
    assert_eq!(row.about_run, message.about_run);
    let events = env.read_events();
    assert!(
        events.iter().any(|event| event.method == "message.canceled"
            && event.params_value()["message_id"] == message.message_id.as_str()
            && event.params_value()["reason"] == reason),
        "{events:?}"
    );
    let shown = run_success(
        env.rimz()
            .args(["message", "show", message.message_id.as_str(), "--json"]),
        "explain retired notice",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["message"]["status"], "canceled");
    assert_eq!(
        shown["message"]["about_run"],
        serde_json::to_value(&message.about_run).unwrap()
    );
    assert!(
        shown["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["reason"] == reason)
    );
}

#[test]
fn delivery_preserves_notices_for_open_runs() {
    for (notice, header) in [
        (HarnessNotice::SubagentRestarted, "SUBAGENT_RESTARTED"),
        (HarnessNotice::SubagentStalled, "SUBAGENT_STALLED"),
    ] {
        let (env, message, pane_fixture) = run_notice_fixture(notice);
        queue_messages(&env, &[&message]);
        let trace_log = env.project_root.join("open-run-notice-trace.log");
        run_success(
            &mut run_notice_delivery(&env, &message, &pane_fixture, &trace_log, "deliver"),
            "deliver notice for an open run",
        );
        assert_text_then_enter(
            &trace_log,
            &format!("Type: {header}\nFrom: @rimz\nContent:\n{}", message.text),
        );
        assert_eq!(
            message_by_id(&env, &message.message_id).status,
            MessageStatus::Sent
        );
    }
}

#[test]
fn delivery_retires_notices_for_missing_runs() {
    let (env, mut message, pane_fixture) = run_notice_fixture(HarnessNotice::SubagentStalled);
    message.about_run = Some(rimz::ids::RunId::new());
    queue_messages(&env, &[&message]);
    let trace_log = env.project_root.join("gone-run-notice-trace.log");
    run_success(
        &mut run_notice_delivery(&env, &message, &pane_fixture, &trace_log, "deliver"),
        "retire notice for a missing run",
    );
    assert_no_report_pane_write(&trace_log);
    assert_run_notice_canceled(&env, &message, 0, "child run gone before delivery");
}

#[test]
fn delivery_warns_and_keeps_its_claim_when_the_linked_run_is_unreadable() {
    let (env, message, pane_fixture) = run_notice_fixture(HarnessNotice::SubagentStalled);
    queue_messages(&env, &[&message]);
    let after = DeliveryRendezvous::new(&env, "after");
    let trace_log = env.project_root.join("unreadable-run-notice-trace.log");
    let child = run_notice_delivery(&env, &message, &pane_fixture, &trace_log, "deliver")
        .env("RIMZ_TEST_DELIVERY_AFTER_CLAIM", &after.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = after.arrive();
    let run_id = message.about_run.as_ref().unwrap();
    std::fs::write(
        env.store().paths().runs_dir.join(format!("{run_id}.json")),
        b"{not a run}\n",
    )
    .unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(
        warning.contains(message.message_id.as_str()) && warning.contains(run_id.as_str()),
        "{warning}"
    );
    assert_text_then_enter(
        &trace_log,
        &format!(
            "Type: SUBAGENT_STALLED\nFrom: @rimz\nContent:\n{}",
            message.text
        ),
    );
    let sent = message_by_id(&env, &message.message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 1);
    let events = env.read_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.method == "message.queued")
            .count(),
        1,
        "{events:?}"
    );
}

#[test]
fn delivery_filters_ended_run_notices_from_a_batch() {
    let (env, moot, pane_fixture) = run_notice_fixture(HarnessNotice::SubagentStalled);
    let store = env.store();
    let mut live_run =
        rimz::harness::run::load(store.paths(), moot.about_run.as_ref().unwrap()).unwrap();
    live_run.run_id = rimz::ids::RunId::new();
    rimz::harness::run::create(store.paths(), &live_run).unwrap();
    let mut live = moot.clone();
    live.message_id = fixed_message_id(3);
    live.about_run = Some(live_run.run_id);
    live.sender = MessageSender::Harness {
        notice: HarnessNotice::SubagentStalled,
    };
    live.text = "live child needs attention".to_owned();
    let mut head = moot.clone();
    head.message_id = fixed_message_id(1);
    head.about_run = None;
    head.sender = MessageSender::Human;
    head.channel = None;
    head.text = "human head".to_owned();
    // A deadline stop linked to an open run that holds no stop rung (one
    // reopened since the stop was claimed) is superseded and drops alone.
    let mut stale_stop = live.clone();
    stale_stop.message_id = fixed_message_id(4);
    stale_stop.sender = MessageSender::Harness {
        notice: HarnessNotice::Deadline,
    };
    stale_stop.text = "Time is up.".to_owned();
    queue_messages(&env, &[&head, &moot, &stale_stop, &live]);
    cancel_run_past_its_owner(&env, moot.about_run.as_ref().unwrap());
    let trace_log = env.project_root.join("run-notice-batch-trace.log");
    run_success(
        &mut run_notice_delivery(&env, &head, &pane_fixture, &trace_log, "deliver"),
        "filter ended child from a mixed batch",
    );
    let prompt = format!(
        "{}\n\nType: SUBAGENT_STALLED\nFrom: @rimz\nContent:\n{}",
        user_message(&head.text),
        live.text
    );
    assert_text_then_enter(&trace_log, &prompt);
    assert_eq!(
        trace_lines(&trace_log)
            .iter()
            .filter(|line| is_enter_key(line))
            .count(),
        1
    );
    for message in [&head, &live] {
        let sent = message_by_id(&env, &message.message_id);
        assert_eq!(sent.status, MessageStatus::Sent);
        assert_eq!(sent.batch_id, Some(head.message_id.clone()));
    }
    assert_run_notice_canceled(&env, &moot, 1, "child run canceled before delivery");
    assert_run_notice_canceled(
        &env,
        &stale_stop,
        1,
        "deadline stop superseded before delivery",
    );
}

#[test]
fn delivery_rechecks_run_end_between_scan_and_claim() {
    let mut outcomes = Vec::new();
    for command in ["sweep", "deliver", "steer", "interrupt"] {
        let (env, message, pane_fixture) = run_notice_fixture(HarnessNotice::SubagentStalled);
        queue_messages(&env, &[&message]);
        let before = DeliveryRendezvous::new(&env, "before");
        let trace_log = env.project_root.join("run-notice-race-trace.log");
        let child = run_notice_delivery(&env, &message, &pane_fixture, &trace_log, command)
            .env("RIMZ_TEST_DELIVERY_BEFORE_CLAIM", &before.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = before.arrive();
        cancel_run_past_its_owner(&env, message.about_run.as_ref().unwrap());
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        let (live, history) = env.store().list_messages_and_history().unwrap();
        let row = live
            .into_iter()
            .chain(history)
            .find(|row| row.message_id == message.message_id)
            .unwrap();
        let no_write = trace_lines(&trace_log).iter().all(|line| {
            !line.contains("\taction\twrite\t") && !line.contains("\taction\twrite-chars\t")
        });
        let events = env.read_events();
        let no_sent = events.iter().all(|event| event.method != "message.sent");
        let exit_matches = if matches!(command, "steer" | "interrupt") {
            output.status.code() == Some(1)
                && String::from_utf8_lossy(&output.stderr).trim()
                    == format!(
                        "error: message {} is no longer queued",
                        message.message_id.shown()
                    )
        } else {
            output.status.success()
        };
        outcomes.push((
            command,
            row.status,
            row.attempts,
            row.last_sent_at.is_none(),
            no_write,
            no_sent,
            exit_matches,
        ));
    }
    assert_eq!(
        outcomes,
        ["sweep", "deliver", "steer", "interrupt"].map(|command| (
            command,
            MessageStatus::Canceled,
            1,
            true,
            true,
            true,
            true
        ))
    );
}

#[test]
fn delivery_rebases_batches_after_retiring_their_head() {
    let mut outcomes = Vec::new();
    for survivors in 0..=2 {
        let (env, head, pane_fixture) = run_notice_fixture(HarnessNotice::SubagentStalled);
        let followers: Vec<_> = (0..survivors)
            .map(|index| {
                let mut record = head.clone();
                record.message_id = fixed_message_id(3 + index);
                record.about_run = None;
                record.sender = MessageSender::Human;
                record.channel = None;
                record.text = format!("survivor {index}");
                record
            })
            .collect();
        let mut queued = vec![&head];
        queued.extend(&followers);
        queue_messages(&env, &queued);
        let before = DeliveryRendezvous::new(&env, "before");
        let trace_log = env.project_root.join("run-notice-batch-head-trace.log");
        let child = run_notice_delivery(&env, &head, &pane_fixture, &trace_log, "deliver")
            .env("RIMZ_TEST_DELIVERY_BEFORE_CLAIM", &before.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = before.arrive();
        cancel_run_past_its_owner(&env, head.about_run.as_ref().unwrap());
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let (mut rows, history) = env.store().list_messages_and_history().unwrap();
        rows.extend(history);
        let retired = rows
            .iter()
            .find(|row| row.message_id == head.message_id)
            .unwrap();
        let batch_id = (survivors > 1).then(|| followers[0].message_id.clone());
        let batch_matches = followers.iter().all(|message| {
            let sent = rows
                .iter()
                .find(|row| row.message_id == message.message_id)
                .unwrap();
            sent.status == MessageStatus::Sent && sent.batch_id == batch_id
        });
        let prompt = followers
            .iter()
            .map(|message| user_message(&message.text))
            .collect::<Vec<_>>()
            .join("\n\n");
        let lines = trace_lines(&trace_log);
        let paste_matches = if survivors == 0 {
            lines.iter().all(|line| !line.contains("\taction\twrite\t"))
        } else {
            lines.iter().filter(|line| is_paste(line, &prompt)).count() == 1
                && lines.iter().filter(|line| is_enter_key(line)).count() == 1
        };
        outcomes.push((
            survivors,
            retired.status,
            retired.last_sent_at.is_none(),
            batch_matches,
            paste_matches,
        ));
    }
    assert_eq!(
        outcomes,
        (0..=2)
            .map(|survivors| (survivors, MessageStatus::Canceled, true, true, true))
            .collect::<Vec<_>>()
    );
}

#[test]
fn deliver_cancels_joined_subagent_report_without_pane_write() {
    assert_joined_subagent_report_canceled(true);
}

#[test]
fn sweep_delivers_unjoined_subagent_report() {
    assert_subagent_report_delivered(&[false]);
}

#[test]
fn delivery_rechecks_digest_joined_between_scan_and_claim() {
    assert_digest_joined_during_claim(false);
}

#[test]
fn delivery_does_not_revive_digest_canceled_after_claim() {
    assert_digest_joined_during_claim(true);
}

fn assert_digest_joined_during_claim(cancel: bool) {
    for command in ["sweep", "deliver", "steer"] {
        let (env, digest, pane_fixture) = subagent_report_fixture(&[false]);
        queue_messages(&env, &[&digest]);
        let before = DeliveryRendezvous::new(&env, "before");
        let after = DeliveryRendezvous::new(&env, "after");
        let trace_log = env.project_root.join("digest-race-trace.log");
        let mut delivery = traced_rimz(&env, &trace_log);
        delivery
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .env("RIMZ_TEST_DELIVERY_BEFORE_CLAIM", &before.path)
            .env("RIMZ_TEST_DELIVERY_AFTER_CLAIM", &after.path)
            .args(["message", command]);
        if command == "deliver" {
            delivery.arg("--message-id");
        }
        if command != "sweep" {
            delivery.arg(digest.message_id.as_str());
        }
        let child = delivery
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut before_release = before.arrive();
        assert_eq!(message_by_id(&env, &digest.message_id).attempts, 0);
        let store = env.store();
        let mut run = rimz::harness::run::list(store.paths()).unwrap().remove(0);
        // Persist the final join under the real workspace lock, leaving its
        // separate queue cleanup pending until the consumer has claimed.
        run.joined_at = Some(jiff::Timestamp::from_second(1_001).unwrap());
        rimz::harness::run::create(store.paths(), &run).unwrap();
        before_release.write_all(&[1]).unwrap();
        let mut after_release = after.arrive();
        assert_eq!(
            message_by_id(&env, &digest.message_id).status,
            MessageStatus::Claimed
        );
        if cancel {
            rimz::harness::run::report::join_and_settle_digest(
                &store,
                "session",
                &run.run_id,
                Some(run.follow_ups + 1),
                "joined before delivery",
            )
            .unwrap();
            assert!(store.list_messages().unwrap().is_empty());
        }
        assert_no_report_pane_write(&trace_log);
        after_release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        if command == "steer" {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("is no longer queued"));
        } else {
            assert!(output.status.success(), "{output:?}");
        }
        assert_no_report_pane_write(&trace_log);
        assert!(
            store.list_messages().unwrap().is_empty(),
            "canceled digest must not revive"
        );
        let history = store.list_message_history().unwrap();
        let row = history
            .iter()
            .find(|row| row.message_id == digest.message_id)
            .unwrap();
        assert_eq!(row.status, MessageStatus::Canceled);
        assert_eq!(row.attempts, 1);
        assert_eq!(row.last_sent_at, None);
        assert!(
            env.read_events()
                .iter()
                .all(|event| event.method != "message.sent")
        );
    }
}

#[test]
fn delivery_releases_digest_claim_when_post_claim_run_scan_fails() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[false]);
    queue_messages(&env, &[&digest]);
    let after = DeliveryRendezvous::new(&env, "after");
    let trace_log = env.project_root.join("digest-scan-race-trace.log");
    let child = traced_rimz(&env, &trace_log)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_MESSAGE_SETTLE_MS", "0")
        .env("RIMZ_TEST_DELIVERY_AFTER_CLAIM", &after.path)
        .args([
            "message",
            "deliver",
            "--message-id",
            digest.message_id.as_str(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = after.arrive();
    assert_eq!(
        message_by_id(&env, &digest.message_id).status,
        MessageStatus::Claimed
    );
    let store = env.store();
    let run = rimz::harness::run::list(store.paths()).unwrap().remove(0);
    let path = store.paths().runs_dir.join(format!("{}.json", run.run_id));
    std::fs::write(&path, b"{not a run}\n").unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_no_report_pane_write(&trace_log);
    let queued = message_by_id(&env, &digest.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);
    assert_eq!(queued.last_attempt_at, None);
    assert_eq!(queued.last_sent_at, None);
    assert!(
        queued
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("cannot check or settle joined runs"))
    );

    rimz::harness::run::create(store.paths(), &run).unwrap();
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                digest.message_id.as_str(),
            ]),
        "retry digest after run repair",
    );
    assert_text_then_enter(
        &trace_log,
        &format!(
            "Type: SUBAGENT_REPORT\nFrom: @rimz\nContent:\n{}",
            digest.text
        ),
    );
    assert_eq!(
        message_by_id(&env, &digest.message_id).status,
        MessageStatus::Sent
    );
}

#[test]
fn delivery_defers_digest_without_claiming_when_pre_claim_run_scan_fails() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[false]);
    queue_messages(&env, &[&digest]);
    assert_eq!(message_by_id(&env, &digest.message_id).last_error, None);
    let trace_log = env.project_root.join("digest-pre-claim-scan-trace.log");
    let store = env.store();
    let run = rimz::harness::run::list(store.paths()).unwrap().remove(0);
    let path = store.paths().runs_dir.join(format!("{}.json", run.run_id));
    std::fs::write(&path, b"{not a run}\n").unwrap();
    let deliver = || {
        let mut command = traced_rimz(&env, &trace_log);
        command
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                digest.message_id.as_str(),
            ]);
        command
    };
    run_success(&mut deliver(), "deliver digest with unreadable run");
    assert_no_report_pane_write(&trace_log);
    let queued = message_by_id(&env, &digest.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);
    assert_eq!(queued.last_attempt_at, None);
    assert_eq!(queued.last_sent_at, None);
    assert_eq!(queued.last_error, None);

    rimz::harness::run::create(store.paths(), &run).unwrap();
    run_success(&mut deliver(), "retry digest after run repair");
    assert_text_then_enter(
        &trace_log,
        &format!(
            "Type: SUBAGENT_REPORT\nFrom: @rimz\nContent:\n{}",
            digest.text
        ),
    );
    assert_eq!(
        message_by_id(&env, &digest.message_id).status,
        MessageStatus::Sent
    );
}

#[test]
fn sweep_delivers_partially_joined_subagent_report() {
    assert_subagent_report_delivered(&[true, false]);
}

#[test]
fn sweep_delivers_unlinked_subagent_report() {
    assert_subagent_report_delivered(&[]);
}

#[test]
fn sweep_batches_a_joined_subagent_report_and_cancels_it_after_claim() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[true]);
    let mut human = digest.clone();
    human.message_id = fixed_message_id(1);
    human.enqueued_at = digest.enqueued_at - jiff::SignedDuration::from_secs(1);
    human.sender = MessageSender::Human;
    human.text = "ordinary prompt".to_owned();
    human.channel = None;
    queue_messages(&env, &[&human, &digest]);

    let trace_log = env.project_root.join("zellij-report-human-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "sweep"]),
        "sweep human ahead of joined digest",
    );
    assert_text_then_enter(&trace_log, &user_message(&human.text));
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("\taction\twrite\t"))
            .count(),
        2,
        "only the human paste and Enter: {lines:?}"
    );
    let sent = message_by_id(&env, &human.message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.batch_id, None, "a lone survivor is no batch");
    let history = env.store().list_message_history().expect("history");
    let canceled = history
        .iter()
        .find(|row| row.message_id == digest.message_id)
        .expect("joined digest canceled after claim");
    assert_eq!(canceled.status, MessageStatus::Canceled);
    assert_eq!(canceled.attempts, 1, "claimed beside the human prompt");
    assert_eq!(canceled.last_sent_at, None);
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.canceled"
                && event.params_value()["message_id"] == digest.message_id.as_str()
                && event.params_value()["reason"] == "joined before delivery")
    );
    submit_subagent_report_prompt(&env, &user_message(&human.text));
    assert!(env.store().list_message_history().expect("history").iter().any(|row|
        row.message_id == human.message_id && row.status == MessageStatus::Delivered
    ));
}

#[test]
fn delivery_cancels_a_joined_digest_follower_and_pastes_the_survivors() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[true]);
    let human = |id: u64, text: &str| {
        let mut record = digest.clone();
        record.message_id = fixed_message_id(id);
        record.sender = MessageSender::Human;
        record.text = text.to_owned();
        record.channel = None;
        record
    };
    let head = human(1, "before the report");
    let tail = human(3, "after the report");
    queue_messages(&env, &[&head, &digest, &tail]);

    let trace_log = env.project_root.join("zellij-report-survivors-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                head.message_id.as_str(),
            ]),
        "deliver a batch holding a joined digest",
    );
    let prompt = format!(
        "{}\n\n{}",
        user_message(&head.text),
        user_message(&tail.text)
    );
    assert_text_then_enter(&trace_log, &prompt);
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_paste(line, &prompt)).count(),
        1,
        "{lines:?}"
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
    for message in [&head, &tail] {
        let sent = message_by_id(&env, &message.message_id);
        assert_eq!(sent.status, MessageStatus::Sent);
        assert_eq!(sent.batch_id, Some(head.message_id.clone()));
    }
    let history = env.store().list_message_history().expect("history");
    let canceled = history
        .iter()
        .find(|row| row.message_id == digest.message_id)
        .expect("joined digest canceled after claim");
    assert_eq!(canceled.status, MessageStatus::Canceled);
    assert_eq!(canceled.attempts, 1);
    assert_eq!(canceled.last_sent_at, None);
}

#[test]
fn delivery_releases_a_batch_when_its_digest_follower_cannot_scan_runs() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[false]);
    let mut human = digest.clone();
    human.message_id = fixed_message_id(1);
    human.sender = MessageSender::Human;
    human.text = "ahead of the report".to_owned();
    human.channel = None;
    queue_messages(&env, &[&human, &digest]);
    let store = env.store();
    let run = rimz::harness::run::list(store.paths()).unwrap().remove(0);
    let path = store.paths().runs_dir.join(format!("{}.json", run.run_id));
    std::fs::write(&path, b"{not a run}\n").unwrap();

    let trace_log = env
        .project_root
        .join("zellij-report-follower-scan-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                human.message_id.as_str(),
            ]),
        "deliver a batch whose digest cannot scan runs",
    );
    assert_no_report_pane_write(&trace_log);
    for message in [&human, &digest] {
        let queued = message_by_id(&env, &message.message_id);
        assert_eq!(queued.status, MessageStatus::Queued, "{}", message.text);
        assert_eq!(queued.attempts, 0, "{}", message.text);
        assert_eq!(queued.last_attempt_at, None, "{}", message.text);
        assert_eq!(queued.last_sent_at, None, "{}", message.text);
        assert_eq!(queued.batch_id, None, "{}", message.text);
        assert!(
            queued
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("cannot check or settle joined runs")),
            "{queued:?}"
        );
    }
}

#[test]
fn sweep_does_not_send_subagent_report_when_run_scan_fails() {
    let (env, digest, pane_fixture) = subagent_report_fixture(&[true]);
    queue_messages(&env, &[&digest]);
    let store = env.store();
    let runs = rimz::harness::run::list(store.paths()).expect("seeded runs");
    let path = store
        .paths()
        .runs_dir
        .join(format!("{}.json", runs[0].run_id));
    std::fs::write(path, b"{not a run}\n").expect("corrupt run record");
    let trace_log = env.project_root.join("zellij-report-scan-error-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "sweep"]),
        "sweep with unreadable run",
    );
    assert_no_report_pane_write(&trace_log);
    let queued = message_by_id(&env, &digest.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0);
    assert_eq!(queued.last_sent_at, None);
}

fn subagent_report_fixture(joined: &[bool]) -> (Env, MessageRecord, PathBuf) {
    use rimz::harness::run;
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-report", "feature-report", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-report",
            "worktree_branch": "feature-report",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let store = env.store();
    let snapshot = store.snapshot_cached().expect("snapshot");
    let parent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-report")
        .expect("parent");
    let mut digest = MessageRecord::new(
        env.workspace_id.clone(),
        parent,
        "@first completed: first result\n@second completed: second result".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(parent.lane_name())
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::SubagentReport,
    })
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    digest.message_id = fixed_message_id(2);
    let at = jiff::Timestamp::from_second(1_000).expect("fixed timestamp");
    for (index, joined) in joined.iter().enumerate() {
        let mut record = RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            rimz::agents::PermissionMode::Auto,
            "child task".to_owned(),
            env.project_root.clone(),
        );
        record.agent_id = Some(AgentSessionId::from(format!("child-{index}")));
        record.subagent = true;
        record.status = RunStatus::Completed;
        record.started_at = at;
        record.updated_at = at;
        record.completed_at = Some(at);
        record.joined_at = joined.then_some(at);
        record.report_message_id = Some(digest.message_id.clone());
        run::create(store.paths(), &record).expect("seed completed run");
    }
    (env, digest, pane_fixture)
}

fn assert_joined_subagent_report_canceled(deliver: bool) {
    for notice in [
        HarnessNotice::SubagentReport,
        HarnessNotice::AgentReport,
        HarnessNotice::TeamReport,
    ] {
        let (env, mut digest, pane_fixture) = subagent_report_fixture(&[true]);
        digest.sender = MessageSender::Harness { notice };
        queue_messages(&env, &[&digest]);
        let trace_log = env.project_root.join("zellij-report-cancel-trace.log");
        let mut command = traced_rimz(&env, &trace_log);
        command
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0");
        if deliver {
            command.args([
                "message",
                "deliver",
                "--message-id",
                digest.message_id.as_str(),
            ]);
        } else {
            command.args(["message", "sweep"]);
        }
        run_success(&mut command, "consume joined digest");
        assert_subagent_report_canceled(&env, &digest, &trace_log);
    }
}

fn assert_no_report_pane_write(trace_log: &Path) {
    let lines = trace_lines(trace_log);
    assert!(
        lines
            .iter()
            .all(|line| !line.contains("\taction\twrite\t")
                && !line.contains("\taction\twrite-chars\t")),
        "no paste or Enter: {lines:?}"
    );
}

fn assert_subagent_report_canceled(env: &Env, digest: &MessageRecord, trace_log: &Path) {
    assert_no_report_pane_write(trace_log);
    assert!(
        env.store()
            .list_messages()
            .expect("live queue")
            .iter()
            .all(|row| row.message_id != digest.message_id)
    );
    let history = env.store().list_message_history().expect("history");
    let row = history
        .iter()
        .find(|row| row.message_id == digest.message_id)
        .expect("canceled digest in history");
    assert_eq!(row.status, MessageStatus::Canceled);
    assert_eq!(row.attempts, 0);
    assert_eq!(row.last_sent_at, None);
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.canceled"
                && event.params_value()["message_id"] == digest.message_id.as_str()
                && event.params_value()["reason"] == "joined before delivery")
    );
}

fn assert_subagent_report_delivered(joined: &[bool]) {
    let (env, digest, pane_fixture) = subagent_report_fixture(joined);
    queue_messages(&env, &[&digest]);
    let trace_log = env.project_root.join("zellij-report-deliver-trace.log");
    run_success(
        traced_rimz(&env, &trace_log)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "sweep"]),
        "sweep unconsumed digest",
    );
    let prompt = format!(
        "Type: SUBAGENT_REPORT\nFrom: @rimz\nContent:\n{}",
        digest.text
    );
    assert_text_then_enter(&trace_log, &prompt);
    assert_eq!(
        message_by_id(&env, &digest.message_id).status,
        MessageStatus::Sent
    );
    submit_subagent_report_prompt(&env, &prompt);
    assert!(env.store().list_messages().expect("live queue").is_empty());
    assert!(
        env.store()
            .list_message_history()
            .expect("history")
            .iter()
            .any(
                |row| row.message_id == digest.message_id && row.status == MessageStatus::Delivered
            )
    );
}

fn submit_subagent_report_prompt(env: &Env, prompt: &str) {
    run_hook(
        env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-report",
            "prompt": prompt,
            "worktree_branch": "feature-report",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
}

#[test]
fn sweep_does_not_claim_command_acknowledged_after_idle_snapshot() {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-sweep-ack",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        },
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = &snapshot.agents[0];
    assert_eq!(agent.status, rimz::agents::AgentStatus::Idle);
    let mut prompt = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "start a turn".to_owned(),
        DeliveryGate::Done,
    );
    prompt.message_id = fixed_message_id(1);
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command);
    command.message_id = fixed_message_id(2);
    queue_messages(&env, &[&prompt, &command]);
    store
        .record_sent_batch(std::slice::from_ref(&prompt), "rimz-test")
        .unwrap();
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let after_snapshot = DeliveryRendezvous::new(&env, "sweep-snapshot");
    let trace = env.project_root.join("sweep-ack-trace.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "600000")
        .env("RIMZ_TEST_SWEEP_AFTER_SNAPSHOT", &after_snapshot.path)
        .args(["message", "sweep"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = after_snapshot.arrive();
    append_lifecycle(
        &env,
        "claude",
        "UserPromptSubmit",
        "sess-sweep-ack",
        LifecycleSignal::TurnStarted { turn_id: None },
        |_| {},
    );
    assert_eq!(
        store.snapshot_cached().unwrap().agents[0].status,
        rimz::agents::AgentStatus::Running
    );
    assert_eq!(
        store
            .confirm_delivered_for_card(
                &prompt.kind,
                &prompt.agent_id,
                prompt.agent_name.as_deref(),
                rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
                "rimz-test",
            )
            .unwrap()
            .len(),
        1
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let queued = message_by_id(&env, &command.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.attempts, 0, "the sweep must not claim mid-turn");
    assert_eq!(queued.last_attempt_at, None);
    assert_no_report_pane_write(&trace);
}

#[test]
fn sweep_delivers_a_record_enqueued_after_its_first_queue_read() {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-sweep-late",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        },
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = &snapshot.agents[0];
    assert_eq!(agent.status, rimz::agents::AgentStatus::Idle);
    let mut prompt = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "arrived mid-sweep".to_owned(),
        DeliveryGate::Done,
    );
    prompt.message_id = fixed_message_id(1);
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let after_snapshot = DeliveryRendezvous::new(&env, "sweep-snapshot");
    let trace = env.project_root.join("sweep-late-trace.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_TEST_SWEEP_AFTER_SNAPSHOT", &after_snapshot.path)
        .args(["message", "sweep"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = after_snapshot.arrive();
    queue_messages(&env, &[&prompt]);
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let sent = message_by_id(&env, &prompt.message_id);
    assert_eq!(sent.status, MessageStatus::Sent, "{output:?}");
}

#[test]
fn sweep_requeues_unconfirmed_send_now_message_and_redelivers() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-reconcile", "feature-reconcile", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-reconcile",
            "worktree_branch": "feature-reconcile",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let first_trace = env.project_root.join("zellij-reconcile-first-trace.log");
    let out = run_success(
        traced_rimz(&env, "zellij-reconcile-first-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "recover me"]),
        "send-now message",
    );
    let message_id = sent_id_from_stdout(&env, &out.stdout);
    assert_text_then_enter(&first_trace, &user_message("recover me"));
    let first_last_sent_at =
        message_by_id(&env, &MessageId::parse(&message_id).expect("message id"))
            .last_sent_at
            .expect("first send timestamp");

    let second_trace = env.project_root.join("zellij-reconcile-second-trace.log");
    run_success(
        traced_rimz(&env, "zellij-reconcile-second-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "message sweep",
    );
    assert_text_then_enter(&second_trace, &user_message("recover me"));

    let sent = env
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| message.message_id.as_str() == message_id)
        .expect("redelivered message");
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(
        sent.attempts, 2,
        "fresh and redelivery claims count attempts"
    );
    assert_eq!(sent.unconfirmed_sends, 1);
    assert!(
        sent.last_sent_at.is_some_and(|at| at >= first_last_sent_at),
        "redelivery stamps the latest pane write"
    );

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-reconcile",
            "prompt": user_message("recover me"),
            "worktree_branch": "feature-reconcile",
        }),
        pane_env,
    );
    assert!(
        env.store()
            .list_messages()
            .expect("messages")
            .into_iter()
            .all(|message| message.message_id.as_str() != message_id),
        "delivered message self-cleans from the live queue"
    );
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.delivered"),
        "delivery confirmation records a terminal event"
    );
}

#[test]
fn sweep_holds_unconfirmed_prompt_while_resumed_codex_starts() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("codex");
    for event in ["SessionStart", "rimz.agent-resumed"] {
        append_lifecycle(
            &env,
            "codex",
            event,
            "sess-starting",
            LifecycleSignal::Registered,
            |observation| {
                observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_3"));
            },
        );
    }
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);
    let trace = env.project_root.join("starting-reconcile.log");
    // The send waits out the provider-start hold's short window, so it writes the pane at once.
    let start_hold = Duration::from_millis(500);
    std::thread::sleep(start_hold);
    let output = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env(
                "RIMZ_MESSAGE_DELIVERY_WINDOW_MS",
                start_hold.as_millis().to_string(),
            )
            .args(["message", "@codex", "--", "start once"]),
        "send to starting Codex",
    );
    let message_id = MessageId::parse(&sent_id_from_stdout(&env, &output.stdout)).unwrap();
    assert_text_then_keys(&trace, &user_message("start once"), &["9"]);
    let sent = message_by_id(&env, &message_id);
    let window = Duration::from_secs(5);
    std::thread::sleep(
        (sent.last_sent_at.unwrap() + window)
            .duration_since(jiff::Timestamp::now())
            .try_into()
            .unwrap_or_default(),
    );

    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "5000")
            .args(["message", "sweep"]),
        "sweep starting Codex",
    );

    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_paste(line, &user_message("start once")))
            .count(),
        1,
        "a startup draft must not receive a second paste"
    );
    let held = message_by_id(&env, &message_id);
    assert_eq!(held.status, MessageStatus::Sent);
    assert_eq!(held.unconfirmed_sends, 0);
    assert_eq!(held.attempts, sent.attempts);
    assert_eq!(held.last_sent_at, sent.last_sent_at);
    assert_eq!(held.last_error, None);
    assert!(held.retry_after.is_some());

    run_hook_for_owner(
        &env,
        "codex",
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-starting",
            "prompt": user_message("start once"),
        }),
        &[("ZELLIJ_PANE_ID", "3")],
        env.agent_owner_pid(),
    );
    let delivered = env
        .store()
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == message_id)
        .expect("delivered startup prompt");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert_eq!(delivered.unconfirmed_sends, 0);
    assert_eq!(delivered.last_error, None);
}

#[test]
fn sweep_holds_unconfirmed_prompt_while_ingress_is_pending() {
    use rimz::disk::lock::{SharedAppendLock, WorkspaceLock};
    use rimz::store::ingress::{self, HookIngress};

    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-ingress", "feature-ingress", pane_env);
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-ingress"}),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("ingress-reconcile.log");
    let output = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "hold me"]),
        "send message",
    );
    let message_id = MessageId::parse(&sent_id_from_stdout(&env, &output.stdout)).unwrap();
    assert_text_then_enter(&trace, &user_message("hold me"));
    let store = env.store();
    let runtime = store.runtime_paths();
    let spawn = WorkspaceLock::acquire(&runtime.hook_drainer_spawn_lock()).unwrap();
    if let Ok(mut socket) =
        std::os::unix::net::UnixStream::connect(runtime.hook_drainer_socket_path())
    {
        writeln!(
            socket,
            "{}",
            json!({"through": 0, "reply_for": null, "stop": true})
        )
        .unwrap();
    }
    let lifetime = WorkspaceLock::acquire(&runtime.hook_drainer_lock()).unwrap();
    let mut captured = env
        .hook_command("claude")
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    captured.insert("RIMZ_AGENT_PID".into(), env.agent_owner_pid().to_string());
    captured.insert("RIMZ_WORKSPACE_ID".into(), env.workspace_id.to_string());
    captured.insert(
        "RIMZ_PROJECT_ROOT".into(),
        env.project_root.display().to_string(),
    );
    captured.insert("ZELLIJ_PANE_ID".into(), "3".into());
    let sent_at = message_by_id(&env, &message_id).last_sent_at.unwrap();
    let frame = HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: rimz::ids::EventId::new(),
        ts: sent_at,
        source: AgentKind::new_unchecked("claude"),
        event: Some("UserPromptSubmit".into()),
        payload: json!({"session_id": "sess-ingress", "prompt": user_message("hold me")})
            .to_string(),
        cwd: env.project_root.clone(),
        hook_pid: std::process::id(),
        env: captured,
    };
    {
        let lock = SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
        ingress::append(store.paths(), &frame, &lock).unwrap();
    }
    let window = std::time::Duration::from_millis(500);
    std::thread::sleep(
        (sent_at + window)
            .duration_since(jiff::Timestamp::now())
            .try_into()
            .unwrap_or_default(),
    );
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "500")
            .args(["message", "sweep"]),
        "sweep pending ingress",
    );
    assert_eq!(message_by_id(&env, &message_id).status, MessageStatus::Sent);
    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_paste(line, &user_message("hold me")))
            .count(),
        1
    );
    drop(lifetime);
    drop(spawn);
    run_success(
        env.rimz()
            .args(["hooks", "drain", "--once", "--project-root"])
            .arg(&env.project_root),
        "drain confirmation",
    );
    let delivered = store
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == message_id)
        .expect("delivered record in history");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_paste(line, &user_message("hold me")))
            .count(),
        1
    );
}

#[test]
fn sweep_holds_unconfirmed_prompt_while_compaction_bracket_is_open() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(
        &env,
        "sess-compact-reconcile",
        "feature-compact-reconcile",
        pane_env,
    );
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-compact-reconcile",
            "worktree_branch": "feature-compact-reconcile",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let first_trace = env
        .project_root
        .join("zellij-compact-reconcile-first-trace.log");
    let out = run_success(
        traced_rimz(&env, "zellij-compact-reconcile-first-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "hold me"]),
        "send-now message",
    );
    let message_id = MessageId::parse(&sent_id_from_stdout(&env, &out.stdout)).expect("message id");
    assert_text_then_enter(&first_trace, &user_message("hold me"));

    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-compact-reconcile")),
        LifecycleSignal::Compacting,
    );
    observation.worktree_branch = Some("feature-compact-reconcile".to_owned());
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
    let mut event = EventEnvelope::agent_lifecycle(
        workspace.workspace_id,
        workspace.session_name,
        "claude",
        "PreCompact",
        &observation,
    );
    event.timestamp =
        jiff::Timestamp::now() - jiff::SignedDuration::from_secs(COMPACTING_WINDOW_SECS + 60);
    env.store()
        .append_event(&event)
        .expect("append old compaction start");

    let second_trace = env
        .project_root
        .join("zellij-compact-reconcile-second-trace.log");
    run_success(
        traced_rimz(&env, "zellij-compact-reconcile-second-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "message sweep",
    );
    assert_eq!(
        trace_lines(&second_trace)
            .iter()
            .filter(|line| is_paste(line, &user_message("hold me")))
            .count(),
        0,
        "sweep must not paste another copy during compaction"
    );
    let held = message_by_id(&env, &message_id);
    assert_eq!(held.status, MessageStatus::Sent);
    assert_eq!(held.unconfirmed_sends, 0);
    assert_eq!(
        env.read_events()
            .iter()
            .filter(|event| {
                event.method == "message.queued"
                    && event.params_value()["reason"].as_str() == Some("reconcile")
            })
            .count(),
        0
    );

    run_success(
        env.rimz()
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["gc", "--older-than", "24h"]),
        "gc during compaction",
    );
    let held = message_by_id(&env, &message_id);
    assert_eq!(held.status, MessageStatus::Sent);
    assert_eq!(held.unconfirmed_sends, 0);
    assert_eq!(
        env.read_events()
            .iter()
            .filter(|event| {
                event.method == "message.queued"
                    && event.params_value()["reason"].as_str() == Some("reconcile")
            })
            .count(),
        0
    );

    run_hook(
        &env,
        json!({
            "hook_event_name": "PostCompact",
            "session_id": "sess-compact-reconcile",
            "trigger": "manual",
            "worktree_branch": "feature-compact-reconcile",
        }),
        pane_env,
    );
    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-compact-reconcile",
            "prompt": user_message("hold me"),
            "worktree_branch": "feature-compact-reconcile",
        }),
        pane_env,
    );
    assert!(env.store().list_messages().expect("messages").is_empty());
    assert_eq!(
        env.read_events()
            .iter()
            .filter(|event| event.method == "message.delivered")
            .count(),
        1
    );
    assert_eq!(
        [first_trace, second_trace]
            .iter()
            .flat_map(|trace| trace_lines(trace))
            .filter(|line| is_paste(line, &user_message("hold me")))
            .count(),
        1
    );
}

#[test]
fn mixed_submit_confirms_record_and_never_resends() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-mixed", "feature-mixed", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "sess-mixed",
            "tool_name": "AskUserQuestion",
            "tool_input": { "questions": [{ "question": "Continue?" }] },
            "worktree_branch": "feature-mixed",
        }),
        pane_env,
    );
    assert_eq!(env.snapshot_json()["agents"][0]["status"], "waiting");
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let queued_trace = env.project_root.join("zellij-mixed-queued-trace.log");
    let queued = run_success(
        traced_rimz(&env, "zellij-mixed-queued-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "report body"]),
        "queue while question is open",
    );
    let message_id =
        MessageId::parse(&queued_id_from_stdout(&env, &queued.stdout)).expect("message id");
    assert!(trace_lines(&queued_trace).is_empty());
    assert_eq!(
        message_by_id(&env, &message_id).status,
        MessageStatus::Queued
    );

    // The Stop's own detached `message deliver` is the delivery under test.
    let sent_trace = env.project_root.join("zellij-mixed-sent-trace.log");
    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-mixed",
            "worktree_branch": "feature-mixed",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            (
                "RIMZ_TEST_ZELLIJ_LOG",
                sent_trace.to_str().expect("trace path"),
            ),
            (
                "RIMZ_TEST_PANE_LIST",
                pane_fixture.to_str().expect("pane fixture path"),
            ),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&sent_trace, &user_message("report body"));
    assert_text_then_enter(&sent_trace, &user_message("report body"));
    let sent = message_by_id(&env, &message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 1);

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-mixed",
            "prompt": format!("{}do you still", user_message("report body")),
            "worktree_branch": "feature-mixed",
        }),
        pane_env,
    );
    assert!(
        env.store()
            .list_messages()
            .expect("messages")
            .iter()
            .all(|message| message.message_id != message_id)
    );
    let delivered = env
        .store()
        .list_message_history()
        .expect("history")
        .into_iter()
        .find(|message| message.message_id == message_id)
        .expect("delivered prompt");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert_eq!(delivered.unconfirmed_sends, 0);
    let delivered_event = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.delivered"
                && event.params_value()["message_id"] == message_id.as_str()
        })
        .expect("delivered event");
    assert!(
        delivered_event.params_value()["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("12 stray bytes after"))
    );
    let entries = rimz::transcript::read_all(env.store().paths()).expect("transcript");
    let attributed = entries
        .iter()
        .find(|entry| entry.message_id.as_ref() == Some(&message_id))
        .expect("attributed message");
    assert_eq!(attributed.text, "report body");
    let direct = entries
        .iter()
        .find(|entry| entry.text == "do you still")
        .expect("direct composer input");
    assert_eq!(direct.message_id, None);

    let sweep_trace = env.project_root.join("zellij-mixed-sweep-trace.log");
    run_success(
        traced_rimz(&env, "zellij-mixed-sweep-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "sweep after mixed acknowledgement",
    );
    assert!(trace_lines(&sweep_trace).is_empty());
}

#[test]
fn script_question_holds_the_seat_through_a_parked_stop_until_answered() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-script-ask", "feature-script-ask", pane_env);
    let ask_call = "repl_0b1b5c5d-a88e-4519-8249-979062803622";
    run_hook(
        &env,
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "sess-script-ask",
            "tool_name": "AskUserQuestion",
            "tool_use_id": ask_call,
            "tool_input": { "questions": [{ "question": "Continue?" }] },
            "worktree_branch": "feature-script-ask",
        }),
        pane_env,
    );
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-script-ask",
            "background_tasks": [{"id": "script-6", "status": "running"}],
            "worktree_branch": "feature-script-ask",
        }),
        pane_env,
    );
    let held = env.snapshot_json();
    assert_eq!(held["agents"][0]["status"], "waiting", "{}", held["agents"]);

    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let queued_trace = env.project_root.join("zellij-script-ask-queued-trace.log");
    let queued = run_success(
        traced_rimz(&env, "zellij-script-ask-queued-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "team stalled"]),
        "queue while the script's question is open",
    );
    let message_id =
        MessageId::parse(&queued_id_from_stdout(&env, &queued.stdout)).expect("message id");
    let parked = message_by_id(&env, &message_id);
    assert_eq!(parked.gate, DeliveryGate::Done);
    assert_eq!(parked.status, MessageStatus::Queued);
    assert!(trace_lines(&queued_trace).is_empty());

    run_hook(
        &env,
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-script-ask",
            "tool_name": "AskUserQuestion",
            "tool_use_id": ask_call,
            "tool_input": { "questions": [{ "question": "Continue?" }] },
            "worktree_branch": "feature-script-ask",
        }),
        pane_env,
    );
    let released = env.snapshot_json();
    assert_eq!(
        released["agents"][0]["status"], "running",
        "{}",
        released["agents"]
    );

    // The answered script's turn ends, and that Stop's own detached `message deliver`
    // is the delivery under test.
    let sent_trace = env.project_root.join("zellij-script-ask-sent-trace.log");
    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-script-ask",
            "worktree_branch": "feature-script-ask",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            (
                "RIMZ_TEST_ZELLIJ_LOG",
                sent_trace.to_str().expect("trace path"),
            ),
            (
                "RIMZ_TEST_PANE_LIST",
                pane_fixture.to_str().expect("pane fixture path"),
            ),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&sent_trace, &user_message("team stalled"));
    assert_eq!(message_by_id(&env, &message_id).status, MessageStatus::Sent);
}

/// Typed feedback rejects the card with no hook, so a parked Stop must read the call's own
/// result: holding the ask here would leave the seat Waiting on a card that is gone.
#[test]
fn parked_stop_releases_a_question_its_transcript_already_answered() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-rejected", "feature-rejected", pane_env);
    let transcript = env.project_root.join("rejected-transcript.jsonl");
    std::fs::write(&transcript, "").expect("empty transcript");
    run_hook(
        &env,
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "sess-rejected",
            "transcript_path": transcript,
            "tool_name": "AskUserQuestion",
            "tool_use_id": "toolu_ask",
            "tool_input": { "questions": [{ "question": "Continue?" }] },
            "worktree_branch": "feature-rejected",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let queued = run_success(
        traced_rimz(&env, "zellij-rejected-queued-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "@claude", "--", "after rejection"]),
        "queue while the question is open",
    );
    let message_id =
        MessageId::parse(&queued_id_from_stdout(&env, &queued.stdout)).expect("message id");
    assert_eq!(message_by_id(&env, &message_id).gate, DeliveryGate::Done);

    let rejected = json!({
        "type": "user",
        "timestamp": jiff::Timestamp::now().to_string(),
        "toolDenialKind": "user-rejected",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_ask",
                "is_error": true,
                "content": "The user doesn't want to proceed with this tool use. \
                    To tell you how to proceed, the user said:\nuse the other route",
            }],
        },
    });
    let reply = json!({
        "type": "assistant",
        "timestamp": jiff::Timestamp::now().to_string(),
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "Understood." }] },
    });
    std::fs::write(&transcript, format!("{rejected}\n{reply}\n")).expect("write rejection");

    // The Stop's own detached `message deliver` is the delivery under test.
    let sent_trace = env.project_root.join("zellij-rejected-sent-trace.log");
    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-rejected",
            "transcript_path": transcript,
            "background_tasks": [{"id": "shell-1", "status": "running"}],
            "worktree_branch": "feature-rejected",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            (
                "RIMZ_TEST_ZELLIJ_LOG",
                sent_trace.to_str().expect("trace path"),
            ),
            (
                "RIMZ_TEST_PANE_LIST",
                pane_fixture.to_str().expect("pane fixture path"),
            ),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
        ],
    );
    let agent = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert_eq!(agent.status, rimz::agents::AgentStatus::Running);
    assert_eq!(agent.phase, rimz::agents::TurnPhase::Parked);
    assert!(agent.open_ask.is_none());
    wait_for_text_then_enter(&sent_trace, &user_message("after rejection"));
}

#[test]
fn sweep_starts_drainer_for_pending_confirmation() {
    recover_pending_confirmation(&["message", "sweep"]);
}

#[test]
fn gc_starts_drainer_for_pending_confirmation() {
    recover_pending_confirmation(&["gc"]);
}

fn recover_pending_confirmation(recovery_command: &[&str]) {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[
        ("ZELLIJ_PANE_ID", "3"),
        ("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "50"),
    ];
    let owner_pid = env.agent_owner_pid();
    register_running_agent_owned_by(
        &env,
        "claude",
        "sess-ingress-recovery",
        "feature-ingress-recovery",
        pane_env,
        owner_pid,
    );
    run_hook_for_owner(
        &env,
        "claude",
        json!({
            "hook_event_name": "Stop", "session_id": "sess-ingress-recovery",
            "worktree_branch": "feature-ingress-recovery",
        }),
        pane_env,
        owner_pid,
    );
    let store = env.store();
    // The setup hooks' detached drainer can outlive the lock's 30 s acquire under suite load.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let lifetime = loop {
        if let Some(lock) =
            rimz::disk::lock::WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
                .unwrap()
        {
            break lock;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "setup drainer never exited"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let sent = run_success(
        traced_rimz(&env, "ingress-recovery-send-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "arrived once"]),
        "send prompt",
    );
    assert_text_then_enter(
        &env.project_root.join("ingress-recovery-send-trace.log"),
        &user_message("arrived once"),
    );
    let message_id = MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).unwrap();
    let last_sent_at = message_by_id(&env, &message_id).last_sent_at.unwrap();
    let mut command = env.hook_command("claude");
    scrub_launch_identity(&mut command);
    command.envs([
        ("ZELLIJ_PANE_ID", "3".to_owned()),
        ("RIMZ_AGENT_PID", owner_pid.to_string()),
        ("RIMZ_WORKSPACE_ID", env.workspace_id.to_string()),
        ("RIMZ_PROJECT_ROOT", env.project_root.display().to_string()),
    ]);
    crate::common::append_frame(
        &env,
        rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::ids::EventId::new(),
            ts: last_sent_at,
            source: AgentKind::new_unchecked("claude"),
            event: Some("UserPromptSubmit".into()),
            payload: json!({
                "session_id": "sess-ingress-recovery", "prompt": user_message("arrived once"),
                "worktree_branch": "feature-ingress-recovery",
            })
            .to_string(),
            cwd: env.project_root.clone(),
            hook_pid: std::process::id(),
            env: command
                .get_envs()
                .filter_map(|(key, value)| {
                    value.map(|value| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    })
                })
                .collect(),
        },
    );
    std::thread::sleep(
        (last_sent_at + Duration::from_millis(500))
            .duration_since(jiff::Timestamp::now())
            .try_into()
            .unwrap_or_default(),
    );
    drop(lifetime);
    assert!(!store.runtime_paths().hook_drainer_socket_path().exists());
    run_success(
        traced_rimz(&env, "ingress-recovery-recovery-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "500")
            .args(recovery_command),
        "recover pending confirmation without a drainer",
    );
    wait_for_message_event(&env, "message.delivered", Duration::from_secs(30));
    let delivered = store
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == message_id)
        .unwrap();
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert_eq!(delivered.unconfirmed_sends, 0);
    assert!(trace_lines(&env.project_root.join("ingress-recovery-recovery-trace.log")).is_empty());
}

#[test]
fn late_ack_after_reconcile_window_still_settles_without_resend() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(
        &env,
        "sess-unbounded-ack",
        "feature-unbounded-ack",
        pane_env,
    );
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-unbounded-ack",
            "worktree_branch": "feature-unbounded-ack",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let sent_trace = env.project_root.join("zellij-unbounded-ack-sent-trace.log");
    let sent = run_success(
        traced_rimz(&env, "zellij-unbounded-ack-sent-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "arrived once"]),
        "send prompt",
    );
    let message_id =
        MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).expect("message id");
    assert_text_then_enter(&sent_trace, &user_message("arrived once"));
    let last_sent_at = message_by_id(&env, &message_id)
        .last_sent_at
        .expect("send timestamp");

    let empty_panes = env.write_pane_fixture(&[]);
    let requeue_trace = env
        .project_root
        .join("zellij-unbounded-ack-requeue-trace.log");
    run_success(
        traced_rimz(&env, "zellij-unbounded-ack-requeue-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &empty_panes)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "requeue unconfirmed prompt",
    );
    assert!(trace_lines(&requeue_trace).is_empty());
    let queued = message_by_id(&env, &message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.unconfirmed_sends, 1);
    assert_eq!(queued.last_sent_at, Some(last_sent_at));

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-unbounded-ack",
            "prompt": user_message("arrived once"),
            "worktree_branch": "feature-unbounded-ack",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0"),
        ],
    );
    assert!(
        env.store()
            .list_messages()
            .expect("messages")
            .iter()
            .all(|message| message.message_id != message_id)
    );
    assert!(
        env.store()
            .list_message_history()
            .expect("history")
            .iter()
            .any(|message| message.message_id == message_id
                && message.status == MessageStatus::Delivered)
    );

    let sweep_trace = env
        .project_root
        .join("zellij-unbounded-ack-sweep-trace.log");
    run_success(
        traced_rimz(&env, "zellij-unbounded-ack-sweep-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep after late acknowledgement",
    );
    assert!(trace_lines(&sweep_trace).is_empty());
}

#[test]
fn shortened_reconcile_window_preserves_prompt_for_late_correlated_ack() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[
        ("ZELLIJ_PANE_ID", "3"),
        ("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "5000"),
    ];
    register_running_agent(&env, "sess-late-ack", "feature-late-ack", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-late-ack",
            "worktree_branch": "feature-late-ack",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let first_trace = env.project_root.join("zellij-late-ack-first-trace.log");
    let sent = run_success(
        traced_rimz(&env, "zellij-late-ack-first-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@claude", "--", "arrived once"]),
        "send prompt",
    );
    let message_id =
        MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).expect("message id");
    let first_live = env.store().list_messages().expect("messages");
    let first_record = first_live
        .iter()
        .find(|message| message.message_id == message_id)
        .expect("sent prompt");
    let last_sent_at = first_record.last_sent_at.expect("send timestamp");
    assert_text_then_enter(&first_trace, &user_message("arrived once"));

    std::thread::sleep(Duration::from_millis(5_100));
    let empty_panes = env.write_pane_fixture(&[]);
    let retry_trace = env.project_root.join("zellij-late-ack-retry-trace.log");
    run_success(
        traced_rimz(&env, "zellij-late-ack-retry-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &empty_panes)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "5000")
            .args(["message", "sweep"]),
        "requeue unconfirmed prompt",
    );
    assert!(trace_lines(&retry_trace).is_empty());
    let live = env.store().list_messages().expect("messages");
    let queued = live
        .iter()
        .find(|message| message.message_id == message_id)
        .expect("requeued prompt");
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(queued.unconfirmed_sends, 1);
    assert_eq!(queued.last_sent_at, Some(last_sent_at));

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-late-ack",
            "prompt": user_message("arrived once"),
            "worktree_branch": "feature-late-ack",
        }),
        pane_env,
    );

    assert!(
        env.store()
            .list_messages()
            .expect("messages")
            .iter()
            .all(|message| message.message_id != message_id)
    );
    let delivered = env
        .store()
        .list_message_history()
        .expect("history")
        .into_iter()
        .find(|message| message.message_id == message_id)
        .expect("delivered prompt");
    assert_eq!(delivered.status, MessageStatus::Delivered);
}

#[test]
fn send_now_write_failure_leaves_queued_record_for_sweep_retry() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-send-fail", "feature-send-fail", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-send-fail",
            "worktree_branch": "feature-send-fail",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);

    let out = traced_rimz(&env, "zellij-send-fail-trace.log")
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_ZELLIJ_MODE", "fail-write")
        .args(["message", "@claude", "--", "retry me"])
        .output()
        .expect("send-now message");
    assert!(
        out.status.success(),
        "send failure should queue, not fail\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let message_id = queued_id_from_stdout(&env, &out.stdout);
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message_id.as_str(), message_id);
    assert_eq!(pending[0].status, MessageStatus::Queued);
    assert_eq!(pending[0].attempts, 1);
    assert_eq!(pending[0].last_attempt_at, None);
    assert!(pending[0].last_error.is_some(), "send error is recorded");
    assert_eq!(pending[0].pane_id, None, "retry re-resolves a fresh pane");

    let retry_trace = env.project_root.join("zellij-send-retry-trace.log");
    run_success(
        traced_rimz(&env, "zellij-send-retry-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "message sweep",
    );
    assert_text_then_enter(&retry_trace, &user_message("retry me"));
    let sent = env
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| message.message_id.as_str() == message_id)
        .expect("retried message");
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 2);
}

#[test]
fn fresh_claim_is_sent_when_its_recovery_wake_cannot_be_registered() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(
        &env,
        "sess-broken-wake",
        "broken-wake",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-broken-wake", "worktree_branch": "broken-wake"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    std::fs::create_dir(wake_stamp_path(&env)).unwrap();
    let trace = env.project_root.join("broken-wake.log");
    let output = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .args(["message", "@claude", "--", "retry after repair"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(WAKE_REFRESH_WARNING),
        "{output:?}"
    );
    let message = env.store().list_messages().unwrap().remove(0);
    assert_eq!(message.status, MessageStatus::Sent, "{output:?}");
    assert_eq!(message.attempts, 1);
    assert_eq!(message.last_error, None);
    let lines = trace_lines(&trace);
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("retry after repair")))
            .count(),
        1
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
}

#[test]
fn hook_delivery_is_sent_when_its_wake_cannot_be_refreshed() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-hook-broken-wake",
        "hook-broken-wake",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    // Queued through the store after Stop: a Stop with a queued head spawns a
    // detached `message deliver` that would take the claim and the warning from
    // the deliver under test, and a CLI message at the idle agent sends live.
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-hook-broken-wake", "worktree_branch": "hook-broken-wake"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        &snapshot.agents[0],
        "after the turn".to_owned(),
        DeliveryGate::Done,
    );
    env.store().queue_message(&message, "rimz-test").unwrap();
    let message_id = message.message_id.as_str();
    match std::fs::remove_file(wake_stamp_path(&env)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        removed => removed.unwrap(),
    }
    std::fs::create_dir_all(wake_stamp_path(&env)).unwrap();
    let trace = env.project_root.join("hook-broken-wake.log");
    let output = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", message_id]),
        "hook delivery with a broken wake stamp",
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(WAKE_REFRESH_WARNING),
        "{output:?}"
    );
    let message = env.store().list_messages().unwrap().remove(0);
    assert_eq!(message.status, MessageStatus::Sent, "{output:?}");
    let lines = trace_lines(&trace);
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("after the turn")))
            .count(),
        1
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
}

#[test]
fn fresh_boundary_send_parks_when_another_sender_claims_after_its_read() {
    assert_fresh_boundary_send_race(false);
}

#[test]
fn fresh_boundary_send_parks_when_another_sender_sends_after_its_read() {
    assert_fresh_boundary_send_race(true);
}

fn assert_fresh_boundary_send_race(winner_sent: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-send-race", "send-race", pane_env);
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-send-race", "worktree_branch": "send-race"}),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let before_claim = DeliveryRendezvous::new(&env, "fresh-before-claim");
    let before_write = DeliveryRendezvous::new(&env, "winner-before-write");
    let trace = env.project_root.join("fresh-send-race.log");
    let loser = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_FRESH_SEND_BEFORE_CLAIM", &before_claim.path)
        .env("RIMZ_TEST_RENDEZVOUS_HOLD_SECS", "60")
        .args(["message", "@claude", "--", "loser"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release_loser = before_claim.arrive();
    assert!(env.store().list_messages().unwrap().is_empty());
    let winner = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before_write.path)
        .env("RIMZ_TEST_RENDEZVOUS_HOLD_SECS", "60")
        .args(["message", "@claude", "--", "winner"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release_winner = before_write.arrive();
    let mut winner = Some(winner);
    let held = env.store().list_messages().unwrap().remove(0);
    assert_eq!(held.status, MessageStatus::Claimed);
    assert_eq!(held.attempts, 1);
    let winner_output = if winner_sent {
        release_winner.write_all(&[1]).unwrap();
        let output = winner.take().unwrap().wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            message_by_id(&env, &held.message_id).status,
            MessageStatus::Sent
        );
        Some(output)
    } else {
        None
    };
    release_loser.write_all(&[1]).unwrap();
    let loser_output = loser.wait_with_output().unwrap();
    assert!(loser_output.status.success(), "{loser_output:?}");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "sweep"]),
        "sweep while the winner is in flight",
    );
    let winner_output = winner_output.unwrap_or_else(|| {
        release_winner.write_all(&[1]).unwrap();
        let output = winner.take().unwrap().wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    });
    let lines = trace_lines(&trace);
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("winner"))
                || is_paste(line, &user_message("loser")))
            .count(),
        1,
        "only the commit winner may paste"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("winner")))
            .count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("loser")))
            .count(),
        0
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
    let receipt = String::from_utf8_lossy(&loser_output.stdout);
    assert!(
        receipt.contains(&format!("behind {}", held.message_id.shown())),
        "{receipt}"
    );
    assert_eq!(
        String::from_utf8_lossy(&winner_output.stdout).trim(),
        format!(
            "sent to {} ({})",
            named(&env, "sess-send-race", "@claude#send-race"),
            held.message_id.shown()
        )
    );
    let loser_id = MessageId::parse(&queued_id_from_stdout(&env, &loser_output.stdout)).unwrap();
    assert!(loser_id.as_str() > held.message_id.as_str());
    let parked = message_by_id(&env, &loser_id);
    assert_eq!(parked.status, MessageStatus::Queued);
    assert_eq!(parked.attempts, 0);
    assert_eq!(parked.last_attempt_at, None);
    assert_eq!(
        message_by_id(&env, &held.message_id).status,
        MessageStatus::Sent
    );
    let events = env.read_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.method == "message.sent")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.method == "message.queued")
            .count(),
        2
    );
    let wake: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).unwrap()).unwrap();
    assert!(
        wake.is_some(),
        "the parked loser must retain a delivery wake"
    );
}

#[test]
fn fresh_sends_exclude_hook_delivery_before_the_pane_write() {
    for mode in [None, Some("--steer"), Some("--interrupt")] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
        register_running_agent(&env, "sess-fresh-claim", "fresh-claim", pane_env);
        run_hook(
            &env,
            json!({
                "hook_event_name": "Stop", "session_id": "sess-fresh-claim", "worktree_branch": "fresh-claim",
            }),
            pane_env,
        );
        let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
        let before = DeliveryRendezvous::new(&env, "fresh-before-lock");
        let trace = env.project_root.join("fresh-claim.log");
        let mut command = traced_rimz(&env, &trace);
        command
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
            .args(["message"]);
        if let Some(mode) = mode {
            command.arg(mode);
        }
        let child = command
            .args(["@claude", "--", "once"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = before.arrive();
        let held = env.store().list_messages().unwrap().remove(0);
        let wake: Option<jiff::Timestamp> = std::fs::read(wake_stamp_path(&env))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).unwrap());
        run_success(
            traced_rimz(&env, &trace)
                .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
                .env("RIMZ_MESSAGE_SETTLE_MS", "0")
                .args([
                    "message",
                    "deliver",
                    "--message-id",
                    held.message_id.as_str(),
                ]),
            "concurrent hook delivery",
        );
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            wake,
            Some(held.last_attempt_at.unwrap() + Duration::from_secs(15)),
            "fresh claim must arm recovery before waiting for the pane lock"
        );
        let lines = trace_lines(&trace);
        assert_eq!(
            lines
                .iter()
                .filter(|line| is_paste(line, &user_message("once")))
                .count(),
            1,
            "mode {mode:?}: {lines:?}"
        );
        let submit = match mode {
            None => &["13"][..],
            Some(_) => send_now_keys("claude"),
        };
        assert_eq!(keys_after_text(&lines, "once"), submit, "mode {mode:?}");
        assert_eq!(held.status, MessageStatus::Claimed);
        assert_eq!(held.attempts, 1);
        assert_eq!(
            env.read_events()
                .iter()
                .filter(|event| event.method == "message.sent")
                .count(),
            1
        );
    }
}

#[test]
fn expired_fresh_sender_stops_after_sweep_redelivers_its_claim() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-expired-sender", "expired-sender", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop", "session_id": "sess-expired-sender", "worktree_branch": "expired-sender",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let before = DeliveryRendezvous::new(&env, "expired-before-lock");
    let trace = env.project_root.join("expired-sender.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
        .args(["message", "@claude", "--", "once"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    let mut expired = env.store().list_messages().unwrap().remove(0);
    expired.last_attempt_at = Some(jiff::Timestamp::now() - Duration::from_secs(60));
    env.store().queue_message(&expired, "rimz-test").unwrap();
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "recover waiting sender's claim",
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let lines = trace_lines(&trace);
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("once")))
            .count(),
        1,
        "stale sender pasted again: {lines:?}"
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
    assert_eq!(
        env.read_events()
            .iter()
            .filter(|event| event.method == "message.sent")
            .count(),
        1
    );
    let sent = message_by_id(&env, &expired.message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 2);
}

#[test]
fn delivery_releases_remaining_claims_when_a_batch_member_is_canceled_before_write() {
    let env = Env::new();
    env.record(&env.project_root);
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-lost-batch"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let agent = env.store().snapshot_cached().unwrap().agents[0].clone();
    let first = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "first".to_owned(),
        DeliveryGate::Done,
    );
    let second = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "second".to_owned(),
        DeliveryGate::Done,
    );
    queue_messages(&env, &[&first, &second]);
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let before = DeliveryRendezvous::new(&env, "lost-batch-before-lock");
    let trace = env.project_root.join("lost-batch.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
        .args([
            "message",
            "deliver",
            "--message-id",
            first.message_id.as_str(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    assert_eq!(
        message_by_id(&env, &second.message_id).status,
        MessageStatus::Claimed
    );
    assert!(
        env.store()
            .cancel_message(&second.message_id, "rimz-test", "cancel")
            .unwrap()
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_no_report_pane_write(&trace);
    let released = message_by_id(&env, &first.message_id);
    assert_eq!(released.status, MessageStatus::Queued);
    assert_eq!(released.attempts, 0, "a stopped batch spends no attempt");
    assert_eq!(released.last_attempt_at, None);
    assert!(
        !env.read_events()
            .iter()
            .any(|event| event.method == "message.sent" || event.method == "message.errored")
    );
}

#[test]
fn sweep_recovers_a_lane_containing_only_an_expired_claim() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-expired-claim", "expired-claim", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop", "session_id": "sess-expired-claim", "worktree_branch": "expired-claim",
        }),
        pane_env,
    );
    let agent = env.store().snapshot_cached().unwrap().agents[0].clone();
    let queued = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "recover claim".to_owned(),
        DeliveryGate::Done,
    );
    env.store().queue_message(&queued, "rimz-test").unwrap();
    env.store()
        .claim_delivery_batch(
            &queued.message_id,
            rimz::agents::AgentStatus::Idle,
            jiff::Timestamp::now() - Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("expired-claim.log");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "sweep"]),
        "sweep expired claim",
    );
    assert_text_then_enter(&trace, &user_message("recover claim"));
    let sent = message_by_id(&env, &queued.message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 2);
}

#[test]
fn send_now_submit_failure_leaves_sent_record() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-submit-fail", "feature-submit-fail", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-submit-fail",
            "worktree_branch": "feature-submit-fail",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace_log = env.project_root.join("zellij-submit-fail-trace.log");

    let out = traced_rimz(&env, "zellij-submit-fail-trace.log")
        .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
        .env("RIMZ_TEST_ZELLIJ_MODE", "fail-enter")
        .args(["message", "@claude", "--", "submit once"])
        .output()
        .expect("send-now message");

    assert!(
        out.status.success(),
        "submit failure after the durable Sent barrier stays sent\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let message_id = MessageId::parse(&sent_id_from_stdout(&env, &out.stdout)).expect("message id");
    assert!(
        trace_lines(&trace_log)
            .iter()
            .any(|line| is_paste(line, &user_message("submit once")))
    );
    assert!(
        trace_lines(&trace_log)
            .iter()
            .any(|line| is_enter_key(line))
    );
    let sent = message_by_id(&env, &message_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 1);
}

#[test]
fn queue_deliver_folds_provisional_message_to_registered_card_name() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    seed_provisional_codex_launch(
        &env,
        "launch_deferred_fold",
        "swift-otter",
        Some("coder"),
        "terminal_8",
        Some("work"),
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);

    let add = run_success(
        env.rimz().env("RIMZ_TEST_PANE_LIST", &pane_fixture).args([
            "message",
            "@coder",
            "--",
            "read plan",
        ]),
        "message",
    );
    let message_id = queued_id_from_stdout(&env, &add.stdout);
    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1, "running launch card should park");
    assert_eq!(pending[0].agent_id.as_str(), "launch_deferred_fold");
    assert_eq!(pending[0].agent_name.as_deref(), Some("swift-otter"));

    append_lifecycle(
        &env,
        "codex",
        "SessionStart",
        "codex-real-session",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("swift-otter".to_owned());
            observation.launch.role = Some("coder".to_owned());
            observation.launch.kind_ordinal = Some(1);
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        },
    );

    let trace_log = env
        .project_root
        .join("zellij-provisional-deliver-trace.log");
    run_success(
        traced_rimz(&env, "zellij-provisional-deliver-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", &message_id]),
        "message deliver",
    );

    assert_text_then_keys(&trace_log, &user_message("read plan"), &["9"]);
    let messages = env.store().list_messages().expect("messages");
    let message = messages
        .iter()
        .find(|message| message.message_id.as_str() == message_id)
        .expect("sent message");
    assert_eq!(message.status, MessageStatus::Sent);
    let agents = env.store().snapshot_cached().expect("snapshot").agents;
    assert!(
        agents.iter().any(|agent| {
            agent.agent_id.as_str() == "codex-real-session"
                && agent.name.as_deref() == Some("swift-otter")
        }),
        "registered card should consume the provisional name: {agents:?}"
    );
}

#[test]
fn queued_delivery_labels_an_ended_root_sender_root() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "receiver", "docs", &[("ZELLIJ_PANE_ID", "3")]);
    append_lifecycle(
        &env,
        "claude",
        "Stop",
        "receiver",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        |_| {},
    );
    append_lifecycle(
        &env,
        "codex",
        "SessionStart",
        "sender",
        LifecycleSignal::Registered,
        |observation| observation.agent_name = Some("lucid-atlas".to_owned()),
    );
    let snapshot = env.store().snapshot_cached().unwrap();
    let sender = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == "sender")
        .unwrap();
    assert!(sender.root_lane, "{sender:?}");
    let receiver = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == "receiver")
        .unwrap();
    assert_eq!(
        receiver.lane_name().map(String::from).as_deref(),
        Some("docs")
    );
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        receiver,
        "handoff".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Agent {
        agent_id: Some(sender.agent_id.clone()),
        kind: sender.kind.clone(),
        name: sender.name.clone(),
        profile: None,
        role: None,
        channel: sender.lane_name(),
    });
    queue_messages(&env, &[&message]);
    append_lifecycle(
        &env,
        "codex",
        "SessionEnd",
        "sender",
        LifecycleSignal::Ended,
        |_| {},
    );
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| agent.agent_id == "sender" && agent.ended_at.is_some())
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("ended-root-sender.log");
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                message.message_id.as_str(),
            ]),
        "deliver ended root sender",
    );
    let sent = message_by_id(&env, &message.message_id);
    assert_eq!(sent.status, MessageStatus::Sent, "{sent:?}");
    assert_text_then_enter(
        &trace,
        "Type: AGENT_MESSAGE\nFrom: @lucid-atlas#root (codex)\nContent:\nhandoff",
    );
}

#[test]
fn queued_delivery_batches_compatible_prompts() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-batch", "feature-batch", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-batch",
            "worktree_branch": "feature-batch",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-batch")
        .expect("agent");
    let message = |id: u64, text: &str, role: &str, sender_channel: &str| {
        let mut record = MessageRecord::new(
            env.workspace_id.clone(),
            agent,
            text.to_owned(),
            DeliveryGate::Done,
        )
        .with_channel(Some(rimz::ids::LaneName::dashed("feature-batch")))
        .with_sender(MessageSender::Agent {
            agent_id: None,
            kind: AgentKind::new_unchecked("codex"),
            name: None,
            profile: None,
            role: Some(role.to_owned()),
            channel: Some(rimz::ids::LaneName::dashed(sender_channel)),
        });
        record.message_id = fixed_message_id(id);
        record
    };
    let mut first = message(1, "first\n", "planner", "feature-batch");
    first.sender = MessageSender::Human;
    let mut second = message(2, "second", "coder", "feature-batch");
    second.sender = MessageSender::Human;
    let third = message(3, "third", "reviewer", "docs");
    let first_id = first.message_id.clone();
    let second_id = second.message_id.clone();
    let third_id = third.message_id.clone();
    queue_messages(&env, &[&first, &second, &third]);

    let trace_log = env.project_root.join("zellij-batch-trace.log");
    run_success(
        traced_rimz(&env, "zellij-batch-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args(["message", "deliver", "--message-id", first_id.as_str()]),
        "batch delivery",
    );

    let payload = format!(
        "{}\n\n{}\n\nType: AGENT_MESSAGE\nFrom: @reviewer#docs (codex)\nContent:\nthird",
        user_message("first\n"),
        user_message("second")
    );
    assert_text_then_enter(&trace_log, &payload);
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_paste(line, &payload)).count(),
        1
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);

    let sent_first = message_by_id(&env, &first_id);
    let sent_second = message_by_id(&env, &second_id);
    let sent_third = message_by_id(&env, &third_id);
    assert_eq!(sent_first.status, MessageStatus::Sent);
    assert_eq!(sent_second.status, MessageStatus::Sent);
    assert_eq!(sent_first.batch_id, Some(first_id.clone()));
    assert_eq!(sent_second.batch_id, Some(first_id.clone()));
    assert_eq!(sent_third.status, MessageStatus::Sent);
    assert_eq!(sent_third.batch_id, Some(first_id.clone()));
    let sent_event_ids = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "message.sent")
        .map(|event| {
            event.params_value()["message_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sent_event_ids,
        vec![
            first_id.to_string(),
            second_id.to_string(),
            third_id.to_string()
        ]
    );

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-batch",
            "prompt": payload,
            "worktree_branch": "feature-batch",
        }),
        pane_env,
    );
    let delivered = delivered_message_ids(&env);
    assert_eq!(
        delivered,
        vec![
            first_id.to_string(),
            second_id.to_string(),
            third_id.to_string()
        ]
    );
}

#[test]
fn mixed_paste_confirms_every_section_under_its_own_author() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-mixed", "feature-mixed", pane_env);
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-mixed",
            "worktree_branch": "feature-mixed",
        }),
        pane_env,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "sess-mixed")
        .expect("agent");
    let message = |id: u64, text: &str, sender: MessageSender| {
        let mut record = MessageRecord::new(
            env.workspace_id.clone(),
            agent,
            text.to_owned(),
            DeliveryGate::Done,
        )
        .with_channel(Some(rimz::ids::LaneName::dashed("feature-mixed")))
        .with_sender(sender);
        record.message_id = fixed_message_id(id);
        record
    };
    let peer = |role: &str, channel: &str| MessageSender::Agent {
        agent_id: None,
        kind: AgentKind::new_unchecked("codex"),
        name: None,
        profile: None,
        role: Some(role.to_owned()),
        channel: Some(rimz::ids::LaneName::dashed(channel)),
    };
    let records = [
        message(1, "human question", MessageSender::Human),
        message(2, "same-lane note", peer("coder", "feature-mixed")),
        message(3, "docs note", peer("reviewer", "docs")),
        message(
            4,
            "@child completed: done",
            MessageSender::Harness {
                notice: HarnessNotice::SubagentReport,
            },
        ),
    ];
    queue_messages(&env, &records.iter().collect::<Vec<_>>());

    let trace_log = env.project_root.join("zellij-mixed-paste-trace.log");
    run_success(
        traced_rimz(&env, "zellij-mixed-paste-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .args([
                "message",
                "deliver",
                "--message-id",
                records[0].message_id.as_str(),
            ]),
        "mixed batch delivery",
    );
    let payload = [
        user_message("human question"),
        "Type: AGENT_MESSAGE\nFrom: @coder (codex)\nContent:\nsame-lane note".to_owned(),
        "Type: AGENT_MESSAGE\nFrom: @reviewer#docs (codex)\nContent:\ndocs note".to_owned(),
        "Type: SUBAGENT_REPORT\nFrom: @rimz\nContent:\n@child completed: done".to_owned(),
    ]
    .join("\n\n");
    assert_text_then_enter(&trace_log, &payload);
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_paste(line, &payload)).count(),
        1,
        "{lines:?}"
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-mixed",
            "prompt": payload,
            "worktree_branch": "feature-mixed",
        }),
        pane_env,
    );
    let ids = records
        .iter()
        .map(|record| record.message_id.to_string())
        .collect::<Vec<_>>();
    assert_eq!(delivered_message_ids(&env), ids);
    let entries = rimz::transcript::read_all(env.store().paths()).expect("transcript");
    let sections = entries
        .iter()
        .filter(|entry| entry.agent_id.as_str() == "sess-mixed" && entry.message_id.is_some())
        .map(|entry| {
            (
                entry.message_id.as_ref().unwrap().to_string(),
                entry.entry,
                entry.from.clone(),
                entry.text.clone(),
            )
        })
        .collect::<Vec<_>>();
    use rimz::transcript::TranscriptKind;
    assert_eq!(
        sections,
        vec![
            (
                ids[0].clone(),
                TranscriptKind::Prompt,
                None,
                "human question".to_owned()
            ),
            (
                ids[1].clone(),
                TranscriptKind::Message,
                Some("@coder".to_owned()),
                "same-lane note".to_owned()
            ),
            (
                ids[2].clone(),
                TranscriptKind::Message,
                Some("@reviewer#docs".to_owned()),
                "docs note".to_owned()
            ),
            (
                ids[3].clone(),
                TranscriptKind::SubagentReport,
                Some("@rimz".to_owned()),
                "@child completed: done".to_owned()
            ),
        ]
    );
}

#[test]
fn compact_first_sends_once_when_its_recovery_wake_cannot_be_registered() {
    let env = Env::new();
    env.record(&env.project_root);
    register_resting_agent(
        &env,
        "sess-compact-wake-fail",
        "compact-wake-fail",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-compact-wake-fail", 80);
    let trace = env.project_root.join("compact-wake-fail.log");
    let before = DeliveryRendezvous::new(&env, "compact-wake-fail-before-lock");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
        .args([
            "message",
            "--steer",
            "@claude",
            "--smart-compact",
            "70%",
            "--",
            "go",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    std::fs::remove_file(wake_stamp_path(&env)).unwrap();
    std::fs::create_dir(wake_stamp_path(&env)).unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(env.store().list_message_history().unwrap().is_empty());
    let live = env.store().list_messages().unwrap();
    assert_eq!(live.len(), 2, "{output:?}");
    for body in [MessageBody::Command, MessageBody::Prompt] {
        let message = live.iter().find(|message| message.body == body).unwrap();
        assert_eq!(message.status, MessageStatus::Sent, "{output:?}");
        assert_eq!(message.attempts, 1);
        assert_eq!(message.last_error, None);
    }
    let lines = trace_lines(&trace);
    assert_eq!(
        lines.iter().filter(|line| is_compact_command(line)).count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("go")))
            .count(),
        1
    );
    // The command's Enter and the Enter that opens Claude's send-now keys.
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 2);
    assert_eq!(keys_after_text(&lines, "go"), send_now_keys("claude"));
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
}

#[test]
fn compact_first_claim_arms_recovery_before_the_command_finishes() {
    let env = Env::new();
    env.record(&env.project_root);
    register_resting_agent(
        &env,
        "sess-compact-wake",
        "compact-wake",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-compact-wake", 80);
    let trace = env.project_root.join("compact-wake.log");
    let before = DeliveryRendezvous::new(&env, "compact-wake-before-lock");
    let token = DeliveryRendezvous::new(&env, "compact-wake-token");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
        .env("RIMZ_TEST_COMMAND_TOKEN_WRITTEN", &token.path)
        .env("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0")
        .args([
            "message",
            "--steer",
            "@claude",
            "--smart-compact",
            "70%",
            "--",
            "go",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    if wake_stamp_path(&env).exists() {
        std::fs::remove_file(wake_stamp_path(&env)).unwrap();
    }
    release.write_all(&[1]).unwrap();
    let mut release = token.arrive();
    let claimed = env.store().list_messages().unwrap();
    let wake: Option<jiff::Timestamp> = std::fs::read(wake_stamp_path(&env))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).unwrap());
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(claimed.len(), 2);
    assert!(
        claimed
            .iter()
            .all(|message| message.status == MessageStatus::Claimed)
    );
    assert_eq!(
        wake,
        claimed
            .iter()
            .map(|message| message.last_attempt_at.unwrap() + Duration::from_secs(15))
            .min(),
        "compact claim must refresh recovery before writing its command"
    );
}

#[test]
fn steer_auto_compact_runs_before_a_full_window() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-ac", "feature-ac", &[("ZELLIJ_PANE_ID", "3")]);
    seed_context_fill(&env, "sess-ac", 80);

    let trace_log = env.project_root.join("zellij-ac-trace.log");
    let out = run_traced_smart_compact(&env, &trace_log, "go");

    let lines = trace_lines(&trace_log);
    assert!(
        !lines.iter().any(|line| is_compact_command(line)),
        "an open turn must receive only the prompt; trace: {lines:?}"
    );
    let receipt = String::from_utf8_lossy(&out.stdout);
    assert!(receipt.contains("sent"), "{receipt}");
    assert!(!receipt.contains("compacted"), "{receipt}");
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].body, MessageBody::Prompt);
    assert_eq!(messages[0].status, MessageStatus::Sent);
}

#[test]
fn steer_auto_compact_runs_before_a_resting_agents_prompt() {
    let env = Env::new();
    env.record(&env.project_root);
    register_resting_agent(&env, "sess-ac", "feature-ac", &[("ZELLIJ_PANE_ID", "3")]);
    seed_context_fill(&env, "sess-ac", 80);

    let trace_log = env.project_root.join("zellij-ac-trace.log");
    let out = run_traced_smart_compact(&env, &trace_log, "go");

    let lines = trace_lines(&trace_log);
    let compact_at = lines.iter().position(|line| is_compact_command(line));
    let paste_at = lines
        .iter()
        .position(|line| is_paste(line, &user_message("go")));
    assert!(
        compact_at.is_some(),
        "expected a `/compact` write-chars; trace: {lines:?}"
    );
    assert!(
        paste_at.is_some(),
        "expected a bracketed paste of `go`; trace: {lines:?}"
    );
    assert!(
        compact_at < paste_at,
        "compaction must precede the message; trace: {lines:?}"
    );
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("compacted"),
        "a single steer reports the compaction it ran: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("sent"),
        "a single steer still reports the prompt send: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let messages = env.store().list_messages().expect("messages");
    let command = messages
        .iter()
        .find(|message| message.body == MessageBody::Command)
        .expect("command message");
    let prompt = messages
        .iter()
        .find(|message| message.body == MessageBody::Prompt)
        .expect("prompt message");
    assert_eq!(
        command.text,
        format!(
            "/compact {}",
            rimz::config::HarnessConfig::default()
                .compact_instruction(rimz::config::CompactSeat::Solo)
        )
    );
    assert_eq!(command.sender, MessageSender::System);
    assert!(command.automated);
    assert_eq!(command.status, MessageStatus::Sent);
    assert_eq!(prompt.text, "go");
    assert_eq!(prompt.status, MessageStatus::Sent);
    let compact_assist = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
        .into_iter()
        .find(|record| {
            matches!(
                &record.assist,
                rimz::harness::assist_log::Assist::AutoCompact { message_id, .. }
                    if message_id == command.message_id.as_str()
            )
        })
        .expect("auto-compact assist");
    assert!(matches!(
        compact_assist.assist,
        rimz::harness::assist_log::Assist::AutoCompact {
            kind,
            agent_id,
            label: Some(label),
            threshold: rimz::store::message::AutoCompact::Percent(70),
            occupied_tokens: None,
            ..
        } if kind.as_str() == "claude" && agent_id == "sess-ac" && label == "@claude"
    ));

    // When the receiver carries an under-lock heartbeat, its enriched row does
    // not equal its peer in `snapshot`. With another peer's role shadowing
    // `@claude` in the same lane, resolving the peer by card identity keeps the
    // assist label on the sidebar handle instead of falling into
    // `absent_agent_handle_base`.
    let shadowed = Env::new();
    shadowed.record(&shadowed.project_root);
    register_resting_agent(
        &shadowed,
        "sess-ac",
        "feature-ac",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let claude_lane = shadowed
        .store()
        .snapshot()
        .expect("snapshot before peer launch")
        .agents
        .iter()
        .find(|agent| agent.agent_id == "sess-ac")
        .expect("resting claude")
        .lane
        .clone();
    let workspace = shadowed.resolve_workspace(&shadowed.project_root);
    let peer_launch = shadowed
        .store()
        .begin_agent_launch_batch(
            &[rimz::store::writer::AgentLaunchRequest {
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                kind: rimz::ids::AgentKind::new_unchecked("codex"),
                agent_id: rimz::ids::AgentSessionId::from("launch-codex"),
                name: rimz::store::writer::AgentLaunchName::Mint,
                launch: rimz::agents::LaunchParams {
                    role: Some("claude".into()),
                    lane: claude_lane,
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            }],
            rimz::store::writer::AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: shadowed.home_root.join("feature-ac"),
                branch: Some("feature-ac".into()),
                description: None,
            },
        )
        .expect("launch shadowing codex peer");
    shadowed
        .store()
        .bind_agent_launch(
            peer_launch.single_identity().expect("single identity"),
            &workspace.session_name,
            &shadowed.home_root.join("feature-ac"),
            &rimz::ids::PaneId::parse("zellij:4").unwrap(),
            None,
        )
        .expect("bind shadowing codex peer");
    seed_context_fill(&shadowed, "sess-ac", 80);
    let touch_at = jiff::Timestamp::now();
    rimz::agent_activity::touch(
        &shadowed.runtime_paths(),
        "claude",
        "sess-ac",
        rimz::agent_activity::ToolRun::Reset,
        true,
        touch_at,
    )
    .expect("touch heartbeat");
    let snap = shadowed.store().snapshot().expect("snapshot");
    let peers = rimz::address::addressable_agents(&snap);
    let claude = snap
        .agents
        .iter()
        .find(|agent| agent.agent_id == "sess-ac")
        .expect("resting claude");
    let expected_handle = rimz::address::agent_handle(claude, &peers, false);
    let target_address = rimz::address::agent_handle(claude, &peers, true);
    assert_ne!(
        expected_handle, "@claude",
        "codex peer with role `claude` must shadow `@claude`"
    );
    let mut enriched = claude.clone();
    enriched.last_tool_at = Some(touch_at);
    assert_eq!(
        rimz::address::agent_handle(&enriched, &peers, false),
        "@claude",
        "without peer resolution, an enriched row falls through to `@claude`"
    );

    let shadowed_log = shadowed.project_root.join("zellij-ac-shadowed-trace.log");
    let listing = r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"},{"id":4,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"codex"}]"#;
    run_success(
        traced_rimz(&shadowed, &shadowed_log)
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", listing)
            .args([
                "message",
                "--steer",
                &target_address,
                "--smart-compact",
                "70%",
                "--",
                "go",
            ]),
        "shadowed smart compact steer",
    );
    let shadowed_cmd = shadowed
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| message.body == MessageBody::Command)
        .expect("shadowed command message");
    let shadowed_assist =
        rimz::harness::assist_log::recent(&shadowed.rimz_home().join("logs"), None)
            .into_iter()
            .find(|record| {
                matches!(
                    &record.assist,
                    rimz::harness::assist_log::Assist::AutoCompact { message_id, .. }
                        if message_id == shadowed_cmd.message_id.as_str()
                )
            })
            .expect("shadowed auto-compact assist");
    assert!(
        matches!(
            &shadowed_assist.assist,
            rimz::harness::assist_log::Assist::AutoCompact {
                label: Some(label),
                ..
            } if label == &expected_handle
        ),
        "assist label must stay {expected_handle}, got {:?}",
        shadowed_assist.assist
    );
}

#[test]
fn compact_first_rechecks_turn_and_fill_after_the_pane_lock() {
    for (changed, line) in [
        ("open turn", Some("70%")),
        ("lower fill", Some("70%")),
        ("waiting", Some("70%")),
        ("waiting", None),
    ] {
        for mode in [None, Some("--steer"), Some("--interrupt")] {
            let env = Env::new();
            env.record(&env.project_root);
            env.install_agent_hooks("claude");
            let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
            register_resting_agent(&env, "sess-ac-fresh", "ac-fresh", pane_env);
            seed_context_fill(&env, "sess-ac-fresh", 80);
            let trace = env.project_root.join("ac-fresh.log");
            let before = DeliveryRendezvous::new(&env, "ac-before-lock");
            let mut command = traced_rimz(&env, &trace);
            command
                .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before.path)
                .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "50")
                .args(["message"]);
            if let Some(mode) = mode {
                command.arg(mode);
            }
            command.arg("@claude");
            match line {
                Some(line) => {
                    command.args(["--smart-compact", line]);
                }
                None => {
                    run_success(
                        env.rimz()
                            .args(["config", "set", "harness.smart_compact", "off"]),
                        "send without a seat line",
                    );
                }
            }
            let child = command
                .args(["--", "go"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut release = before.arrive();
            if changed == "open turn" {
                run_hook(
                    &env,
                    json!({
                        "hook_event_name": "UserPromptSubmit",
                        "session_id": "sess-ac-fresh",
                        "prompt": "work",
                    }),
                    pane_env,
                );
            } else if changed == "waiting" {
                push_pending_agent_ask(&env, "sess-ac-fresh");
            } else {
                seed_context_fill(&env, "sess-ac-fresh", 20);
            }
            release.write_all(&[1]).unwrap();
            let output = child.wait_with_output().unwrap();
            let lines = trace_lines(&trace);
            assert!(
                !lines.iter().any(|line| is_compact_command(line)),
                "mode {mode:?}, {changed}: compact-first used stale state: {lines:?}"
            );
            if changed == "waiting" {
                assert!(
                    lines.iter().all(|line| is_mux_read(line)),
                    "mode {mode:?}, line {line:?}: no write into an input prompt: {lines:?}"
                );
                assert_eq!(output.status.success(), mode.is_none(), "{output:?}");
                if mode.is_some() {
                    assert!(
                        String::from_utf8_lossy(&output.stderr).contains("waiting on your input"),
                        "{output:?}"
                    );
                }
                continue;
            }
            assert!(output.status.success(), "{output:?}");
            if changed == "open turn" && mode.is_none() {
                assert!(
                    lines.iter().all(|line| is_mux_read(line)),
                    "{changed}: a boundary send must not write into the opened turn: {lines:?}"
                );
                let messages = env.store().list_messages().unwrap();
                assert_eq!(messages.len(), 1, "{messages:?}");
                assert_eq!(messages[0].status, MessageStatus::Queued);
                assert_eq!(messages[0].attempts, 0);
                continue;
            }
            let submit = match mode {
                None => &["13"][..],
                Some(_) => send_now_keys("claude"),
            };
            assert_text_then_keys(&trace, &user_message("go"), submit);
            assert!(
                !String::from_utf8_lossy(&output.stdout).contains("compacted"),
                "{output:?}"
            );
        }
    }
}

#[test]
fn fresh_boundary_send_defers_when_the_turn_opens_during_its_write_wait() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_resting_agent(&env, "sess-late-turn", "late-turn", pane_env);
    run_success(
        env.rimz()
            .args(["config", "set", "harness.smart_compact", "off"]),
        "send without a seat line",
    );
    let trace = env.project_root.join("late-turn.log");
    let before = DeliveryRendezvous::new(&env, "late-turn-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "@claude", "--", "after your turn"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-late-turn",
            "prompt": "work",
        }),
        pane_env,
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("is running; send now"), "{output:?}");
    let lines = trace_lines(&trace);
    assert!(
        lines.iter().all(|line| is_mux_read(line)),
        "no byte may reach a pane whose turn opened: {lines:?}"
    );
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].status, MessageStatus::Queued);
    assert_eq!(messages[0].attempts, 0);
    assert_eq!(messages[0].last_sent_at, None);

    let shim = zellij_trace_shim();
    let shim = shim.to_str().expect("utf-8 shim path");
    let trace_path = trace.to_str().expect("utf-8 trace path");
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-late-turn"}),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim),
            ("RIMZ_TEST_ZELLIJ_LOG", trace_path),
            ("RIMZ_TEST_ZELLIJ_LIST_PANES", TRACE_LISTING),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
            ("RIMZ_MESSAGE_INTERVAL_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&trace, &user_message("after your turn"));
    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_paste(line, &user_message("after your turn")))
            .count(),
        1
    );
}

#[test]
fn sweep_defers_a_claimed_head_when_the_turn_opens_during_its_write_wait() {
    let env = Env::new();
    env.record(&env.project_root);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-sweep-turn",
        LifecycleSignal::Registered,
        |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
        },
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = &snapshot.agents[0];
    assert_eq!(agent.status, rimz::agents::AgentStatus::Idle);
    let mut prompt = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "after your turn".to_owned(),
        DeliveryGate::Done,
    );
    prompt.message_id = fixed_message_id(1);
    queue_messages(&env, &[&prompt]);
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let before = DeliveryRendezvous::new(&env, "sweep-before-write");
    let trace = env.project_root.join("sweep-turn-trace.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "sweep"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    append_lifecycle(
        &env,
        "claude",
        "UserPromptSubmit",
        "sess-sweep-turn",
        LifecycleSignal::TurnStarted { turn_id: None },
        |_| {},
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let lines = trace_lines(&trace);
    assert!(
        !lines
            .iter()
            .any(|line| is_paste(line, &user_message("after your turn")) || is_enter_key(line)),
        "the sweep must not write into the opened turn: {lines:?}"
    );
    let queued = message_by_id(&env, &prompt.message_id);
    assert_eq!(queued.status, MessageStatus::Queued);
    assert_eq!(
        queued.attempts, 0,
        "a busy receiver must not spend attempts"
    );
    assert_eq!(queued.last_sent_at, None);
}

#[test]
fn steer_skips_an_input_prompt_raised_during_its_write_wait() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-late-ask", "late-ask", pane_env);
    let trace = env.project_root.join("late-ask.log");
    let before = DeliveryRendezvous::new(&env, "late-ask-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "--steer", "@claude", "--", "steer me"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    push_pending_agent_ask(&env, "sess-late-ask");
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    let lines = trace_lines(&trace);
    assert!(
        lines.iter().all(|line| is_mux_read(line)),
        "no write into an input prompt: {lines:?}"
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("waiting on your input"),
        "{output:?}"
    );
}

#[test]
fn interrupt_skips_its_key_when_the_turn_ends_during_its_write_wait() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_running_agent(&env, "sess-late-stop", "late-stop", pane_env);
    let trace = env.project_root.join("late-stop.log");
    let before = DeliveryRendezvous::new(&env, "late-stop-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "--interrupt", "@claude", "--", "new direction"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-late-stop"}),
        pane_env,
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let lines = trace_lines(&trace);
    assert!(
        !lines.iter().any(|line| is_escape_key(line)),
        "a resting receiver gets no interrupt key: {lines:?}"
    );
    assert_eq!(
        keys_after_text(&lines, "new direction"),
        send_now_keys("claude"),
        "{lines:?}"
    );
}

#[test]
fn sweep_times_out_unconfirmed_compact_without_writing_it_twice() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, "");
    register_resting_agent(
        &env,
        "sess-compact-once",
        "feature-compact-once",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-compact-once", 80);

    let first_trace = env.project_root.join("zellij-compact-once-first-trace.log");
    run_traced_smart_compact(&env, &first_trace, "after compact");
    let command = env
        .store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| message.body == MessageBody::Command)
        .expect("compact command");
    assert_eq!(
        trace_lines(&first_trace)
            .iter()
            .filter(|line| is_compact_command(line))
            .count(),
        1
    );

    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let retry_trace = env.project_root.join("zellij-compact-once-retry-trace.log");
    run_success(
        traced_rimz(&env, "zellij-compact-once-retry-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env("RIMZ_MESSAGE_COMMAND_DELIVERY_WINDOW_MS", "0")
            .args(["message", "sweep"]),
        "compact reconciliation sweep",
    );

    assert!(
        trace_lines(&retry_trace)
            .iter()
            .all(|line| !is_compact_command(line)),
        "an unconfirmed compact command must not be resent"
    );
    assert!(
        env.store()
            .list_messages()
            .expect("messages")
            .iter()
            .all(|message| message.message_id != command.message_id)
    );
    let timed_out = env
        .store()
        .list_message_history()
        .expect("history")
        .into_iter()
        .find(|message| message.message_id == command.message_id)
        .expect("timed-out command");
    assert_eq!(timed_out.status, MessageStatus::TimedOut);
    assert_eq!(
        timed_out.last_error.as_deref(),
        Some("delivery unconfirmed; command not resent")
    );
}

#[test]
fn message_compacts_at_the_builtin_threshold_unless_disabled() {
    for disabled in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        register_resting_agent(
            &env,
            "sess-ac-builtin",
            "feature-ac-builtin",
            &[("ZELLIJ_PANE_ID", "3")],
        );
        seed_context_tokens(&env, "sess-ac-builtin", 258_000, 1_000_000);
        if disabled {
            let set = env
                .rimz()
                .args(["config", "set", "harness.smart_compact", "off"])
                .output()
                .unwrap();
            assert!(set.status.success(), "{set:?}");
        }
        let trace_log = env.project_root.join("zellij-builtin-compact.log");
        run_success(
            traced_rimz(&env, &trace_log).args(["message", "--steer", "@claude", "--", "go"]),
            "default compaction message",
        );
        let lines = trace_lines(&trace_log);
        let compact = lines.iter().position(|line| is_compact_command(line));
        let paste = lines
            .iter()
            .position(|line| is_paste(line, &user_message("go")));
        assert_eq!(compact.is_some(), !disabled, "{lines:?}");
        assert!(paste.is_some(), "{lines:?}");
        if !disabled {
            assert!(compact < paste, "{lines:?}");
        }
    }
}

#[test]
fn message_inherits_smart_compact_default() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-ac-default", "feature-ac-default", &[]);
    run_success(
        env.rimz()
            .args(["config", "set", "harness.smart_compact", "70%"]),
        "set smart compact default",
    );

    queue_add(&env, "@claude", "inherit compact threshold");

    let messages = env
        .store()
        .list_pending_messages()
        .expect("pending messages");
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].auto_compact, Some(AutoCompact::Percent(70)));
}

#[test]
fn message_to_bare_pane_keeps_the_harness_smart_compact_line() {
    let env = Env::new();
    env.record(&env.project_root);
    run_success(
        env.rimz()
            .args(["config", "set", "harness.smart_compact", "70%"]),
        "set bare-pane line",
    );
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    run_success(
        traced_rimz(&env, "bare-seat-line.log")
            .env("RIMZ_TEST_PANE_LIST", panes)
            .args(["message", "--steer", "@claude", "--", "bare pane"]),
        "send bare-pane line",
    );
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].auto_compact, Some(AutoCompact::Percent(70)));
}

#[test]
fn message_stores_tuned_smart_compact_unless_the_message_is_explicit() {
    for (explicit, pane) in [(None, false), (Some("90%"), false), (None, true)] {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        register_running_agent(
            &env,
            "sess-tuned-line",
            "feature-tuned",
            &[("ZELLIJ_PANE_ID", "3")],
        );
        env.store()
            .append_event(&EventEnvelope::new(
                env.workspace_id.clone(),
                "session",
                "claude",
                "agent",
                "agent.tune",
                json!({"agent_id": "sess-tuned-line", "setting": "smart-compact", "value": "70%"}),
            ))
            .unwrap();
        let mut command = traced_rimz(&env, "tuned-line.log");
        let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
        command.env("RIMZ_TEST_PANE_LIST", panes);
        command.args([
            "message",
            if pane { "zellij:terminal_3" } else { "@claude" },
        ]);
        if let Some(line) = explicit {
            command.args(["--smart-compact", line]);
        }
        run_success(
            command.args(["--", "carry the tuned line"]),
            "queue tuned line",
        );
        let messages = env.store().list_messages().unwrap();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(
            messages[0].auto_compact,
            Some(AutoCompact::Percent(if explicit.is_some() {
                90
            } else {
                70
            }))
        );
    }
}

#[test]
fn message_stores_the_recipients_smart_compact_line() {
    let actual: Vec<_> = [
        ("~worker", None, false, None),
        ("~forge.lead", Some("lead"), false, None),
        ("~sub-worker", None, true, None),
        ("~forge.lead", Some("lead"), false, Some("90%")),
        ("~off", None, false, None),
    ]
    .map(|(profile, role, child, explicit)| {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        crate::common::write_definition(
            &env,
            "agents",
            "claude",
            "description: Claude base\ntools: [Read]",
            "Claude base.",
        );
        crate::common::write_repo_definition(
            &env,
            "agents",
            "base",
            "description: Base\nharness: claude\nsmart-compact: 200k",
            "",
        );
        crate::common::write_repo_definition(
            &env,
            "agents",
            "worker",
            "description: Worker\nextends: base",
            "",
        );
        crate::common::write_repo_definition(
            &env,
            "agents",
            "off",
            "description: Off\nextends: worker\nsmart-compact: off",
            "",
        );
        crate::common::write_repo_definition(
            &env,
            "subagents",
            "sub-base",
            "description: Sub base\nharness: claude\nsmart-compact: 50k",
            "",
        );
        crate::common::write_repo_definition(
            &env,
            "subagents",
            "sub-worker",
            "description: Sub worker\nextends: sub-base",
            "",
        );
        crate::common::write_repo_definition(
            &env,
            "teams",
            "forge",
            "leader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build], smart-compact: 80%}",
            "Build.",
        );
        run_success(env.rimz().args(["trust", "grant"]), "trust seat policy");
        append_lifecycle(
            &env,
            "claude",
            "SessionStart",
            "seat",
            LifecycleSignal::Registered,
            |observation| {
                observation.agent_name = Some("seat".into());
                observation.launch.profile = Some(profile.into());
                if let Some(role) = role {
                    observation.launch.team = Some("forge".into());
                    observation.launch.role = Some(role.into());
                }
                if child {
                    observation.launch.parent_agent_id = Some("parent".into());
                    observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
                    observation.launch.launch_depth = Some(1);
                }
            },
        );
        let mut command = env.rimz();
        command.args(["message", "@claude"]);
        if let Some(line) = explicit {
            command.args(["--smart-compact", line]);
        }
        run_success(command.args(["--", "carry this line"]), "queue seat line");
        let before = env.store().list_pending_messages().unwrap();
        assert_eq!(before.len(), 1, "{before:?}");
        std::fs::remove_dir_all(env.project_root.join(".rimz")).unwrap();
        let after = env.store().list_pending_messages().unwrap();
        assert_eq!(
            after[0].auto_compact, before[0].auto_compact,
            "queued lines must not change with config"
        );
        before[0].auto_compact
    })
    .into();
    assert_eq!(
        actual,
        [
            Some(AutoCompact::Tokens(200_000)),
            Some(AutoCompact::Percent(80)),
            Some(AutoCompact::Tokens(50_000)),
            Some(AutoCompact::Percent(90)),
            None,
        ]
    );
}

#[test]
fn synthetic_compaction_reports_another_senders_unacknowledged_send() {
    let env = Env::new();
    env.record(&env.project_root);
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-compact-sibling-sent"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let before = DeliveryRendezvous::new(&env, "compact-sibling-sent");
    let trace = env.project_root.join("compact-sibling-sent.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_DELIVERY_BEFORE_CLAIM", &before.path)
        .args(["agents", "compact", "@claude"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    let command = env.store().list_messages().unwrap().remove(0);
    run_success(
        traced_rimz(&env, &trace).args([
            "message",
            "deliver",
            "--message-id",
            command.message_id.as_str(),
        ]),
        "sibling delivery without acknowledgement",
    );
    assert_eq!(
        message_by_id(&env, &command.message_id).status,
        MessageStatus::Sent
    );
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("compacting @claude"));
    assert_eq!(
        message_by_id(&env, &command.message_id).status,
        MessageStatus::Sent
    );
    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_compact_command(line))
            .count(),
        1,
    );
}

#[test]
fn agents_compact_reports_sibling_delivery_and_terminal_reasons() {
    for delivered in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        run_hook(
            &env,
            json!({"hook_event_name": "SessionStart", "session_id": "sess-compact-race"}),
            &[("ZELLIJ_PANE_ID", "3")],
        );
        let before = DeliveryRendezvous::new(&env, "compact-before");
        let trace = env.project_root.join("compact-race.log");
        let child = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_DELIVERY_BEFORE_CLAIM", &before.path)
            .env("RIMZ_TEST_RENDEZVOUS_HOLD_SECS", "60")
            .args(["agents", "compact", "@claude"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = before.arrive();
        let store = env.store();
        let command = store.list_messages().unwrap().remove(0);
        if !delivered {
            let observation = AgentLifecycleObservation::new(
                Some("sess-compact-race".into()),
                LifecycleSignal::CompactionEnded {
                    auto: Some(false),
                    failed: false,
                    echo: false,
                },
            );
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    "rimz-test",
                    "claude",
                    "PostCompact",
                    &observation,
                ))
                .unwrap();
        }
        run_success(
            traced_rimz(&env, &trace).args([
                "message",
                "deliver",
                "--message-id",
                command.message_id.as_str(),
            ]),
            "sibling compaction delivery",
        );
        if delivered {
            store
                .confirm_delivered_for_card(
                    &command.kind,
                    &command.agent_id,
                    command.agent_name.as_deref(),
                    rimz::store::writer::DeliveryAck::Compaction,
                    "rimz-test",
                )
                .unwrap();
        }
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if delivered {
            assert!(output.status.success(), "{stderr}");
            assert!(String::from_utf8_lossy(&output.stdout).starts_with("compacting @claude"));
            assert_eq!(
                trace_lines(&trace)
                    .iter()
                    .filter(|line| is_compact_command(line))
                    .count(),
                1
            );
        } else {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                stderr.contains(&format!(
                    "{}: compaction {}: agent compacted before this compaction was typed",
                    rimz::address::handle_with_name("@claude", command.agent_name.as_deref()),
                    command.message_id.shown()
                )) && !stderr.contains("never follows a compaction"),
                "{stderr}"
            );
            assert_no_report_pane_write(&trace);
        }
    }
}

#[test]
fn synthetic_compaction_preserves_post_claim_failure_reasons() {
    for compacting in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        run_hook(
            &env,
            json!({"hook_event_name": "SessionStart", "session_id": "sess-synthetic-claim"}),
            &[("ZELLIJ_PANE_ID", "3")],
        );
        let after = DeliveryRendezvous::new(&env, "synthetic-after");
        let trace = env.project_root.join("synthetic-claim.log");
        let mut command = traced_rimz(&env, &trace);
        command.env("RIMZ_TEST_DELIVERY_AFTER_CLAIM", &after.path);
        if !compacting {
            command.env("RIMZ_TEST_ZELLIJ_MODE", "fail-write");
        }
        let child = command
            .args(["agents", "compact", "@claude"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = after.arrive();
        let store = env.store();
        let held = store.list_messages().unwrap().remove(0);
        assert_eq!(held.status, MessageStatus::Claimed);
        if compacting {
            let observation = AgentLifecycleObservation::new(
                Some("sess-synthetic-claim".into()),
                LifecycleSignal::Compacting,
            );
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    "rimz-test",
                    "claude",
                    "PreCompact",
                    &observation,
                ))
                .unwrap();
        }
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let queued = message_by_id(&env, &held.message_id);
        assert_eq!(queued.status, MessageStatus::Queued);
        let reason = queued.last_error.expect("attempt's recorded reason");
        if compacting {
            assert_eq!(reason, "parked: waiting for compaction to finish");
        } else {
            assert!(
                reason.contains("simulated zellij write failure"),
                "{reason}"
            );
        }
    }
}

#[test]
fn command_delivery_parks_without_spending_an_attempt_when_compaction_starts_after_claim() {
    let env = Env::new();
    env.record(&env.project_root);
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-compact-park"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let store = env.store();
    let agent = store.snapshot_cached().unwrap().agents[0].clone();
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command);
    command.attempts = rimz::store::message::MAX_DELIVERY_ATTEMPTS - 1;
    queue_messages(&env, &[&command]);
    let after = DeliveryRendezvous::new(&env, "compact-after");
    let trace = env.project_root.join("compact-park.log");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_DELIVERY_AFTER_CLAIM", &after.path)
        .args([
            "message",
            "deliver",
            "--message-id",
            command.message_id.as_str(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = after.arrive();
    let held = message_by_id(&env, &command.message_id);
    let wake: Option<jiff::Timestamp> = std::fs::read(wake_stamp_path(&env))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).unwrap());
    let observation = AgentLifecycleObservation::new(
        Some("sess-compact-park".into()),
        LifecycleSignal::Compacting,
    );
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "PreCompact",
            &observation,
        ))
        .unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let parked = message_by_id(&env, &command.message_id);
    assert_eq!(parked.status, MessageStatus::Queued);
    assert_eq!(parked.attempts, command.attempts);
    assert_eq!(
        wake,
        Some(held.last_attempt_at.unwrap() + Duration::from_secs(15)),
        "delivery claim must arm recovery before the sender continues"
    );
    assert_no_report_pane_write(&trace);
}

#[test]
fn pane_writer_lock_is_shared_across_workspaces_and_released_on_drop() {
    use rimz::disk::lock::WorkspaceLock;
    use rimz::disk::paths::RuntimePaths;
    use rimz::ids::WorkspaceId;
    use rimz::mux::PaneWriter;

    let runtime_root = tempfile::tempdir().unwrap();
    let first = RuntimePaths::under(
        WorkspaceId::from_project_root(Path::new("/first")),
        runtime_root.path(),
    )
    .unwrap();
    let second = RuntimePaths::under(
        WorkspaceId::from_project_root(Path::new("/second")),
        runtime_root.path(),
    )
    .unwrap();
    let pane = PaneId::parse("tmux:%3").unwrap();
    let other = PaneId::parse("tmux:%4").unwrap();
    assert_eq!(first.pane_write_lock(&pane), second.pane_write_lock(&pane));
    let writer = PaneWriter::open(Some(&first), &pane, "room").unwrap();
    assert!(
        WorkspaceLock::try_acquire(&second.pane_write_lock(&pane))
            .unwrap()
            .is_none()
    );
    let other_writer = PaneWriter::open(Some(&second), &other, "room").unwrap();
    drop(writer);
    assert!(
        WorkspaceLock::try_acquire(&second.pane_write_lock(&pane))
            .unwrap()
            .is_some()
    );
    drop(other_writer);
    let unusual = PaneId::parse("tmux:../../outside").unwrap();
    assert_eq!(
        first.pane_write_lock(&unusual).parent(),
        first.pane_write_lock(&pane).parent()
    );
}

#[test]
fn boundary_dispatch_parks_behind_a_claimed_record() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-claim-blocker"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let store = env.store();
    let snapshot = store.snapshot_cached().unwrap();
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.kind.as_str() == "claude")
        .unwrap();
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        "/compact".to_owned(),
        DeliveryGate::Done,
    );
    command.body = MessageBody::Command;
    queue_messages(&env, &[&command]);
    assert!(
        store
            .claim_delivery_batch(
                &command.message_id,
                rimz::agents::AgentStatus::Idle,
                jiff::Timestamp::now(),
            )
            .unwrap()
            .is_some()
    );
    let trace = env.project_root.join("claimed-boundary.log");
    let output = run_success(
        traced_rimz(&env, &trace).args(["message", "@claude", "--", "after the command"]),
        "park behind claim",
    );
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("queued for @claude"));
    let queued = queued_id_from_stdout(&env, &output.stdout);
    assert_eq!(
        message_by_id(&env, &MessageId::parse(&queued).unwrap()).status,
        MessageStatus::Queued
    );
    assert_no_report_pane_write(&trace);
}

#[test]
fn pane_write_lock_holds_a_steer_behind_an_in_flight_command() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-pane-lock"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("pane-lock.log");
    let token = DeliveryRendezvous::new(&env, "token-written");
    let command = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_COMMAND_TOKEN_WRITTEN", &token.path)
        .env("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0")
        .args(["agents", "compact", "@claude"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = token.arrive();
    let before_lock = DeliveryRendezvous::new(&env, "before-lock");
    let mut steer = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_PANE_WRITE_BEFORE_LOCK", &before_lock.path)
        .args(["message", "--steer", "@claude", "--", "hello from coder"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    before_lock.arrive().write_all(&[1]).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let waiting = steer.try_wait().unwrap().is_none();
    let pasted = trace_lines(&trace)
        .iter()
        .any(|line| is_paste(line, &user_message("hello from coder")));
    release.write_all(&[1]).unwrap();
    assert!(command.wait_with_output().unwrap().status.success());
    assert!(steer.wait_with_output().unwrap().status.success());
    assert!(waiting && !pasted, "steer wrote inside the compact command");
    let lines = trace_lines(&trace);
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    let paste_at = lines
        .iter()
        .position(|line| is_paste(line, &user_message("hello from coder")))
        .unwrap();
    let enters_before_paste = lines[..paste_at]
        .iter()
        .filter(|line| is_enter_key(line))
        .count();
    assert_eq!(enters_before_paste, 1, "{lines:?}");
    assert_eq!(
        keys_after_text(&lines, "hello from coder"),
        send_now_keys("claude"),
        "{lines:?}"
    );
}

#[test]
fn agents_compact_types_the_native_command_and_refuses_a_repeat() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-manual-compact"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("manual-compact.log");
    let output = run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude"]),
        "manual compact",
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with(&format!(
            "compacting {} (msg_",
            named(&env, "sess-manual-compact", "@claude")
        ))
    );
    assert_compact_segments_then_enter(
        &trace_lines(&trace),
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    let messages = env.store().list_messages().expect("messages");
    assert_eq!(
        messages.len(),
        1,
        "an agent at rest gets the command and no continue: {messages:?}"
    );
    let command = &messages[0];
    assert_eq!(command.body, MessageBody::Command);
    assert_eq!(command.status, MessageStatus::Sent);
    assert_eq!(command.sender, MessageSender::Human);
    assert!(!command.automated);

    for hook in [
        None,
        Some("PreCompact"),
        Some("PostCompact"),
        Some("SessionStart"),
    ] {
        if let Some(hook) = hook {
            run_hook(
                &env,
                json!({
                    "hook_event_name": hook,
                    "session_id": "sess-manual-compact",
                    "trigger": "manual",
                    "source": "compact",
                }),
                &[("ZELLIJ_PANE_ID", "3")],
            );
        }
        let refused = traced_rimz(&env, &trace)
            .args(["agents", "compact", "@claude"])
            .output()
            .expect("repeat compact");
        assert_eq!(refused.status.code(), Some(1), "after {hook:?}");
        assert!(refused.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.starts_with(&format!(
                "error: {}: ",
                named(&env, "sess-manual-compact", "@claude")
            )),
            "{stderr}"
        );
        assert!(stderr.contains("compaction"), "after {hook:?}: {stderr}");
        if matches!(hook, Some("PostCompact" | "SessionStart")) {
            assert!(stderr.contains("never follows a compaction"), "{stderr}");
            assert!(stderr.contains(" ago "), "{stderr}");
        }
        assert_eq!(
            trace_lines(&trace)
                .iter()
                .filter(|line| is_compact_command(line))
                .count(),
            1,
            "repeat must not write after {hook:?}"
        );
    }
    let delivered = env.store().list_message_history().expect("history");
    assert!(delivered.iter().any(|message| {
        message.message_id == command.message_id && message.status == MessageStatus::Delivered
    }));

    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-manual-compact", "source": "resume"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let resumed = traced_rimz(&env, &trace)
        .args(["agents", "compact", "@claude"])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&resumed.stderr).contains("never follows a compaction"));

    for hook in ["UserPromptSubmit", "Stop"] {
        run_hook(
            &env,
            json!({
                "hook_event_name": hook,
                "session_id": "sess-manual-compact",
                "prompt": "continue the actual task",
            }),
            &[("ZELLIJ_PANE_ID", "3")],
        );
    }
    let next_trace = env.project_root.join("manual-compact-after-prompt.log");
    let output = run_success(
        traced_rimz(&env, &next_trace).args(["agents", "compact", "@claude", "--no-continue"]),
        "compact at rest with no continue",
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with(&format!(
            "compacting {} (msg_",
            named(&env, "sess-manual-compact", "@claude")
        ))
    );
    assert!(
        env.store()
            .list_messages()
            .unwrap()
            .iter()
            .all(|message| message.soft_compact.is_none()),
        "no continue at rest, with or without the flag"
    );
    assert_compact_segments_then_enter(
        &trace_lines(&next_trace),
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
}

#[test]
fn agents_compact_uses_configured_custom_and_bare_instructions() {
    for (configured, instruction, expected) in [
        (
            "keep the configured context",
            None,
            "keep the configured context",
        ),
        (
            "keep the configured context",
            Some("keep the open questions"),
            "keep the open questions",
        ),
        ("keep the configured context", Some(""), ""),
        ("", None, ""),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        run_hook(
            &env,
            json!({"hook_event_name": "SessionStart", "session_id": "sess-manual-instruction"}),
            &[("ZELLIJ_PANE_ID", "3")],
        );
        run_success(
            env.rimz()
                .args(["config", "set", "harness.compact_instruction", configured]),
            "set compact instruction",
        );
        let trace = env.project_root.join("manual-instruction.log");
        let mut cmd = traced_rimz(&env, &trace);
        cmd.args(["agents", "compact", "@claude"]);
        if let Some(instruction) = instruction {
            cmd.arg(instruction);
        }
        run_success(&mut cmd, "compact with instruction");
        let messages = env.store().list_messages().expect("messages");
        assert_eq!(messages.len(), 1);
        if !expected.is_empty() {
            assert_eq!(messages[0].text, format!("/compact {expected}"));
            assert_compact_segments_then_enter(&trace_lines(&trace), expected);
            continue;
        }
        assert_eq!(messages[0].text, "/compact");
        let lines = trace_lines(&trace);
        let writes: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("\taction\twrite-chars\t"))
            .collect();
        assert_eq!(writes.len(), 1, "{lines:?}");
        assert!(writes[0].ends_with("\t--\t/compact"), "{lines:?}");
        assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
    }
}

#[test]
fn agents_compact_uses_native_commands_and_refuses_unsupported_instructions() {
    for (kind, native) in [
        ("codex", Some("/compact")),
        ("antigravity", Some("/compact")),
        ("pi", Some("/compact")),
        ("qwen", Some("/compress")),
        ("amp", None),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        register_role_agent(
            &env,
            kind,
            "sess-native-compact",
            "coder",
            false,
            Some(TRACE_PANE),
        );
        let program = rimz::agents::spec_by_kind(kind).unwrap().bin_names[0];
        let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, program)]);
        let trace = env.project_root.join("native-compact.log");
        let refused = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args([
                "agents",
                "compact",
                "@coder-agent",
                "keep the open questions",
            ])
            .output()
            .expect("unsupported compact instruction");
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains(kind), "{stderr}");
        assert!(
            stderr.contains(if native.is_some() {
                "does not accept a compaction instruction"
            } else {
                "has no native compaction command"
            }),
            "{stderr}"
        );
        assert!(env.store().list_messages().expect("messages").is_empty());
        assert!(
            trace_lines(&trace)
                .iter()
                .all(|line| !line.contains("\taction\twrite"))
        );

        let output = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                TRACE_LISTING.replace("\"claude\"", &format!("\"{program}\"")),
            )
            .args(["agents", "compact", "@coder-agent"])
            .output()
            .expect("native compact");
        let Some(native) = native else {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("has no native compaction command")
            );
            assert!(env.store().list_messages().expect("messages").is_empty());
            assert!(
                trace_lines(&trace)
                    .iter()
                    .all(|line| !line.contains("\taction\twrite"))
            );
            continue;
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let messages = env.store().list_messages().expect("messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, native);
        assert_eq!(messages[0].body, MessageBody::Command);
        assert_eq!(messages[0].status, MessageStatus::Sent);
        let lines = trace_lines(&trace);
        let writes: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("\taction\twrite-chars\t"))
            .collect();
        assert_eq!(writes.len(), 1, "{lines:?}");
        assert!(writes[0].ends_with(&format!("\t--\t{native}")), "{lines:?}");
        assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
        assert!(
            !lines
                .iter()
                .any(|line| line.ends_with("\t27\t91\t49\t51\t59\t51\t117")),
            "a command presses no queue key: {lines:?}"
        );
    }
}

#[test]
fn synthetic_compaction_refusal_records_the_fifo_blocker() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "sess-compact-fifo"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("compact-fifo.log");
    let sent = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "60000")
            .args(["message", "@claude", "--", "go"]),
        "send unacknowledged FIFO head",
    );
    let prompt_id = MessageId::parse(&sent_id_from_stdout(&env, &sent.stdout)).expect("message id");
    assert_eq!(message_by_id(&env, &prompt_id).status, MessageStatus::Sent);
    let writes_before_compact = trace_lines(&trace).len();

    let output = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", "60000")
            .args(["agents", "compact", "@claude"]),
        "queue compaction behind FIFO head",
    );
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("queued compaction for @claude"));
    let messages = env.store().list_messages().expect("messages");
    let command = messages
        .iter()
        .find(|message| message.body == MessageBody::Command)
        .expect("queued compaction");
    assert_eq!(command.status, MessageStatus::Queued);
    assert_eq!(
        command.last_error.as_deref(),
        Some(format!("blocked: behind {prompt_id}").as_str()),
    );
    assert!(
        trace_lines(&trace)[writes_before_compact..]
            .iter()
            .all(|line| !line.contains("\taction\twrite")),
        "a refused compaction must not reach the pane",
    );
}

#[test]
fn compaction_left_queued_arms_the_elder_wake() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-compact-wake",
        "feature-compact-wake",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    assert!(!wake_stamp_path(&env).exists());
    let trace = env.project_root.join("queued-compact-wake.log");
    let output = run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude", "--no-continue"]),
        "queue running compact",
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with(&format!(
            "queued compaction for {} (msg_",
            named(&env, "sess-compact-wake", "@claude")
        ))
    );
    let messages = env.store().list_messages().expect("messages");
    assert_eq!(messages.len(), 1);
    let command = &messages[0];
    assert_eq!(command.status, MessageStatus::Queued);
    assert_eq!(command.body, MessageBody::Command);
    assert!(
        command.expires_at().is_none(),
        "operator commands do not expire"
    );
    let wake: Option<jiff::Timestamp> = serde_json::from_slice(
        &std::fs::read(wake_stamp_path(&env)).expect("queued compaction must arm the elder wake"),
    )
    .expect("wake stamp json");
    let wake = wake.expect("queued compaction wake deadline");
    assert!(
        wake <= jiff::Timestamp::now(),
        "queued compaction must be due"
    );
    assert!(
        trace_lines(&trace)
            .iter()
            .all(|line| !line.contains("\taction\twrite"))
    );
}

#[test]
fn expired_automatic_command_releases_fifo_without_a_sweep_and_is_audited() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(
        &env,
        "claude",
        "sess-expiry",
        "expiry",
        false,
        Some(TRACE_PANE),
    );
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("command-expiry.log");
    let store = env.store();
    let receiver = store.snapshot_cached().unwrap().agents[0].clone();
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(receiver.lane_name())
    .with_sender(MessageSender::System)
    .with_body(MessageBody::Command)
    .with_automated(true);
    command.message_id = fixed_message_id(1);
    // Backdate rather than race a timer: only the short child-process override
    // expires this record, and the queued state stays open until the explicit sweep.
    command.enqueued_at = jiff::Timestamp::now() - Duration::from_secs(2);
    queue_messages(&env, &[&command]);
    let mut send = traced_rimz(&env, &trace);
    let output = run_success(
        send.env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "@expiry-agent", "stage notice"]),
        "send past expired command",
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with("sent to @expiry"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        message_by_id(&env, &command.message_id).status,
        MessageStatus::Queued
    );
    assert!(store.list_message_history().unwrap().is_empty());
    assert_text_then_enter(&trace, &user_message("stage notice"));
    let shown = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "show", command.message_id.as_str(), "--json"]),
        "show uncleared expiry",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["delivery"]["check"]["expiry"]["expired"], true);
    let shown = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "show", command.message_id.as_str()]),
        "show expiry verdict",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("expired: automatic command valid for 1s, queued"),
        "{shown}"
    );
    assert!(shown.contains("the next sweep records it expired"));
    assert!(!shown.contains("force now:"));
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "sweep"]),
        "clean expired command",
    );
    let expired = store.list_message_history().unwrap().remove(0);
    assert_eq!(expired.status, MessageStatus::Expired);
    assert_eq!(
        expired.last_error.as_deref(),
        Some("expired: automatic command not delivered within 1s of queueing")
    );
    let shown = run_success(
        env.rimz()
            .args(["message", "show", command.message_id.as_str()]),
        "show cleaned expiry",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("expired") && shown.contains(expired.last_error.as_deref().unwrap()),
        "{shown}"
    );
    assert_eq!(
        list_message_ids(
            &env,
            &[
                "message", "list", "--system", "--all", "--status", "expired", "--json"
            ],
            None
        ),
        vec![command.message_id.to_string()]
    );
    let event = env
        .read_events()
        .into_iter()
        .find(|event| event.method == "message.expired")
        .unwrap();
    assert_eq!(event.params_value()["reason"], expired.last_error.unwrap());
    assert!(
        !trace_lines(&trace)
            .iter()
            .any(|line| is_compact_command(line))
    );
    let confirmed = store
        .confirm_delivered_for_card(
            &receiver.kind,
            &receiver.agent_id,
            receiver.name.as_deref(),
            rimz::store::writer::DeliveryAck::TurnStarted {
                prompt: Some(&user_message("stage notice")),
            },
            "rimz-test",
        )
        .unwrap();
    assert_eq!(confirmed.len(), 1);
    let mut old_prompt = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "old prompt".to_owned(),
        DeliveryGate::Done,
    );
    old_prompt.message_id = fixed_message_id(2);
    old_prompt.enqueued_at = jiff::Timestamp::UNIX_EPOCH;
    queue_messages(&env, &[&old_prompt]);
    let output = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "@expiry-agent", "later prompt"]),
        "send behind old prompt",
    );
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.starts_with("queued for @expiry"), "{output}");
    let later = store
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.text == "later prompt")
        .unwrap();
    let shown = run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .env("RIMZ_MESSAGE_COMMAND_VALIDITY_MS", "1000")
            .args(["message", "show", later.message_id.as_str(), "--json"]),
        "show old prompt blocker",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        shown["delivery"]["check"]["fifo"]["blocker"],
        old_prompt.message_id.as_str()
    );
}

#[test]
fn expired_automatic_command_cannot_be_forced_into_the_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_role_agent(
        &env,
        "claude",
        "sess-expiry",
        "expiry",
        false,
        Some(TRACE_PANE),
    );
    let panes = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
    let trace = env.project_root.join("forced-expiry.log");
    let receiver = env.store().snapshot_cached().unwrap().agents[0].clone();
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System)
    .with_body(MessageBody::Command)
    .with_automated(true);
    command.enqueued_at = jiff::Timestamp::now() - Duration::from_secs(600);
    queue_messages(&env, &[&command]);
    for verb in ["steer", "interrupt"] {
        let output = traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args(["message", verb, command.message_id.as_str(), "--force"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{verb}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("expired: automatic command valid for 10m")
        );
    }
    run_success(
        traced_rimz(&env, &trace)
            .env("RIMZ_TEST_PANE_LIST", &panes)
            .args([
                "message",
                "deliver",
                "--message-id",
                command.message_id.as_str(),
            ]),
        "deliver expired command",
    );
    assert_eq!(
        message_by_id(&env, &command.message_id).status,
        MessageStatus::Queued
    );
    assert!(
        !trace_lines(&trace)
            .iter()
            .any(|line| line.contains("\taction\twrite")),
        "{:?}",
        trace_lines(&trace)
    );
}

#[test]
fn idle_compaction_after_registration_at_rest_waits_then_delivers_once() {
    let (env, trace) = compact_race_agent();
    compact_race_hook_payload(
        &env,
        &trace,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-race",
            "source": "resume",
        }),
    );
    let receiver = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert!(receiver.turn_started_at > receiver.turn_ended_at);
    assert_eq!(receiver.last_request_at(), receiver.turn_ended_at);
    // Hold the command behind a FIFO head until the explicit delivery below.
    let head = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        "preceding boundary message".to_owned(),
        DeliveryGate::Done,
    );
    queue_messages(&env, &[&head]);
    let id = MessageId::new();
    let outcome = rimz::message::compact::send_compact(
        &env.resolve_workspace(&env.project_root),
        &env.store(),
        rimz::message::compact::CompactRequest {
            premises: rimz::store::message::Premise::NONE,
            message_id: id.clone(),
            agent: &receiver,
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            command: rimz::agents::compact_command(
                &receiver,
                &rimz::config::HarnessConfig::default(),
            )
            .unwrap(),
            sender: MessageSender::System,
            automated: true,
            idle: true,
            continue_text: None,
            hard: false,
        },
    );
    assert!(
        matches!(
            outcome,
            Ok(rimz::message::compact::CompactOutcome::Queued { .. })
        ),
        "expected a queued idle compaction after registration at rest, got {outcome:?}"
    );
    assert_eq!(message_by_id(&env, &id).status, MessageStatus::Queued);
    assert_eq!(
        message_by_id(&env, &id).idle_since,
        receiver.turn_started_at.max(receiver.turn_ended_at)
    );
    env.store()
        .cancel_message(&head.message_id, "test", "open the FIFO gate")
        .unwrap();
    run_success(
        traced_rimz(&env, &trace).args(["message", "deliver", "--message-id", id.as_str()]),
        "deliver idle compaction after registration at rest",
    );
    let settled = wait_for_compaction_settlement(&env, &trace, &id);
    let lines = trace_lines(&trace);
    assert_eq!(settled.status, MessageStatus::Sent, "trace={lines:?}");
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
}

#[test]
fn idle_compaction_is_canceled_when_a_resumed_parked_turn_ends() {
    let (env, trace) = compact_race_agent();
    compact_race_hook_payload(
        &env,
        &trace,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-race",
            "background_tasks": [{"status": "running"}],
        }),
    );
    let receiver = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert_eq!(receiver.status, rimz::agents::AgentStatus::Running);
    assert_eq!(receiver.phase, rimz::agents::TurnPhase::Parked);
    compact_race_hook(&env, &trace, "UserPromptSubmit");
    let resumed = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert_eq!(resumed.turn_started_at, receiver.turn_started_at);
    assert_eq!(resumed.phase, rimz::agents::TurnPhase::Reasoning);
    let id = MessageId::new();
    let outcome = rimz::message::compact::send_compact(
        &env.resolve_workspace(&env.project_root),
        &env.store(),
        rimz::message::compact::CompactRequest {
            premises: rimz::store::message::Premise::NONE,
            message_id: id.clone(),
            agent: &receiver,
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            command: rimz::agents::compact_command(
                &receiver,
                &rimz::config::HarnessConfig::default(),
            )
            .unwrap(),
            sender: MessageSender::System,
            automated: true,
            idle: true,
            continue_text: None,
            hard: false,
        },
    );
    assert!(matches!(
        outcome,
        Ok(rimz::message::compact::CompactOutcome::Queued { .. })
    ));
    compact_race_hook(&env, &trace, "Stop");
    let ended = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert_eq!(ended.turn_started_at, receiver.turn_started_at);
    assert!(ended.turn_ended_at > receiver.turn_ended_at);
    let settled = wait_for_compaction_settlement(&env, &trace, &id);
    let lines = trace_lines(&trace);
    assert_eq!(
        settled.status,
        MessageStatus::Canceled,
        "status={:?}, trace={lines:?}",
        settled.status
    );
    assert_eq!(
        settled.last_error.as_deref(),
        Some("agent took a turn after this idle compaction was queued")
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\taction\twrite") || is_enter_key(line)),
        "trace={lines:?}"
    );
}

#[test]
fn queued_idle_compaction_is_canceled_after_registration_at_rest() {
    let (env, trace, command) = queue_compact_command(true);
    compact_race_hook_payload(
        &env,
        &trace,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-race",
            "source": "resume",
        }),
    );
    let reset = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert!(reset.turn_started_at > command.idle_since);
    run_success(
        traced_rimz(&env, &trace).args(["message", "sweep"]),
        "sweep idle compaction after registration at rest",
    );
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    let lines = trace_lines(&trace);
    assert_eq!(settled.status, MessageStatus::Canceled, "trace={lines:?}");
    assert_eq!(
        settled.last_error.as_deref(),
        Some("agent took a turn after this idle compaction was queued")
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\taction\twrite") || is_enter_key(line)),
        "trace={lines:?}"
    );
}

#[test]
fn queued_idle_compaction_survives_a_keepalive_ping() {
    let (env, trace, command) = queue_compact_command(true);
    let receiver = env.store().snapshot_cached().unwrap().agents[0].clone();
    compact_race_hook_payload(
        &env,
        &trace,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-race",
            "prompt": "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nKeep warm.",
        }),
    );
    let ping = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert!(ping.ping_turn);
    assert_eq!(ping.turn_started_at, receiver.turn_started_at);
    assert_eq!(ping.turn_ended_at, receiver.turn_ended_at);
    compact_race_hook(&env, &trace, "Stop");
    let closed = env.store().snapshot_cached().unwrap().agents[0].clone();
    assert!(!closed.ping_turn);
    assert!(closed.pinged_at > receiver.turn_ended_at);
    assert_eq!(closed.turn_started_at, receiver.turn_started_at);
    assert_eq!(closed.turn_ended_at, receiver.turn_ended_at);
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    let lines = trace_lines(&trace);
    assert_eq!(settled.status, MessageStatus::Sent, "trace={lines:?}");
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(lines.iter().filter(|line| is_enter_key(line)).count(), 1);
}

#[test]
fn queued_idle_compaction_is_canceled_after_a_real_turn() {
    let (env, trace, command) = queue_compact_command(true);
    compact_race_hook(&env, &trace, "UserPromptSubmit");
    let receiver = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .clone();
    assert!(receiver.turn_started_at > Some(command.enqueued_at));
    compact_race_hook(&env, &trace, "Stop");
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    let lines = trace_lines(&trace);
    let pane_trace = lines
        .iter()
        .filter(|line| line.contains("\taction\twrite") || is_enter_key(line))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        settled.status,
        MessageStatus::Canceled,
        "status={:?}, pane trace:\n{pane_trace}",
        settled.status
    );
    assert_eq!(
        settled.last_error.as_deref(),
        Some("agent took a turn after this idle compaction was queued")
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\taction\twrite") || is_enter_key(line)),
        "trace={lines:?}"
    );
    let shown = run_success(
        env.rimz()
            .args(["message", "show", command.message_id.as_str()]),
        "show canceled idle compaction",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains(settled.last_error.as_deref().unwrap()),
        "{shown}"
    );
    let events = env.read_events();
    assert!(
        events.iter().any(|event| {
            event.method == "message.canceled"
                && event.params_value()["message_id"] == command.message_id.as_str()
                && event.params_value()["reason"] == settled.last_error.as_deref().unwrap()
        }),
        "events={events:?}"
    );
}

#[test]
fn idle_compaction_first_attempt_keeps_its_cancellation_reason() {
    let (env, trace, command) = queue_compact_command(true);
    let receiver = env.store().snapshot_cached().unwrap().agents[0].clone();
    let store = env.store();
    store
        .cancel_message(&command.message_id, "test", "replace fixture command")
        .unwrap();
    compact_race_hook(&env, &trace, "UserPromptSubmit");
    let outcome = rimz::message::compact::send_compact(
        &env.resolve_workspace(&env.project_root),
        &store,
        rimz::message::compact::CompactRequest {
            premises: rimz::store::message::Premise::NONE,
            message_id: MessageId::new(),
            agent: &receiver,
            pane_id: command.pane_id.unwrap(),
            command: command.text,
            sender: MessageSender::System,
            automated: true,
            idle: true,
            continue_text: None,
            hard: false,
        },
    );
    let reason = match outcome {
        Err(rimz::message::compact::CompactErr::Settled { reason, .. }) => reason,
        other => panic!("expected a settled idle compaction, got {other:?}"),
    };
    assert_eq!(
        reason,
        "agent took a turn after this idle compaction was queued"
    );
    let lines = trace_lines(&trace);
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\taction\twrite") || is_enter_key(line)),
        "trace={lines:?}"
    );
}

#[test]
fn queued_idle_compaction_delivers_once_when_the_turn_stamp_ties() {
    let (env, trace, command) = queue_compact_command(true);
    let receiver = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .clone();
    assert_eq!(
        receiver.turn_started_at.max(receiver.turn_ended_at),
        command.idle_since
    );
    run_success(
        traced_rimz(&env, &trace).args([
            "message",
            "deliver",
            "--message-id",
            command.message_id.as_str(),
        ]),
        "deliver tied idle compaction",
    );
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    let lines = trace_lines(&trace);
    assert_eq!(settled.status, MessageStatus::Sent, "trace={lines:?}");
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(
        lines.iter().filter(|line| is_enter_key(line)).count(),
        1,
        "trace={lines:?}"
    );
}

#[test]
fn queued_compact_first_command_survives_a_later_turn() {
    let (env, trace, command) = queue_compact_command(false);
    compact_race_hook(&env, &trace, "UserPromptSubmit");
    let receiver = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .clone();
    assert!(receiver.turn_started_at > Some(command.enqueued_at));
    compact_race_hook(&env, &trace, "Stop");
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    let lines = trace_lines(&trace);
    assert_eq!(settled.status, MessageStatus::Sent, "trace={lines:?}");
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(
        lines.iter().filter(|line| is_enter_key(line)).count(),
        1,
        "trace={lines:?}"
    );
}

#[test]
fn manual_compaction_queues_behind_a_lapsed_idle_compaction() {
    let (env, trace, command) = queue_compact_command(true);
    compact_race_hook(&env, &trace, "UserPromptSubmit");
    let output = run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude"]),
        "queue manual compaction behind lapsed idle compaction",
    );
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.starts_with("queued compaction for @claude"),
        "{output}"
    );
    let manual = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id != command.message_id)
        .unwrap();
    assert_eq!(manual.status, MessageStatus::Queued);
    assert_eq!(manual.idle_since, None);
    compact_race_hook(&env, &trace, "Stop");
    let settled = wait_for_compaction_settlement(&env, &trace, &command.message_id);
    assert_eq!(settled.status, MessageStatus::Canceled);
    let wake: Option<jiff::Timestamp> =
        serde_json::from_slice(&std::fs::read(wake_stamp_path(&env)).unwrap()).unwrap();
    assert!(
        wake.is_some(),
        "cancel must leave the next head armed: {wake:?}"
    );
    run_success(
        traced_rimz(&env, &trace).args(["message", "sweep"]),
        "drive next head after idle cancellation",
    );
    let sent = wait_for_compaction_settlement(&env, &trace, &manual.message_id);
    let lines = trace_lines(&trace);
    assert_eq!(sent.status, MessageStatus::Sent, "trace={lines:?}");
    assert_compact_segments_then_enter(
        &lines,
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(
        lines.iter().filter(|line| is_enter_key(line)).count(),
        1,
        "trace={lines:?}"
    );
}

fn queue_compact_command(idle_tagged: bool) -> (Env, PathBuf, MessageRecord) {
    let (env, trace) = compact_race_agent();
    let receiver = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .clone();
    let mut command = MessageRecord::new(
        env.workspace_id.clone(),
        &receiver,
        rimz::agents::compact_command(&receiver, &rimz::config::HarnessConfig::default()).unwrap(),
        DeliveryGate::Done,
    )
    .with_channel(receiver.lane_name())
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, "terminal_3"))
    .with_sender(MessageSender::System)
    .with_body(MessageBody::Command)
    .with_automated(true);
    command.compacted_context_tokens = receiver
        .context_fill()
        .and_then(rimz::agents::context::reading::ContextFill::tokens);
    if idle_tagged {
        command.idle_since = receiver.turn_started_at.max(receiver.turn_ended_at);
    }
    queue_messages(&env, &[&command]);
    (env, trace, command)
}

fn compact_race_agent() -> (Env, PathBuf) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-race",
        "feature-race",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("compact-race.log");
    compact_race_hook(&env, &trace, "Stop");
    (env, trace)
}

fn compact_race_hook(env: &Env, trace: &Path, event: &str) {
    compact_race_hook_payload(
        env,
        trace,
        json!({
            "hook_event_name": event,
            "session_id": "sess-race",
            "worktree_branch": "feature-race",
            "prompt": "real work",
        }),
    );
}

fn compact_race_hook_payload(env: &Env, trace: &Path, payload: serde_json::Value) {
    let shim = zellij_trace_shim();
    run_hook(
        env,
        payload,
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().unwrap()),
            ("RIMZ_TEST_ZELLIJ_LOG", trace.to_str().unwrap()),
            ("RIMZ_TEST_ZELLIJ_LIST_PANES", TRACE_LISTING),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
            ("RIMZ_MESSAGE_INTERVAL_MS", "0"),
            ("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0"),
        ],
    );
}

fn wait_for_compaction_settlement(env: &Env, trace: &Path, id: &MessageId) -> MessageRecord {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (live, history) = env.store().list_messages_and_history().unwrap();
        let record = live
            .into_iter()
            .chain(history)
            .find(|record| &record.message_id == id)
            .unwrap();
        let lines = trace_lines(trace);
        if record.status.is_terminal()
            || (record.status == MessageStatus::Sent && lines.iter().any(|line| is_enter_key(line)))
        {
            return record;
        }
        assert!(
            Instant::now() < deadline,
            "status={:?}, trace={lines:?}",
            record.status
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn agents_compact_queues_for_a_running_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-queued-compact",
        "feature-queued-compact",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("queued-compact.log");
    let output = run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude"]),
        "queue running compact",
    );
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.starts_with(&format!(
            "queued compaction for {} (msg_",
            named(&env, "sess-queued-compact", "@claude")
        )) && receipt
            .trim_end()
            .ends_with("is running; delivers at its next turn boundary, with no continue after"),
        "{receipt}"
    );
    let messages = env.store().list_messages().expect("messages");
    assert_eq!(messages.len(), 1, "{messages:?}");
    let command = &messages[0];
    assert_eq!(command.status, MessageStatus::Queued);
    assert_eq!(command.body, MessageBody::Command);
    assert_eq!(command.gate, DeliveryGate::Done);
    let listed = list_message_ids(
        &env,
        &[
            "message", "list", "--all", "--system", "--status", "queued", "--json",
        ],
        None,
    );
    assert_eq!(listed, vec![command.message_id.to_string()]);
    let joined = run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude"]),
        "repeat queued compact",
    );
    assert_eq!(
        String::from_utf8_lossy(&joined.stdout).trim_end(),
        format!(
            "compaction {} is already queued for {}; delivers at its next turn boundary, with no continue after",
            command.message_id.shown(),
            named(&env, "sess-queued-compact", "@claude")
        )
    );
    assert_eq!(env.store().list_messages().expect("messages").len(), 1);
    assert!(
        trace_lines(&trace)
            .iter()
            .all(|line| !line.contains("\taction\twrite"))
    );

    let shim = zellij_trace_shim();
    run_hook(
        &env,
        json!({
            "hook_event_name": "Stop",
            "session_id": "sess-queued-compact",
            "worktree_branch": "feature-queued-compact",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim.to_str().expect("shim path")),
            ("RIMZ_TEST_ZELLIJ_LOG", trace.to_str().expect("trace path")),
            ("RIMZ_TEST_ZELLIJ_LIST_PANES", TRACE_LISTING),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
            ("RIMZ_MESSAGE_INTERVAL_MS", "0"),
            ("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0"),
        ],
    );
    wait_for_message_event(&env, "message.sent", Duration::from_secs(5));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !trace_lines(&trace).iter().any(|line| is_enter_key(line)) {
        assert!(
            Instant::now() < deadline,
            "queued compact never pressed Enter"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_compact_segments_then_enter(
        &trace_lines(&trace),
        rimz::config::HarnessConfig::default().compact_instruction(rimz::config::CompactSeat::Solo),
    );
    assert_eq!(
        message_by_id(&env, &command.message_id).status,
        MessageStatus::Sent
    );
}

#[test]
fn queued_compaction_is_rejected_after_a_native_manual_compaction() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(
        &env,
        "sess-native-repeat",
        "feature-native-repeat",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let trace = env.project_root.join("native-repeat.log");
    run_success(
        traced_rimz(&env, &trace).args(["agents", "compact", "@claude"]),
        "queue compact before native compaction",
    );
    let command = env.store().list_messages().unwrap().remove(0);
    let shim = zellij_trace_shim();
    for hook in ["PreCompact", "PostCompact", "SessionStart"] {
        run_hook(
            &env,
            json!({"hook_event_name": hook, "session_id": "sess-native-repeat", "trigger": "manual", "source": "compact"}),
            &[
                ("ZELLIJ_PANE_ID", "3"),
                ("RIMZ_ZELLIJ_BIN", shim.to_str().unwrap()),
                ("RIMZ_TEST_ZELLIJ_LOG", trace.to_str().unwrap()),
                ("RIMZ_MESSAGE_SETTLE_MS", "0"),
                ("RIMZ_MESSAGE_INTERVAL_MS", "0"),
                ("RIMZ_MESSAGE_COMMAND_SUBMIT_DELAY_MS", "0"),
            ],
        );
    }
    run_success(
        traced_rimz(&env, &trace).args(["message", "sweep"]),
        "sweep obsolete compaction",
    );
    wait_for_message_event(&env, "message.canceled", Duration::from_secs(5));
    let settled = env
        .store()
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == command.message_id)
        .expect("settled command");
    assert_eq!(settled.status, MessageStatus::Canceled);
    assert_eq!(
        settled.last_error.as_deref(),
        Some("agent compacted before this compaction was typed")
    );
    assert!(
        trace_lines(&trace)
            .iter()
            .all(|line| !line.contains("\taction\twrite"))
    );
}

#[test]
fn smart_compact_sends_the_configured_instruction() {
    for (configured, expected_instruction) in [
        ("keep the open questions", Some("keep the open questions")),
        ("", None),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        register_resting_agent(
            &env,
            "sess-ac-instruction",
            "feature-ac-instruction",
            &[("ZELLIJ_PANE_ID", "3")],
        );
        seed_context_fill(&env, "sess-ac-instruction", 80);
        run_success(
            env.rimz()
                .args(["config", "set", "harness.compact_instruction", configured]),
            "set compact instruction",
        );

        let trace_log = env.project_root.join("zellij-ac-instruction-trace.log");
        run_traced_smart_compact(&env, &trace_log, "go");
        let lines = trace_lines(&trace_log);
        if let Some(instruction) = expected_instruction {
            assert_compact_segments_then_enter(&lines, instruction);
            continue;
        }
        let compact_at = lines
            .iter()
            .position(|line| {
                line.ends_with("\taction\twrite-chars\t--pane-id\tterminal_3\t--\t/compact")
            })
            .expect("bare compact command trace");
        let enter_at = lines[compact_at + 1..]
            .iter()
            .position(|line| is_enter_key(line))
            .map(|at| compact_at + 1 + at)
            .expect("compact Enter trace");
        assert!(
            lines[compact_at + 1..enter_at]
                .iter()
                .all(|line| !line.contains("\taction\twrite-chars\t--pane-id\t")),
            "a bare command must remain one raw write; trace: {lines:?}"
        );
    }
}

#[test]
fn smart_compact_types_the_slash_token_apart_from_its_instruction() {
    let harness = rimz::config::HarnessConfig::default();
    let instruction = harness.compact_instruction(rimz::config::CompactSeat::Solo);
    assert!(
        instruction.len() > 800,
        "the regression instruction must exceed Claude's paste threshold"
    );
    let env = Env::new();
    env.record(&env.project_root);
    register_resting_agent(
        &env,
        "sess-ac-segments",
        "feature-ac-segments",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-ac-segments", 80);

    let trace_log = env.project_root.join("zellij-ac-segments-trace.log");
    run_traced_smart_compact(&env, &trace_log, "go");

    assert_compact_segments_then_enter(&trace_lines(&trace_log), instruction);
}

#[test]
fn codex_compact_first_rebinds_queued_prompts_to_the_compaction_continuation() {
    let (env, panes) = interrupt_fixture("codex");
    let kind = AgentKind::new_unchecked("codex");
    let pane = PaneId::from_parts(MuxName::Zellij, TRACE_PANE);
    append_lifecycle(
        &env,
        "codex",
        "Stop",
        "sess-interrupt",
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
        |observation| {
            observation.pane_id = Some(pane.clone());
            rimz::testkit::set_usage_tokens(&mut observation.usage, 120_000);
        },
    );
    let store = env.store();
    let agent = store
        .agent_with_context(&kind, &"sess-interrupt".into(), rimz::RuntimeScope::Runtime)
        .unwrap()
        .unwrap();
    let mut first = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "ordinary compact-first prompt".into(),
        DeliveryGate::Done,
    );
    first.auto_compact = Some(AutoCompact::Tokens(100_000));
    store.queue_message(&first, "rimz-test").unwrap();
    let second = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "next ordinary prompt".into(),
        DeliveryGate::Done,
    );
    store.queue_message(&second, "rimz-test").unwrap();
    let deliver = || {
        run_success(
            traced_rimz(&env, "compact-continuation.log")
                .env("RIMZ_TEST_PANE_LIST", &panes)
                .env("RIMZ_MESSAGE_SETTLE_MS", "0")
                .env("RIMZ_MESSAGE_INTERVAL_MS", "0")
                .args([
                    "message",
                    "deliver",
                    "--message-id",
                    first.message_id.as_str(),
                ]),
            "compact-first boundary delivery",
        );
    };
    deliver();
    let trace = env.project_root.join("compact-continuation.log");
    assert!(
        trace_lines(&trace)
            .iter()
            .any(|line| is_compact_command(line))
    );
    assert!(
        !trace_lines(&trace)
            .iter()
            .any(|line| is_paste(line, &first.text))
    );
    let mut observation = AgentLifecycleObservation::new(
        Some("continued-compact".into()),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
    );
    observation.compacted_from = Some(agent.agent_id.clone());
    observation.pane_id = Some(pane);
    rimz::testkit::set_usage_tokens(&mut observation.usage, 20_000);
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: "rimz-test",
            agent_kind: kind.clone(),
            event_name: "PostCompact",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
    deliver();
    for original in [&first, &second] {
        let record = message_by_id(&env, &original.message_id);
        assert_eq!(record.status, MessageStatus::Sent, "{}", original.text);
        assert_eq!(record.agent_id.as_str(), "continued-compact");
        assert_eq!(record.enqueued_at, original.enqueued_at);
    }
    let delivered = store
        .confirm_delivered_for_card(
            &kind,
            &"continued-compact".into(),
            None,
            rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
            "rimz-test",
        )
        .unwrap();
    assert_eq!(delivered.len(), 2);
}

#[test]
fn boundary_auto_compact_defers_prompt_until_compaction_ends() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-ac-boundary",
            "worktree_branch": "feature-ac-boundary",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-ac-boundary", 80);

    let trace_log = env.project_root.join("zellij-ac-boundary-trace.log");
    let out = run_success(
        traced_rimz(&env, "zellij-ac-boundary-trace.log")
            .env("RIMZ_MESSAGE_INTERVAL_MS", "0")
            .args([
                "message",
                "@claude",
                "--smart-compact",
                "70%",
                "--",
                "go after compact",
            ]),
        "boundary smart compact",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("delivers when compaction completes"),
        "{stdout}"
    );
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_compact_command(line)).count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("go after compact")))
            .count(),
        0
    );

    let messages = env.store().list_messages().expect("messages");
    let command = messages
        .iter()
        .find(|message| message.body == MessageBody::Command)
        .expect("compact command");
    let prompt = messages
        .iter()
        .find(|message| message.body == MessageBody::Prompt)
        .expect("deferred prompt");
    assert_eq!(command.status, MessageStatus::Sent);
    assert_eq!(command.sender, MessageSender::System);
    assert_eq!(prompt.status, MessageStatus::Queued);
    assert_eq!(prompt.attempts, 0);
    let prompt_id = prompt.message_id.clone();

    run_hook(
        &env,
        json!({
            "hook_event_name": "PreCompact",
            "session_id": "sess-ac-boundary",
            "worktree_branch": "feature-ac-boundary",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let shim = zellij_trace_shim();
    let shim = shim.to_str().expect("utf-8 shim path");
    let trace = trace_log.to_str().expect("utf-8 trace path");
    run_hook(
        &env,
        json!({
            "hook_event_name": "PostCompact",
            "session_id": "sess-ac-boundary",
            "trigger": "manual",
            "worktree_branch": "feature-ac-boundary",
        }),
        &[
            ("ZELLIJ_PANE_ID", "3"),
            ("RIMZ_ZELLIJ_BIN", shim),
            ("RIMZ_TEST_ZELLIJ_LOG", trace),
            ("RIMZ_TEST_ZELLIJ_LIST_PANES", TRACE_LISTING),
            ("RIMZ_MESSAGE_SETTLE_MS", "0"),
            ("RIMZ_MESSAGE_INTERVAL_MS", "0"),
        ],
    );
    wait_for_text_then_enter(&trace_log, &user_message("go after compact"));

    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_compact_command(line)).count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("go after compact")))
            .count(),
        1
    );
    let sent = message_by_id(&env, &prompt_id);
    assert_eq!(sent.status, MessageStatus::Sent);
    assert_eq!(sent.attempts, 1);
    assert_eq!(sent.unconfirmed_sends, 0);

    run_hook(
        &env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-ac-boundary",
            "prompt": user_message("go after compact"),
            "worktree_branch": "feature-ac-boundary",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let delivered = env
        .store()
        .list_message_history()
        .expect("history")
        .into_iter()
        .find(|message| message.message_id == prompt_id)
        .expect("delivered prompt");
    assert_eq!(delivered.status, MessageStatus::Delivered);
    assert_eq!(delivered.attempts, 1);
    assert_eq!(delivered.unconfirmed_sends, 0);
}

#[test]
fn boundary_auto_compact_at_a_spent_window_writes_the_prompt_uncompacted() {
    let usable = json!({"known": {"remaining_usd": 20.0}});
    for (case, extra_credits, entitlement, compacts) in [
        ("no paid extra usage", None, json!("ok"), false),
        (
            "paid extra usage disabled",
            Some(json!("disabled")),
            json!("ok"),
            false,
        ),
        (
            "a lapsed entitlement",
            Some(usable.clone()),
            json!({"lapsed": {"since_ms": 1}}),
            false,
        ),
        (
            "usable paid extra usage",
            Some(usable.clone()),
            json!("ok"),
            true,
        ),
    ] {
        assert_spent_window_compact_first(case, extra_credits, entitlement, compacts);
    }
}

/// Sends a smart-compact message to a full agent whose 5-hour window is spent, with
/// `extra_credits` on its login, and checks the compaction goes first only when `compacts`.
fn assert_spent_window_compact_first(
    case: &str,
    extra_credits: Option<serde_json::Value>,
    entitlement: serde_json::Value,
    compacts: bool,
) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    run_hook(
        &env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "sess-ac-spent",
            "worktree_branch": "feature-ac-spent",
        }),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-ac-spent", 80);
    env.runtime_paths().ensure_dirs().unwrap();
    let login = rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"));
    env.publish_rate_limits(&rimz::agents::account::RateLimitsCache {
        entries: [(
            login.clone().into(),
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
    if let Some(extra_credits) = extra_credits {
        let now_ms = jiff::Timestamp::now().as_millisecond();
        std::fs::write(
            env.runtime_paths().shared_credits_path(),
            serde_json::to_vec(&json!({
                "refreshed_at_ms": now_ms,
                "logins": {(login.to_string()): {
                    "ok": true,
                    "observed_at_ms": now_ms,
                    "entitlement": entitlement,
                    "extra_credits": extra_credits,
                }}
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let trace_log = env.project_root.join("zellij-ac-spent-trace.log");
    let out = run_success(
        traced_rimz(&env, "zellij-ac-spent-trace.log")
            .env("RIMZ_MESSAGE_INTERVAL_MS", "0")
            .args([
                "message",
                "@claude",
                "--smart-compact",
                "70%",
                "--",
                "go without compact",
            ]),
        "boundary smart compact at a spent window",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.contains("delivers when compaction completes"),
        compacts,
        "{case}: {stdout}"
    );
    let lines = trace_lines(&trace_log);
    assert_eq!(
        lines.iter().filter(|line| is_compact_command(line)).count(),
        usize::from(compacts),
        "{case}: a compact command only when paid extra usage carries the window"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| is_paste(line, &user_message("go without compact")))
            .count(),
        usize::from(!compacts),
        "{case}: the prompt waits on the compaction, or is written in the same delivery"
    );
    let messages = env.store().list_messages().expect("messages");
    assert_eq!(
        messages
            .iter()
            .any(|message| message.body == MessageBody::Command),
        compacts,
        "{case}: compaction claimed: {messages:?}"
    );
    if compacts {
        return;
    }
    let prompt = messages
        .iter()
        .find(|message| message.body == MessageBody::Prompt)
        .expect("sent prompt");
    assert_eq!(prompt.status, MessageStatus::Sent, "{case}");
    let stats = run_success(
        env.rimz().args(["stats", "--assists", "--all", "--json"]),
        "assist stats",
    );
    let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert!(
        stats["events"]
            .as_array()
            .is_none_or(|events| events.iter().all(|event| event["assist"] != "auto_compact")),
        "{case}: {stats}"
    );
}

#[test]
fn steer_auto_compact_write_failure_keeps_only_prompt_queued() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_resting_agent(
        &env,
        "sess-ac-fail",
        "feature-ac-fail",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_fill(&env, "sess-ac-fail", 80);

    let out = traced_rimz(&env, "zellij-ac-fail-trace.log")
        .env("RIMZ_TEST_ZELLIJ_MODE", "fail-write")
        .args([
            "message",
            "--steer",
            "@claude",
            "--smart-compact",
            "70%",
            "--",
            "go",
        ])
        .output()
        .expect("steer");
    assert!(
        out.status.success(),
        "steer should queue the prompt on mux failure\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let pending = env.store().list_pending_messages().expect("pending queue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "go");
    assert_eq!(pending[0].body, MessageBody::Prompt);
    assert_eq!(pending[0].status, MessageStatus::Queued);
    assert!(pending[0].last_error.is_some(), "send error is recorded");
}

#[test]
fn steer_auto_compact_suppresses_only_an_unchanged_baseline() {
    let env = Env::new();
    env.record(&env.project_root);
    register_resting_agent(
        &env,
        "sess-ac-dupe",
        "feature-ac-dupe",
        &[("ZELLIJ_PANE_ID", "3")],
    );
    seed_context_tokens(&env, "sess-ac-dupe", 150_000, 200_000);

    let first_trace = env.project_root.join("zellij-ac-dupe-first-trace.log");
    run_traced_smart_compact(&env, &first_trace, "go1");
    let first_lines = trace_lines(&first_trace);
    let compact_at = first_lines.iter().position(|line| is_compact_command(line));
    let paste_at = first_lines
        .iter()
        .position(|line| is_paste(line, &user_message("go1")));
    assert!(compact_at.is_some() && compact_at < paste_at);

    let second_trace = env.project_root.join("zellij-ac-dupe-second-trace.log");
    run_traced_smart_compact(&env, &second_trace, "go2");
    let second_lines = trace_lines(&second_trace);
    assert!(!second_lines.iter().any(|line| is_compact_command(line)));

    seed_context_tokens(&env, "sess-ac-dupe", 160_000, 200_000);
    let changed_trace = env.project_root.join("zellij-ac-dupe-changed-trace.log");
    run_traced_smart_compact(&env, &changed_trace, "still no prompt");
    assert!(
        !trace_lines(&changed_trace)
            .iter()
            .any(|line| is_compact_command(line))
    );

    run_hook(
        &env,
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-ac-dupe", "prompt": "a real prompt"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    run_hook(
        &env,
        json!({"hook_event_name": "Stop", "session_id": "sess-ac-dupe"}),
        &[("ZELLIJ_PANE_ID", "3")],
    );
    let third_trace = env.project_root.join("zellij-ac-dupe-third-trace.log");
    run_traced_smart_compact(&env, &third_trace, "go3");
    let third_lines = trace_lines(&third_trace);
    assert!(third_lines.iter().any(|line| is_compact_command(line)));

    let messages = env.store().list_messages().expect("messages");
    let commands: Vec<_> = messages
        .iter()
        .filter(|message| message.body == MessageBody::Command)
        .collect();
    assert_eq!(commands.len(), 2, "command records: {commands:?}");
    let mut baselines: Vec<_> = commands
        .iter()
        .filter_map(|message| message.compacted_context_tokens)
        .collect();
    baselines.sort_unstable();
    assert_eq!(baselines, vec![150_000, 160_000]);
}

#[test]
fn queue_waiting_agent_defers_unforced_and_force_delivers() {
    {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
        register_running_agent(&env, "sess-qd", "feature-qd", pane_env);
        run_hook(
            &env,
            json!({
                "hook_event_name": "Stop",
                "session_id": "sess-qd",
                "worktree_branch": "feature-qd",
            }),
            pane_env,
        );
        push_pending_agent_ask(&env, "sess-qd");

        let trace_log = env.project_root.join("zellij-qd-trace.log");
        run_success(
            traced_rimz(&env, "zellij-qd-trace.log")
                .env("RIMZ_MESSAGE_SETTLE_MS", "0")
                .args(["message", "@claude", "--", "go"]),
            "deferred message",
        );

        assert_eq!(
            env.store().list_pending_messages().unwrap().len(),
            1,
            "a waiting agent defers delivery; the message stays queued"
        );
        assert!(
            trace_lines(&trace_log)
                .iter()
                .all(|line| !is_paste(line, &user_message("go"))),
            "nothing is pasted while the ask reserves input"
        );
    }

    {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
        let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
        register_running_agent(&env, "sess-qf", "feature-qf", pane_env);
        run_hook(
            &env,
            json!({
                "hook_event_name": "Stop",
                "session_id": "sess-qf",
                "worktree_branch": "feature-qf",
            }),
            pane_env,
        );
        push_pending_agent_ask(&env, "sess-qf");

        let trace_log = env.project_root.join("zellij-qf-trace.log");
        run_success(
            traced_rimz(&env, "zellij-qf-trace.log")
                .env("RIMZ_MESSAGE_SETTLE_MS", "0")
                .args(["message", "@claude", "--force", "--", "go"]),
            "forced message",
        );

        assert!(
            env.store().list_pending_messages().unwrap().is_empty(),
            "--force delivers past the waiting agent inline"
        );
        assert_text_then_enter(&trace_log, &user_message("go"));
    }
}

#[test]
fn message_miss_lists_available_agents() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-miss-list", "feature-miss-list", &[]);
    append_lifecycle(
        &env,
        "claude",
        "SessionStart",
        "sess-miss-list",
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some("swift-otter".to_owned());
            observation.launch.role = Some("helper".to_owned());
            observation.worktree_branch = Some("feature-miss-list".to_owned());
        },
    );

    let out = env
        .rimz()
        .args(["message", "@ghost", "--", "hi"])
        .output()
        .expect("message miss");
    assert!(!out.status.success(), "miss should fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("error: no agent matches target `@ghost`"),
        "miss header missing: {stderr}"
    );
    assert!(
        stderr.contains("AGENT") && stderr.contains("STATUS"),
        "agent table header missing: {stderr}"
    );
    assert!(
        stderr.contains("@helper"),
        "running agent handle missing from miss table: {stderr}"
    );
    let bounce = env
        .read_events()
        .into_iter()
        .find(|event| event.method == "message.errored")
        .expect("miss records a bounce event");
    let params = bounce.params_value();
    assert_eq!(params["address"], "@ghost");
    assert_eq!(params["status"], "errored");
    assert_eq!(params["reason"], "receiver not found");

    let listed = run_success(
        env.rimz().args(["message", "list", "--all", "--json"]),
        "message list",
    );
    let parsed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("json");
    assert!(
        parsed
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["address"] == "@ghost" && row["status"] == "errored"),
        "bounce row missing from list: {parsed}"
    );
}

#[test]
fn steer_fanout_requires_opt_in_then_reports_all_targets() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "sess-amb-a", "feature-aa", &[("ZELLIJ_PANE_ID", "3")]);
    register_running_agent(&env, "sess-amb-b", "feature-ab", &[("ZELLIJ_PANE_ID", "4")]);

    let trace_log = env.project_root.join("zellij-fanout-trace.log");
    let out = traced_rimz(&env, "zellij-fanout-trace.log")
        .args(["message", "--steer", "@claude", "--", "hello"])
        .output()
        .expect("steer ambiguous");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--all"), "stderr: {stderr}");
    assert!(
        stderr.contains("matches 2 live agents; pick one:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("message --steer '@claude#feature-aa' -- hello"),
        "{stderr}"
    );
    assert!(
        stderr.contains("message --steer '@claude#feature-ab' -- hello"),
        "{stderr}"
    );
    assert!(trace_lines(&trace_log).is_empty());

    let out = run_success(
        traced_rimz(&env, "zellij-fanout-trace.log")
            .args(["message", "--steer", "@claude", "--all", "--", "hello"]),
        "steer fanout",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sent 2 agent(s)"), "stdout: {stdout}");
    let pasted = trace_lines(&trace_log)
        .into_iter()
        .filter(|line| is_paste_to_any_pane(line, &user_message("@claude, hello")))
        .count();
    assert_eq!(pasted, 2);
}

#[test]
fn steer_fanout_skips_blocked_and_steers_the_rest() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(
        &env,
        "sess-skip-a",
        "feature-ska",
        &[("ZELLIJ_PANE_ID", "7")],
    );
    register_running_agent(
        &env,
        "sess-skip-b",
        "feature-skb",
        &[("ZELLIJ_PANE_ID", "9")],
    );
    push_pending_agent_ask(&env, "sess-skip-b");

    let out = run_success(
        traced_rimz(&env, "zellij-skip-trace.log")
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                r#"[{"id":7,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"},{"id":9,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"}]"#,
            )
            .args(["message", "--steer", "@claude", "--all", "--", "go"]),
        "steer partial skip",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("sent 1 agent(s)") && stdout.contains("waiting in pane"),
        "summary names the sent and skipped agents: {stdout}"
    );
    assert!(env.store().list_pending_messages().unwrap().is_empty());
    let skipped = env
        .store()
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|message| message.agent_id.as_str() == "sess-skip-b")
        .expect("skipped target terminal record");
    assert_eq!(skipped.status, MessageStatus::Errored);
    assert_eq!(
        skipped.last_error.as_deref(),
        Some("agent is waiting on input in its pane")
    );
}

#[test]
fn boundary_fanout_preserves_target_order_on_hook_failure() {
    fn scenario(live_first: bool) -> (std::process::Output, Vec<String>, Vec<MessageRecord>) {
        let env = Env::new();
        env.record(&env.project_root);
        let (first_role, first_pane, second_role, second_pane) = if live_first {
            ("live", Some(TRACE_PANE), "parked", None)
        } else {
            ("parked", None, "live", Some(TRACE_PANE))
        };
        register_role_agent(
            &env,
            "claude",
            "sess-a-first",
            first_role,
            false,
            first_pane,
        );
        register_role_agent(
            &env,
            "claude",
            "sess-z-second",
            second_role,
            false,
            second_pane,
        );
        let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "claude")]);
        let log_name = if live_first {
            "zellij-ordered-fanout.log"
        } else {
            "zellij-reversed-fanout.log"
        };
        let output = traced_rimz(&env, log_name)
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@all", "--", "ordered effect"])
            .output()
            .expect("ordered fanout");
        (
            output,
            trace_lines(&env.project_root.join(log_name)),
            env.store().list_messages().unwrap(),
        )
    }

    let expected_reason = "queued delivery requires claude hooks so messages can deliver at turn boundaries; run `rimz hooks install claude`";
    for live_first in [true, false] {
        let (output, trace, records) = scenario(live_first);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "live_first={live_first} must deliver to live peer: stdout={stdout} stderr={stderr}"
        );
        assert_eq!(
            stderr.trim(),
            format!("warning: not sent to @parked#root: {expected_reason}"),
            "live_first={live_first} unexpected stderr: stdout={stdout} stderr={stderr}"
        );
        assert!(
            trace
                .iter()
                .any(|line| { is_paste_to_any_pane(line, &user_message("@all, ordered effect")) }),
            "live_first={live_first} missing live paste: {trace:?}"
        );
        let expected_id = if live_first {
            "sess-a-first"
        } else {
            "sess-z-second"
        };
        assert_eq!(records.len(), 1, "live_first={live_first}: {records:?}");
        assert_eq!(records[0].agent_id.as_str(), expected_id);
        assert_eq!(records[0].status, MessageStatus::Sent);
        assert_eq!(records[0].attempts, 1);
    }

    let both_parked = Env::new();
    both_parked.record(&both_parked.project_root);
    register_role_agent(&both_parked, "claude", "sess-a-first", "first", false, None);
    register_role_agent(
        &both_parked,
        "claude",
        "sess-z-second",
        "second",
        false,
        None,
    );
    let refused = both_parked
        .rimz()
        .args(["message", "@all", "--", "ordered effect"])
        .output()
        .expect("both parked without hooks");
    assert_eq!(
        (
            refused.status.code(),
            String::from_utf8_lossy(&refused.stdout).as_ref(),
            String::from_utf8_lossy(&refused.stderr).trim(),
        ),
        (Some(1), "", format!("error: {expected_reason}").as_str()),
        "all-parked without hooks must fail: {refused:?}"
    );
    assert!(
        both_parked.store().list_messages().unwrap().is_empty(),
        "refused broadcast must write no records"
    );
}

/// The listing the tracing Zellij shim answers for `TRACE_PANE` and the peer pane beside it:
/// delivery asks the listing where its receiver is. Each runs `claude`, the program a raw
/// listing (which carries no root pid) shows for an agent the lookup can answer.
const TRACE_LISTING: &str = r#"[{"id":3,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"},{"id":4,"is_plugin":false,"tab_id":1,"title":"sh","pane_command":"claude"}]"#;

/// A `rimz` on the tracing Zellij shim, which answers `TRACE_LISTING` unless the test stages
/// a listing of its own.
fn traced_rimz(env: &Env, log_name: impl AsRef<Path>) -> std::process::Command {
    let mut cmd = env.rimz();
    cmd.env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join(log_name))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", TRACE_LISTING);
    cmd
}

fn run_success(cmd: &mut std::process::Command, label: &str) -> std::process::Output {
    let output = cmd
        .output()
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        output.status.success(),
        "{label} failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn run_traced_smart_compact(env: &Env, trace_log: &Path, text: &str) -> std::process::Output {
    let output = run_success(
        traced_rimz(env, trace_log).args([
            "message",
            "--steer",
            "@claude",
            "--smart-compact",
            "70%",
            "--",
            text,
        ]),
        "smart compact steer",
    );
    assert!(
        trace_lines(trace_log)
            .iter()
            .any(|line| is_paste(line, &user_message(text)))
    );
    output
}

/// A user-shell prompt as it is pasted and as the hook reads it: the text alone.
fn user_message(text: &str) -> String {
    text.to_owned()
}

fn is_paste_to_any_pane(line: &str, text: &str) -> bool {
    let payload = text
        .bytes()
        .map(|byte| if byte == b'\n' { b'\r' } else { byte })
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join("\t");
    line.contains("\taction\twrite\t--pane-id\t")
        && line.ends_with(&format!(
            "\t27\t91\t50\t48\t48\t126\t{payload}\t27\t91\t50\t48\t49\t126"
        ))
}

fn is_compact_command(line: &str) -> bool {
    line.contains(&format!(
        "\taction\twrite-chars\t--pane-id\t{TRACE_PANE}\t--\t/compact"
    ))
}

/// A read of the session's clients or of its pane listing, which delivery's hosting lookup
/// asks; neither writes into a pane.
fn is_mux_read(line: &str) -> bool {
    line.ends_with("\taction\tlist-clients")
        || line.ends_with("\taction\tlist-panes\t--all\t--json")
}

fn assert_compact_segments_then_enter(lines: &[String], instruction: &str) {
    let lines: Vec<_> = lines.iter().filter(|line| !is_mux_read(line)).collect();
    let write_prefix = format!("\taction\twrite-chars\t--pane-id\t{TRACE_PANE}\t--\t");
    let head_at = lines
        .iter()
        .position(|line| line.ends_with(&format!("{write_prefix}/compact ")))
        .unwrap_or_else(|| {
            panic!(
                "the slash token must reach the composer in its own write; a >800-char chunk is a paste to Claude; trace: {lines:?}"
            )
        });
    let instruction_at = head_at + 1;
    assert!(
        lines
            .get(instruction_at)
            .is_some_and(|line| line.ends_with(&format!("{write_prefix}{instruction}"))),
        "the compact instruction must follow the slash token in its own write; trace: {lines:?}"
    );
    assert!(
        lines.iter().all(|line| {
            line.find(&write_prefix).is_none_or(|at| {
                !line[at + write_prefix.len()..].starts_with("/compact ")
                    || line.ends_with("/compact ")
            })
        }),
        "the slash token must reach the composer in its own write; a >800-char chunk is a paste to Claude; trace: {lines:?}"
    );
    assert!(
        "/compact ".len() < instruction.len(),
        "the slash-token write must be shorter than the instruction write"
    );
    let paste_prefix = format!("\taction\twrite\t--pane-id\t{TRACE_PANE}\t27\t91\t50\t48\t48\t126");
    let next_paste_at = lines[instruction_at + 1..]
        .iter()
        .position(|line| line.contains(&paste_prefix))
        .map_or(lines.len(), |at| instruction_at + 1 + at);
    assert_eq!(
        lines[instruction_at + 1..next_paste_at]
            .iter()
            .filter(|line| is_enter_key(line))
            .count(),
        1,
        "the split command must have exactly one Enter before the following paste; trace: {lines:?}"
    );
}

/// Asserts `text` was pasted and the pane writes right after it are `keys`, by their trace
/// bytes.
fn assert_text_then_keys(trace_log: &Path, text: &str, keys: &[&str]) {
    let raw = std::fs::read_to_string(trace_log).unwrap_or_default();
    // Paste bytes are decimal-encoded in this trace. A literal CR here would
    // therefore come from the byte-faithful raw `write-chars` path instead.
    assert!(
        !raw.contains('\r'),
        "no carriage return should be folded into raw typed text; trace: {raw:?}"
    );
    let lines = trace_lines(trace_log);
    let paste = lines
        .iter()
        .position(|line| is_paste(line, text))
        .unwrap_or_else(|| panic!("expected a bracketed paste of `{text}`; trace: {lines:?}"));
    let after = keys_after(&lines, paste);
    assert_eq!(
        after
            .iter()
            .map(String::as_str)
            .take(keys.len())
            .collect::<Vec<_>>(),
        keys,
        "trace: {lines:?}"
    );
}

fn assert_text_then_enter(trace_log: &Path, text: &str) {
    let raw = std::fs::read_to_string(trace_log).unwrap_or_default();
    // Paste bytes are decimal-encoded in this trace. A literal CR here would
    // therefore come from the byte-faithful raw `write-chars` path instead.
    assert!(
        !raw.contains('\r'),
        "no carriage return should be folded into raw typed text; trace: {raw:?}"
    );
    let lines = trace_lines(trace_log);
    let text_at = lines.iter().position(|line| is_paste(line, text));
    let enter_at = lines.iter().position(|line| is_enter_key(line));
    assert!(
        text_at.is_some(),
        "expected a bracketed paste of `{text}`; trace: {lines:?}"
    );
    assert!(
        enter_at.is_some(),
        "expected Enter as a discrete `write 13`; trace: {lines:?}"
    );
    let text_at = text_at.expect("checked above");
    let enter_at = enter_at.expect("checked above");
    assert!(
        text_at < enter_at,
        "text must be pasted before Enter; trace: {lines:?}"
    );
}

fn register_resting_agent(env: &Env, session_id: &str, branch: &str, pane_env: &[(&str, &str)]) {
    register_running_agent(env, session_id, branch, pane_env);
    run_hook(
        env,
        json!({"hook_event_name": "Stop", "session_id": session_id}),
        pane_env,
    );
}

fn register_running_agent(env: &Env, session_id: &str, branch: &str, pane_env: &[(&str, &str)]) {
    let worktree_path = env.home_root.join(branch).display().to_string();
    run_hook(
        env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        pane_env,
    );
    run_hook(
        env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "work",
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        pane_env,
    );
}

fn register_running_agent_owned_by(
    env: &Env,
    kind: &str,
    session_id: &str,
    branch: &str,
    pane_env: &[(&str, &str)],
    owner_pid: u32,
) {
    let worktree_path = env.home_root.join(branch).display().to_string();
    run_hook_for_owner(
        env,
        kind,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        pane_env,
        owner_pid,
    );
    run_hook_for_owner(
        env,
        kind,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "work",
            "worktree_branch": branch,
            "worktree_path": worktree_path.as_str(),
        }),
        pane_env,
        owner_pid,
    );
}

fn register_role_agent(
    env: &Env,
    kind: &str,
    session_id: &str,
    role: &str,
    running: bool,
    pane_id: Option<&str>,
) {
    append_lifecycle(
        env,
        kind,
        "SessionStart",
        session_id,
        LifecycleSignal::Registered,
        |observation| {
            observation.agent_name = Some(format!("{role}-agent"));
            observation.launch.role = Some(role.to_owned());
            observation.worktree_branch = Some(format!("feature-{role}"));
            observation.pane_id =
                pane_id.map(|pane_id| PaneId::from_parts(MuxName::Zellij, pane_id));
        },
    );
    if running {
        append_lifecycle(
            env,
            kind,
            "UserPromptSubmit",
            session_id,
            LifecycleSignal::TurnStarted { turn_id: None },
            |observation| {
                observation.agent_name = Some(format!("{role}-agent"));
                observation.launch.role = Some(role.to_owned());
                observation.worktree_branch = Some(format!("feature-{role}"));
                observation.pane_id =
                    pane_id.map(|pane_id| PaneId::from_parts(MuxName::Zellij, pane_id));
            },
        );
    }
}

fn register_old_idle_role_agent(
    env: &Env,
    session_id: &str,
    role: &str,
    age_secs: i64,
) -> jiff::Timestamp {
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(session_id)),
        LifecycleSignal::Registered,
    );
    observation.agent_name = Some(format!("{role}-agent"));
    observation.launch.role = Some(role.to_owned());
    observation.worktree_branch = Some(format!("feature-{role}"));
    observation.worktree_path = Some(env.project_root.display().to_string());
    stamp_hook_lane(env, &mut observation);
    let mut event = EventEnvelope::agent_lifecycle(
        workspace.workspace_id,
        workspace.session_name,
        "claude",
        "SessionStart",
        &observation,
    );
    event.timestamp = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(age_secs);
    let at = event.timestamp;
    env.store()
        .append_event(&event)
        .expect("append old idle state");
    at
}

/// A registered agent whose simulated owner process exits after 30 seconds.
///
/// Tests that can outlast that window must drive hooks with `run_hook_for_owner`
/// and `Env::agent_owner_pid` instead of the fixture's default hook helpers.
struct LiveAgentFixture {
    session_id: String,
    branch: String,
    transcript_path: PathBuf,
    pane_id: &'static str,
}

impl LiveAgentFixture {
    fn single(env: &Env, scenario: &str) -> Self {
        Self::register(
            env,
            format!("sess-wait-{scenario}"),
            format!("feature-wait-{scenario}"),
            env.runtime_root
                .join(format!("message-wait-{scenario}.jsonl")),
            "3",
        )
    }

    fn pair(env: &Env, scenario: &str) -> [Self; 2] {
        Self::pair_named(env, scenario, ["first", "second"])
    }

    fn pair_in_channel(env: &Env, scenario: &str) -> [Self; 2] {
        [("first", "3"), ("second", "4")].map(|(side, pane)| {
            Self::register(
                env,
                format!("sess-wait-{scenario}-{side}"),
                format!("feature-{scenario}"),
                env.runtime_root
                    .join(format!("message-wait-{scenario}-{side}.jsonl")),
                pane,
            )
        })
    }

    fn pair_named(env: &Env, scenario: &str, sides: [&str; 2]) -> [Self; 2] {
        [
            Self::register(
                env,
                format!("sess-wait-{scenario}-{}", sides[0]),
                format!("feature-{scenario}-{}", sides[0]),
                env.runtime_root
                    .join(format!("message-wait-{scenario}-{}.jsonl", sides[0])),
                "3",
            ),
            Self::register(
                env,
                format!("sess-wait-{scenario}-{}", sides[1]),
                format!("feature-{scenario}-{}", sides[1]),
                env.runtime_root
                    .join(format!("message-wait-{scenario}-{}.jsonl", sides[1])),
                "4",
            ),
        ]
    }

    fn register(
        env: &Env,
        session_id: String,
        branch: String,
        transcript_path: PathBuf,
        pane_id: &'static str,
    ) -> Self {
        std::fs::write(&transcript_path, "").expect("seed transcript");
        let fixture = Self {
            session_id,
            branch,
            transcript_path,
            pane_id,
        };
        run_hook(
            env,
            json!({
                "hook_event_name": "SessionStart",
                "session_id": fixture.session_id,
                "worktree_branch": fixture.branch,
                "worktree_path": env.home_root.join(&fixture.branch),
                "transcript_path": fixture.transcript_path,
            }),
            &[("ZELLIJ_PANE_ID", fixture.pane_id)],
        );
        fixture
    }

    fn start(&self, env: &Env, prompt: &str) {
        self.start_reported(env, &user_message(prompt));
    }

    fn start_reported(&self, env: &Env, prompt: &str) {
        run_hook(
            env,
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": self.session_id,
                "prompt": prompt,
                "worktree_branch": self.branch,
                "transcript_path": self.transcript_path,
            }),
            &[("ZELLIJ_PANE_ID", self.pane_id)],
        );
    }

    fn stamp_launch_identity(&self, env: &Env, launch_id: &str, name: &str) {
        let workspace = env.resolve_workspace(&env.project_root);
        env.store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id,
                workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(self.session_id.as_str()),
                    launch_id: Some(AgentSessionId::from(launch_id)),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, self.pane_id)),
                    runtime_owner: None,
                    worktree_path: Some(env.home_root.join(&self.branch).display().to_string()),
                    worktree_branch: Some(self.branch.clone()),
                    prompt: Some("work".to_owned()),
                    description: None,
                },
            ))
            .expect("stamp launch identity");
    }
}

fn seed_context_fill(env: &Env, agent_id: &str, used_pct: u8) {
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.tokens = Some(rimz::testkit::context_tokens_percent(used_pct));
    let record =
        rimz::agents::context::record::AgentContextRecord::new("claude", agent_id, context);
    rimz::store::agent_context::write_record(&env.runtime_paths(), &record)
        .expect("seed context sidecar");
}

fn seed_context_tokens(env: &Env, agent_id: &str, used: u64, window: u64) {
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.tokens = Some(rimz::testkit::context_tokens_call(Some(window), used));
    let record =
        rimz::agents::context::record::AgentContextRecord::new("claude", agent_id, context);
    rimz::store::agent_context::write_record(&env.runtime_paths(), &record)
        .expect("seed context sidecar");
}

fn seed_turn_error(env: &Env, agent_id: &str, class: TurnErrorClass, ended_turn: bool) {
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == agent_id)
        .expect("agent");
    let at = agent.last_activity + jiff::SignedDuration::from_secs(1);
    let kind = agent.kind.as_str();
    let mut context = rimz::agents::AgentContext::new(kind, at);
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn,
        class,
        at,
        label: Some("provider parked".to_owned()),
        refill_at: None,
    });
    let record = rimz::agents::context::record::AgentContextRecord::new(kind, agent_id, context);
    rimz::store::agent_context::write_record(&env.runtime_paths(), &record)
        .expect("seed turn error");
}

/// Writes the provider-limit park record an auto-continue request is about, as the park path
/// does before it spawns the helper: a continue whose park is missing is withdrawn.
fn seed_rate_limit_park(env: &Env, agent_id: &str, parked_at: jiff::Timestamp) {
    use sha2::Digest as _;
    let mut digest = sha2::Sha256::new();
    digest.update(b"claude");
    digest.update([0]);
    digest.update(agent_id.as_bytes());
    let digest = hex::encode(digest.finalize());
    let park = serde_json::json!({
        "kind": {"park": "rate_limit", "deadline": "2099-01-01T00:00:00Z"},
        "parked_at_activity": parked_at,
        "retries": 0,
    });
    let path = env
        .runtime_paths()
        .lane_path(format!("auto-continue.{}.json", &digest[..32]));
    std::fs::write(path, serde_json::to_vec(&park).unwrap()).expect("seed park record");
}

/// Publishes one five-hour window for the default Claude login, read after any turn-error marker
/// the test seeded, so a recovered budget counts as a read since the limit.
fn seed_rate_limit_budget(env: &Env, used_percentage: u8) {
    let now = jiff::Timestamp::now();
    let window = RateLimitWindow {
        used_percentage: Some(used_percentage),
        resets_at: Some(now + jiff::SignedDuration::from_secs(300)),
        duration_mins: Some(300),
        observed_at: Some(now + jiff::SignedDuration::from_secs(5)),
        ..Default::default()
    };
    let cache = rimz::agents::account::RateLimitsCache {
        refreshed_at_ms: 0,
        entries: [(
            rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("claude")).into(),
            rimz::agents::account::RateLimitCacheEntry {
                limits: AgentRateLimits {
                    windows: vec![window],
                },
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    rimz::disk::atomic::write_temp_then_rename_cache(
        &rimz::agents::RateLimitsCache::shared_path(&env.runtime_paths()),
        &cache,
    )
    .expect("seed rate-limit cache");
}

fn run_hook(env: &Env, payload: serde_json::Value, pane_env: &[(&str, &str)]) {
    let owner = dummy_agent_process();
    let owner_pid = owner.id();
    reap_later(owner);
    run_hook_for_owner(env, "claude", payload, pane_env, owner_pid);
}

fn run_hook_for_owner(
    env: &Env,
    source: &str,
    payload: serde_json::Value,
    pane_env: &[(&str, &str)],
    owner_pid: u32,
) {
    let mut payload = payload;
    stamp_worktree_path(env, &mut payload);
    let payload = serde_json::to_string(&payload).expect("payload");
    let mut cmd = env.hook_command(source);
    scrub_launch_identity(&mut cmd);
    cmd.env("RIMZ_AGENT_PID", owner_pid.to_string());
    for (key, value) in pane_env {
        cmd.env(key, value);
    }
    let output = env
        .spawn_payload(cmd, &payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    assert!(
        output.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dummy_agent_process() -> std::process::Child {
    let mut cmd = std::process::Command::new("sleep");
    scrub_launch_identity(&mut cmd);
    // ponytail: bounded sleeper keeps hook-owned agents live; add per-test owner guard if tests
    // outlast this window.
    cmd.arg("30").spawn().expect("spawn dummy agent process")
}

fn reap_later(mut child: std::process::Child) {
    let _ = std::thread::spawn(move || {
        let _ = child.wait();
    });
}

fn scrub_launch_identity(cmd: &mut std::process::Command) {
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
        cmd.env(key, "");
    }
}

fn scrub_bare_agent_identity(cmd: &mut std::process::Command) {
    scrub_launch_identity(cmd);
    for key in [
        rimz::harness::launch::ENV_AGENT_ID,
        rimz::harness::launch::ENV_AGENT_KIND,
        "RIMZ_AGENT_PID",
    ] {
        cmd.env_remove(key);
    }
}

fn stamp_worktree_path(env: &Env, payload: &mut serde_json::Value) {
    if payload.get("worktree_path").is_some() {
        return;
    }
    let Some(branch) = payload
        .get("worktree_branch")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
    else {
        return;
    };
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    object.insert(
        "worktree_path".to_owned(),
        json!(env.home_root.join(branch).display().to_string()),
    );
}

/// Holds the subagent zone lock until `retry` has read the ended child and opened
/// the lock, then registers and ends the child again before letting it through.
fn retry_after_child_ends_again(
    env: &Env,
    retry: &mut std::process::Command,
    child_name: &str,
    cwd: &Path,
) {
    use std::os::unix::fs::MetadataExt as _;
    let zone_path = env.runtime_paths().lock_path("subagent-zone.lock");
    let zone = rimz::disk::lock::WorkspaceLock::acquire(&zone_path).unwrap();
    let zone_file = std::fs::metadata(&zone_path).unwrap();
    let mut sender = retry
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let fds = PathBuf::from(format!("/proc/{}/fd", sender.id()));
    let holds_zone = || {
        std::fs::read_dir(&fds)
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| {
                std::fs::metadata(fd.path()).is_ok_and(|file| {
                    file.dev() == zone_file.dev() && file.ino() == zone_file.ino()
                })
            })
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !holds_zone() {
        if sender.try_wait().unwrap().is_some() {
            panic!(
                "retry exited before the zone lock: {:?}",
                sender.wait_with_output()
            );
        }
        assert!(
            Instant::now() < deadline,
            "retry never reached the zone lock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    for (event, signal) in [
        ("SessionStart", LifecycleSignal::Registered),
        ("SessionEnd", LifecycleSignal::Ended),
    ] {
        append_lifecycle(env, "claude", event, "child", signal, |o| {
            o.agent_name = Some(child_name.to_owned());
            o.worktree_path = Some(cwd.display().to_string());
        });
    }
    drop(zone);
    let output = sender.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "retry after the child ended again: {output:?}"
    );
}

fn append_lifecycle(
    env: &Env,
    kind: &str,
    event_name: &str,
    agent_id: &str,
    signal: LifecycleSignal,
    configure: impl FnOnce(&mut AgentLifecycleObservation),
) {
    let workspace = env.resolve_workspace(&env.project_root);
    let mut observation =
        AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
    observation.worktree_path = Some(env.project_root.display().to_string());
    configure(&mut observation);
    stamp_hook_lane(env, &mut observation);
    let event = EventEnvelope::agent_lifecycle(
        workspace.workspace_id,
        workspace.session_name,
        kind,
        event_name,
        &observation,
    );
    env.store().append_event(&event).expect("append lifecycle");
}

fn queue_add(env: &Env, target: &str, text: &str) -> String {
    let out = run_success(env.rimz().args(["message", target, "--", text]), "message");
    queued_id_from_stdout(env, &out.stdout)
}

fn queue_add_in_channel(env: &Env, channel: &str, target: &str, text: &str) -> String {
    let out = run_success(
        env.rimz()
            .args(["message", "--channel", channel, target, "--", text]),
        "channel message",
    );
    queued_id_from_stdout(env, &out.stdout)
}

fn message_by_id(env: &Env, message_id: &MessageId) -> MessageRecord {
    env.store()
        .list_messages()
        .expect("messages")
        .into_iter()
        .find(|message| &message.message_id == message_id)
        .unwrap_or_else(|| panic!("missing message {message_id}"))
}

fn queue_messages(env: &Env, messages: &[&MessageRecord]) {
    for message in messages {
        env.store()
            .queue_message(message, "rimz-test")
            .expect("queue message");
    }
}

fn delivered_message_ids(env: &Env) -> Vec<String> {
    env.read_events()
        .into_iter()
        .filter(|event| event.method == "message.delivered")
        .map(|event| {
            event.params_value()["message_id"]
                .as_str()
                .expect("delivered message ID")
                .to_owned()
        })
        .collect()
}

fn seed_channel_message(
    env: &Env,
    id: u64,
    epoch_seconds: i64,
    channel: Option<&str>,
    text: &str,
) -> String {
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.parent_agent_id.is_none())
        .expect("agent");
    let mut message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        text.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(channel.map(rimz::ids::LaneName::dashed));
    message.message_id = fixed_message_id(id);
    message.enqueued_at = jiff::Timestamp::from_second(epoch_seconds).expect("fixed timestamp");
    let message_id = message.message_id.to_string();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("seed message");
    message_id
}

fn list_message_ids(env: &Env, args: &[&str], channel: Option<&str>) -> Vec<String> {
    let mut cmd = env.rimz();
    cmd.args(args);
    if let Some(channel) = channel {
        cmd.env(rimz::workspace::ENV_CHANNEL, channel);
    }
    let output = run_success(&mut cmd, "message list");
    serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .expect("message list JSON")
        .as_array()
        .expect("message rows")
        .iter()
        .map(|row| row["message_id"].as_str().expect("message ID").to_owned())
        .collect()
}

fn queue_direct_channel_message(env: &Env, channel: &str, text: &str) -> String {
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.parent_agent_id.is_none())
        .expect("agent");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        text.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed(channel)));
    let message_id = message.message_id.to_string();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue message");
    message_id
}

fn deliver_direct_channel_message(env: &Env, channel: &str, text: &str) -> String {
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.parent_agent_id.is_none())
        .expect("agent");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        text.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed(channel)));
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue message");
    env.store()
        .record_sent_batch(std::slice::from_ref(&message), "rimz-test")
        .expect("record sent");
    env.store()
        .confirm_delivered_for_card(
            &agent.kind,
            &agent.agent_id,
            agent.name.as_deref(),
            rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
            "rimz-test",
        )
        .expect("confirm delivered");
    message.message_id.to_string()
}

const WAKE_REFRESH_WARNING: &str = "cannot refresh the message wake stamp";

fn wake_stamp_path(env: &Env) -> PathBuf {
    env.runtime_paths().lane_path("message-wake.json")
}

fn wait_for_message_event(env: &Env, method: &str, timeout: Duration) {
    wait_for_message_event_count(env, method, 1, timeout);
}

fn wait_for_message_event_count(env: &Env, method: &str, count: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if env
            .read_events()
            .iter()
            .filter(|event| event.method == method)
            .count()
            >= count
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} {method} events"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_with_output_bounded(
    mut child: std::process::Child,
    timeout: Duration,
) -> std::process::Output {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait().expect("poll child").is_some() {
            return child.wait_with_output().expect("collect child output");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().expect("collect timed-out output");
            panic!(
                "child did not finish within {timeout:?}\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The stored id of the message a receipt names by its shown `msg_` form.
fn stored_message_id(env: &Env, shown: &str) -> String {
    assert_eq!(
        shown.len(),
        "msg_".len() + 8,
        "receipts show the short form: {shown}"
    );
    let mut messages = env.store().list_messages().expect("messages");
    messages.extend(env.store().list_message_history().expect("message history"));
    messages
        .into_iter()
        .map(|message| message.message_id)
        .find(|id| id.shown() == shown)
        .unwrap_or_else(|| panic!("no message shown as {shown}"))
        .to_string()
}

/// The shown form of the stored id `id`, as receipts print it.
fn short_id(id: &str) -> String {
    MessageId::parse(id).expect("stored message id").shown()
}

fn queued_id_from_stdout(env: &Env, stdout: &[u8]) -> String {
    let text = String::from_utf8_lossy(stdout);
    let trimmed = text.trim();
    let shown = trimmed
        .strip_prefix("queued for ")
        .and_then(|rest| {
            rest.split_whitespace().find_map(|token| {
                token
                    .strip_prefix('(')
                    .and_then(|token| token.strip_suffix(')'))
                    .filter(|token| token.starts_with("msg_"))
            })
        })
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("expected `queued for @target (msg_...)`, got `{trimmed}`"));
    stored_message_id(env, &shown)
}

fn assert_second_precision_created(shown: &str) {
    let line = shown
        .lines()
        .find(|line| line.trim_start().starts_with("created:"))
        .expect("created row");
    let absolute = line
        .rsplit_once('(')
        .and_then(|(_, rest)| rest.strip_suffix(')'))
        .unwrap_or_else(|| panic!("created row has absolute timestamp: {line}"));
    assert_eq!(absolute.len(), "2026-07-06T12:47:26Z".len(), "{line}");
    assert!(absolute.contains('T') && absolute.ends_with('Z'), "{line}");
    assert!(!absolute.contains('.'), "{line}");
}

/// `handle` as a receipt names it: the pet name RimZ minted for `session_id` beside it.
fn named(env: &Env, session_id: &str, handle: &str) -> String {
    let snapshot = env.store().snapshot().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == session_id)
        .expect("receiving agent row");
    format!(
        "{handle} (@{})",
        agent.name.as_deref().expect("minted pet name")
    )
}

fn sent_id_from_stdout(env: &Env, stdout: &[u8]) -> String {
    let text = String::from_utf8_lossy(stdout);
    let trimmed = text.trim();
    let shown = trimmed
        .strip_prefix("sent to ")
        .and_then(|rest| rest.rsplit_once('('))
        .and_then(|(_, id)| id.strip_suffix(')'))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("expected `sent to @target (msg_...)`, got `{trimmed}`"));
    stored_message_id(env, &shown)
}

fn fixed_message_id(value: u64) -> MessageId {
    MessageId::parse(&format!("msg_{value:016}")).unwrap()
}

fn assert_single_sigil_sent(stdout: &[u8]) {
    let text = String::from_utf8_lossy(stdout);
    let trimmed = text.trim();
    assert!(
        trimmed.starts_with("sent to @") && !trimmed.starts_with("sent to @@"),
        "send confirmation should carry one sigil: {trimmed}"
    );
}

fn push_pending_agent_ask(env: &Env, session_id: &str) {
    let observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(session_id)),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Permission,
            ask_id: None,
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "PermissionRequest",
            &observation,
        ))
        .expect("append waiting signal");
}

fn agent_pane(env: &Env, command: &str) -> rimz::pane::PaneRef {
    rimz::pane::PaneRef {
        pane_id: rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, TRACE_PANE),
        session_name: "rimz-test".to_owned(),
        view_id: Some("tab_1".to_owned()),
        view_kind: Some(rimz::ids::ViewKind::Tab),
        view_name: Some("project".to_owned()),
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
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
    }
}

fn seed_provisional_codex_launch(
    env: &Env,
    launch_id: &str,
    agent_name: &str,
    role: Option<&str>,
    stale_pane: &str,
    prompt: Option<&str>,
) {
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let event = EventEnvelope::agent_launched(
        workspace.workspace_id,
        workspace.session_name,
        &kind,
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: AgentSessionId::from(launch_id),
            launch_id: None,
            agent_name: agent_name.to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                profile: None,
                mode: None,

                role: role.map(ToOwned::to_owned),

                model: None,

                effort: None,

                budget: None,

                team: None,

                launch_group: None,

                launch_ordinal: None,

                channel: None,

                kind_ordinal: Some(1),
                ..LaunchParams::default()
            },
            state: AgentLaunchState::Starting,
            run_id: None,
            pane_id: Some(PaneId::from_parts(MuxName::Zellij, stale_pane)),
            runtime_owner: None,
            worktree_path: Some(env.project_root.display().to_string()),
            worktree_branch: None,
            prompt: prompt.map(ToOwned::to_owned),
            description: None,
        },
    );
    env.store().append_event(&event).expect("append launch");
}

#[test]
fn steer_reaches_unbound_codex_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);

    let trace_log = env.project_root.join("zellij-unbound-trace.log");
    run_success(
        traced_rimz(&env, "zellij-unbound-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "--steer", "@codex", "--", "continue"]),
        "steer to unbound codex pane",
    );
    assert_text_then_enter(&trace_log, &user_message("continue"));
}

/// The command keys replace only the queue key: a slash-led steer presses send-now.
#[test]
fn slash_led_paste_presses_command_keys_only_at_a_boundary_unless_a_header_leads() {
    assert_slash_led_send_presses(&[], &user_message("/status"), &["13"]);
    assert_slash_led_send_presses(
        &[
            ("RIMZ_AGENT_KIND", "claude"),
            ("RIMZ_AGENT_NAME", "brisk-heron"),
        ],
        "Type: AGENT_MESSAGE\nFrom: @brisk-heron (claude)\nContent:\n/status",
        &["9"],
    );
    for kind in ["claude", "antigravity", "grok"] {
        let lines = steer_key_case(kind, false, &["--steer"], "/tmp/build.log is ready");
        assert_eq!(
            keys_after_text(&lines, "/tmp/build.log is ready"),
            send_now_keys(kind),
            "{kind}: {lines:?}"
        );
    }
}

/// Sends `/status` from `sender` to an idle Codex and asserts `pasted` was submitted with `keys`.
fn assert_slash_led_send_presses(sender: &[(&str, &str)], pasted: &str, keys: &[&str]) {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    seed_provisional_codex_launch(
        &env,
        "launch_slash_led",
        "swift-otter",
        Some("coder"),
        "terminal_8",
        None,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);

    let trace_log = env.project_root.join("zellij-slash-led-trace.log");
    run_success(
        traced_rimz(&env, "zellij-slash-led-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .envs(sender.iter().copied())
            .args(["message", "@coder", "--", "/status"]),
        "slash-led message to codex",
    );
    assert_text_then_keys(&trace_log, pasted, keys);
}

#[test]
fn queue_to_provisional_codex_sends_to_live_pane_not_stale_rollup_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    seed_provisional_codex_launch(
        &env,
        "launch_queue_bug",
        "swift-otter",
        Some("coder"),
        "terminal_8",
        None,
    );
    let pane_fixture = env.write_pane_fixture(&[agent_pane(&env, "codex")]);

    let trace_log = env.project_root.join("zellij-provisional-queue-trace.log");
    run_success(
        traced_rimz(&env, "zellij-provisional-queue-trace.log")
            .env("RIMZ_TEST_PANE_LIST", &pane_fixture)
            .args(["message", "@coder", "--", "read plan"]),
        "queue to provisional codex",
    );
    assert_text_then_keys(&trace_log, &user_message("read plan"), &["9"]);
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].status, MessageStatus::Sent);
    let methods: Vec<String> = env
        .read_events()
        .into_iter()
        .map(|event| event.method)
        .collect();
    assert!(methods.iter().any(|method| method == "message.sent"));
    assert!(methods.iter().any(|method| method == "message.queued"));
}

#[test]
fn provisional_without_live_frame_parks_queue_and_steer() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    seed_provisional_codex_launch(
        &env,
        "launch_no_frame",
        "swift-otter",
        Some("coder"),
        "terminal_8",
        None,
    );

    let trace_log = env
        .project_root
        .join("zellij-provisional-no-frame-trace.log");
    run_success(
        traced_rimz(&env, "zellij-provisional-no-frame-trace.log").args([
            "message",
            "@coder",
            "--",
            "read plan",
        ]),
        "park provisional queue",
    );
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].status, MessageStatus::Queued);
    assert_eq!(messages[0].agent_id.as_str(), "launch_no_frame");
    let methods: Vec<String> = env
        .read_events()
        .into_iter()
        .map(|event| event.method)
        .collect();
    assert!(methods.iter().any(|method| method == "message.queued"));
    assert!(methods.iter().all(|method| method != "message.sent"));
    let lines = trace_lines(&trace_log);
    assert!(
        lines
            .iter()
            .all(|line| !is_paste_to_any_pane(line, "read plan")),
        "no-live-frame queue must not paste into the stale launch pane: {lines:?}"
    );

    let trace_log = env
        .project_root
        .join("zellij-provisional-no-frame-steer-trace.log");
    let receipt = run_success(
        traced_rimz(&env, "zellij-provisional-no-frame-steer-trace.log").args([
            "message",
            "--steer",
            "@coder",
            "--",
            "read plan",
        ]),
        "park provisional steer",
    );
    assert!(String::from_utf8_lossy(&receipt.stdout).contains(" — no live pane"));
    let messages = env.store().list_messages().unwrap();
    assert_eq!(messages.len(), 2, "steer parks a second record");
    assert!(
        messages
            .iter()
            .any(|message| message.text == "read plan" && message.status == MessageStatus::Queued)
    );
    let lines = trace_lines(&trace_log);
    assert!(
        lines
            .iter()
            .all(|line| !is_paste_to_any_pane(line, "read plan")),
        "no-live-frame steer must not paste into the stale launch pane: {lines:?}"
    );
}

#[test]
fn a_bare_word_send_names_the_missing_sigil() {
    let env = Env::new();

    let out = env
        .rimz()
        .args(["message", "codex", "hi"])
        .output()
        .expect("bare-word send");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("must start with `@`") && stderr.contains("try `@codex`"),
        "a send whose sigil is missing gets the one-word fix: {stderr}"
    );

    // With nothing to deliver, the same word is a mistyped subcommand.
    let out = env
        .rimz()
        .args(["message", "lst"])
        .output()
        .expect("mistyped subcommand");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown subcommand `lst`"),
        "stderr: {stderr}"
    );
}

#[test]
fn compact_first_steer_clears_auto_compact_when_prompt_is_deferred_or_skipped() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let pane_env: &[(&str, &str)] = &[("ZELLIJ_PANE_ID", "3")];
    register_resting_agent(&env, "sess-b7-defer", "b7-defer", pane_env);
    seed_context_fill(&env, "sess-b7-defer", 80);
    let trace = env.project_root.join("b7-defer.log");
    let before = DeliveryRendezvous::new(&env, "b7-defer-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args([
            "message",
            "--steer",
            "@claude",
            "--smart-compact",
            "70%",
            "--",
            "after compact deferred",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    before.arrive().write_all(&[1]).unwrap();
    let mut second = before.arrive();
    rimz::store::hibernate::record(
        env.store().paths(),
        rimz::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("sess-b7-defer"),
            pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
            since: jiff::Timestamp::now(),
            reclaimed_bytes: 0,
            wake_error: None,
            wake_retry: None,
            restart: None,
            stage: rimz::store::hibernate::Stage::Hibernating,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    second.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let prompt = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|message| message.body == MessageBody::Prompt)
        .expect("deferred prompt remains queued");
    assert_eq!(prompt.status, MessageStatus::Queued);
    assert_eq!(prompt.auto_compact, None);

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_resting_agent(&env, "sess-b7-wait", "b7-wait", pane_env);
    seed_context_fill(&env, "sess-b7-wait", 80);
    let agent = env.store().snapshot_cached().unwrap().agents[0].clone();
    let mut queued = MessageRecord::new(
        env.workspace_id.clone(),
        &agent,
        "after compact waiting".to_owned(),
        DeliveryGate::Done,
    );
    queued.auto_compact = Some(AutoCompact::Percent(70));
    queue_messages(&env, &[&queued]);
    let trace = env.project_root.join("b7-wait.log");
    let before = DeliveryRendezvous::new(&env, "b7-wait-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "steer", queued.message_id.as_str()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    before.arrive().write_all(&[1]).unwrap();
    let mut second = before.arrive();
    push_pending_agent_ask(&env, "sess-b7-wait");
    second.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    let prompt = message_by_id(&env, &queued.message_id);
    assert_eq!(prompt.status, MessageStatus::Queued);
    assert_eq!(prompt.auto_compact, None);
    assert_eq!(
        prompt.last_error.as_deref(),
        Some("agent is waiting on input in its pane")
    );
}

#[test]
fn fanout_steer_compaction_does_not_leak_to_later_targets() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_resting_agent(&env, "sess-r1-a", "r1-a", &[("ZELLIJ_PANE_ID", "3")]);
    register_resting_agent(&env, "sess-r1-b", "r1-b", &[("ZELLIJ_PANE_ID", "4")]);
    let snapshot = env.store().snapshot_cached().unwrap();
    let peers = rimz::address::addressable_agents(&snapshot);
    assert_eq!(peers.len(), 2);
    let first = peers[0];
    let second = peers[1];
    let first_handle = rimz::address::agent_handle(first, &peers, true);
    let second_handle = rimz::address::agent_handle(second, &peers, true);
    seed_context_fill(&env, first.agent_id.as_str(), 80);
    seed_context_fill(&env, second.agent_id.as_str(), 20);
    let trace = env.project_root.join("r1-fanout-receipt.log");
    let output = run_success(
        traced_rimz(&env, &trace).args([
            "message",
            "--steer",
            "@all",
            "--smart-compact",
            "70%",
            "--",
            "fanout receipt",
        ]),
        "fanout smart-compact steer",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (_, compacted) = stdout
        .split_once("; compacted: ")
        .unwrap_or_else(|| panic!("expected compacted receipt in stdout: {stdout}"));
    assert!(
        compacted.contains(&first_handle),
        "first target should be listed as compacted: {stdout}"
    );
    assert!(
        !compacted.contains(&second_handle),
        "uncompacted second target must not be listed as compacted: {stdout}"
    );
    let first_pane = first.pane.as_ref().unwrap().pane_id.raw();
    let second_pane = second.pane.as_ref().unwrap().pane_id.raw();
    let lines = trace_lines(&trace);
    assert!(
        lines.iter().any(|line| line.contains(&format!(
            "\taction\twrite-chars\t--pane-id\t{first_pane}\t--\t/compact"
        ))),
        "first target should receive /compact: {lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains(&format!(
            "\taction\twrite-chars\t--pane-id\t{second_pane}\t--\t/compact"
        ))),
        "second target must not receive /compact: {lines:?}"
    );

    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_resting_agent(&env, "sess-r1-c", "r1-c", &[("ZELLIJ_PANE_ID", "3")]);
    register_resting_agent(&env, "sess-r1-d", "r1-d", &[("ZELLIJ_PANE_ID", "4")]);
    let snapshot = env.store().snapshot_cached().unwrap();
    let peers = rimz::address::addressable_agents(&snapshot);
    assert_eq!(peers.len(), 2);
    let first = peers[0];
    let second = peers[1];
    let second_pane = second.pane.as_ref().unwrap().pane_id.clone();
    seed_context_fill(&env, first.agent_id.as_str(), 80);
    seed_context_fill(&env, second.agent_id.as_str(), 20);
    let trace = env.project_root.join("r1-fanout-defer.log");
    let before = DeliveryRendezvous::new(&env, "r1-fanout-before-write");
    let child = traced_rimz(&env, &trace)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args([
            "message",
            "--steer",
            "@all",
            "--smart-compact",
            "70%",
            "--",
            "fanout defer",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    before.arrive().write_all(&[1]).unwrap();
    before.arrive().write_all(&[1]).unwrap();
    let mut third = before.arrive();
    rimz::store::hibernate::record(
        env.store().paths(),
        rimz::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: second.agent_id.clone(),
            pane_id: second_pane,
            since: jiff::Timestamp::now(),
            reclaimed_bytes: 0,
            wake_error: None,
            wake_retry: None,
            restart: None,
            stage: rimz::store::hibernate::Stage::Hibernating,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    third.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let deferred = env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|message| message.body == MessageBody::Prompt && message.agent_id == second.agent_id)
        .expect("deferred second prompt remains queued");
    assert_eq!(deferred.status, MessageStatus::Queued);
    assert_eq!(deferred.auto_compact, Some(AutoCompact::Percent(70)));
}
