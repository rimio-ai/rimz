#[cfg(unix)]
use crate::common::room::{bind_child_panes, seed_live_zellij_room};
#[cfg(unix)]
use crate::common::{
    CommandTimeoutExt, path_with_front, write_failing_agent_shim, write_fake_login_shell,
};
use crate::common::{Env, zellij_trace_shim};
#[cfg(unix)]
use crate::common::{trust_codex_hooks, trust_codex_preflight_hooks, trust_codex_project};
use jiff::Timestamp;
use rimz::agents::PermissionMode;
use rimz::agents::{
    AgentContext, AgentLifecycleObservation, AgentRateLimits, AgentTurnError, LaunchParams,
    LifecycleSignal, RateLimitCacheEntry, RateLimitWindow, RateLimitsCache, SessionOrigin,
    TurnErrorClass,
};
use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId, RunId, ViewKind, WorkspaceId};
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use rimz::store::run::{RunRecord, RunStatus, RunVerify, WakeupFrame};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "run/launch_characterization.rs"]
mod launch_characterization;

#[cfg(unix)]
#[path = "run/command_cells.rs"]
mod command_cells;

#[path = "run/calls.rs"]
mod calls;

#[path = "run/late_wait.rs"]
mod late_wait;

#[path = "run/message_stop.rs"]
mod message_stop;

#[test]
fn run_record_json_shape_is_pinned() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace id");
    let mut record = RunRecord::new(
        workspace_id,
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "p".into(),
        "/tmp/w".into(),
    );
    record.run_id = RunId::parse("run_0123456789abcdef0123456789abcdef").expect("run id");
    let now: Timestamp = "2026-01-01T00:00:00Z".parse().expect("timestamp");
    record.started_at = now;
    record.updated_at = now;
    let required = json!({
        "run_id": "run_0123456789abcdef0123456789abcdef",
        "workspace_id": "ws_0123456789abcdef01234567",
        "kind": "claude",
        "status": "pending",
        "permission_mode": "auto",
        "prompt": "p",
        "worktree_path": "/tmp/w",
        "started_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    });
    assert_eq!(serde_json::to_value(&record).expect("run JSON"), required);

    let old: RunRecord = serde_json::from_value(required.clone()).expect("old run record");
    assert_eq!(old, record);
    assert!(!old.keep);
    assert!(!old.subagent);
    assert_eq!(old.agent_id, None);
    assert_eq!(old.agent_name, None);
    assert_eq!(old.pane_id, None);
    assert_eq!(old.provider_pid, None);
    assert_eq!(old.provider_process_start, None);
    assert_eq!(old.transcript_path, None);
    assert_eq!(old.failure_tail, None);
    assert_eq!(old.retry_of, None);
    assert_eq!(old.loop_task, None);
    assert_eq!(old.verify, None);
    assert_eq!(old.joined_at, None);
    assert_eq!(old.report_message_id, None);
    assert_eq!(old.budget, None);
    assert_eq!(old.cost_usd, None);
    assert_eq!(old.input_tokens, None);
    assert_eq!(old.output_tokens, None);
    assert_eq!(old.last_message, None);
    assert_eq!(old.deadline_at, None);
    assert_eq!(old.timeout, None);
    assert_eq!(old.grace, None);
    assert!(old.warn.is_empty());
    assert_eq!(old.deadline_notice_at, None);
    assert_eq!(old.completed_at, None);

    record.keep = true;
    record.timeout = Some(Duration::from_secs(1800));
    record.grace = Some(Duration::from_secs(180));
    record.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    record.deadline_notice_at = Some(now);
    record.verify = Some(RunVerify {
        cmd: "true".into(),
        attempts: 1,
        passed: true,
        code: Some(0),
        timed_out: false,
        output: "verified".into(),
    });
    record.status = RunStatus::Completed;
    record.completed_at = Some(now);
    let mut populated = required;
    populated["keep"] = json!(true);
    populated["timeout"] = json!("30m");
    populated["grace"] = json!("3m");
    populated["warn"] = json!(["6m", "3m"]);
    populated["deadline_notice_at"] = json!("2026-01-01T00:00:00Z");
    populated["verify"] = json!({
        "cmd": "true",
        "attempts": 1,
        "passed": true,
        "code": 0,
        "timed_out": false,
        "output": "verified"
    });
    populated["status"] = json!("completed");
    populated["completed_at"] = json!("2026-01-01T00:00:00Z");
    let serialized = serde_json::to_value(&record).expect("populated run JSON");
    assert_eq!(serialized, populated);
    assert_eq!(
        serde_json::from_value::<RunRecord>(serialized).expect("populated run record"),
        record
    );
}

#[cfg(unix)]
#[test]
fn default_print_run_ignores_a_named_account_panes_exported_home() {
    use crate::common::{hermetic_providers as hermetic, provider_bin, write_path_shim};

    let Ok(tmux) = which::which("tmux") else {
        crate::common::skip("tmux not on PATH");
        return;
    };
    let env = Env::new();
    env.install_agent_hooks("claude");
    let shell = write_fake_login_shell(&env, "native-login-sh", &[]);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[agents]\nisolation = 'host'\nshell = {:?}\n", shell),
    )
    .unwrap();
    let home = env.home_root.join("work home");
    let added = hermetic(&env, &mut env.rimz())
        .args(["accounts", "add", "claude", "work", "--home"])
        .arg(&home)
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    crate::common::trust_claude_project(&env, &env.project_root);
    std::fs::copy(
        env.home_root.join(".claude.json"),
        home.join(".claude.json"),
    )
    .unwrap();
    std::os::unix::fs::symlink(tmux, provider_bin(&env).join("tmux")).unwrap();
    let log = env.home_root.join("launch-home");
    write_path_shim(
        &provider_bin(&env),
        "claude",
        &format!(
            "case \"$*\" in\n  *--version*) echo '2.1.296 (Claude Code)';;\n  'auth status') echo '{{\"loggedIn\": true}}';;\n  *) printf '%s\\n' \"${{CLAUDE_CONFIG_DIR:-unset}}\" > '{}';;\nesac",
            log.display()
        ),
    );
    let output = hermetic(&env, &mut env.rimz())
        .env("CLAUDE_CONFIG_DIR", &home)
        .args(["--mux", "tmux", "agents", "claude", "hello", "-p"])
        .bounded_output()
        .unwrap();
    let launched_home = std::fs::read_to_string(log)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(launched_home.trim(), "unset");
}

#[test]
fn wakeup_frame_json_shape_is_pinned() {
    let frame = WakeupFrame::RunCompleted {
        workspace_id: WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace id"),
        run_id: RunId::parse("run_0123456789abcdef0123456789abcdef").expect("run id"),
        status: RunStatus::Completed,
    };
    assert_eq!(
        serde_json::to_string(&frame).expect("wake frame JSON"),
        r#"{"kind":"run_completed","workspace_id":"ws_0123456789abcdef01234567","run_id":"run_0123456789abcdef0123456789abcdef","status":"completed"}"#
    );
}

#[test]
fn hidden_timeout_helper_settles_only_an_overdue_run() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let now = Timestamp::now();

    let mut overdue = create_running_named_run(&env, &store, "overdue");
    overdue.deadline_at = Some(now - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &overdue).expect("write overdue run");
    let mut future = create_running_named_run(&env, &store, "future");
    future.deadline_at = Some(now + Duration::from_secs(60));
    rimz::harness::run::create(store.paths(), &future).expect("write future run");

    for run in [&overdue, &future] {
        let request = rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: run.run_id.clone(),
            interrupted_at: None,
            turn_started_at: None,
        };
        let output = env
            .rimz()
            .current_dir(&env.project_root)
            .args(rimz::child_process::agent_helper_argv(
                "run-timeout",
                &request,
            ))
            .output()
            .expect("run timeout helper");
        assert!(
            output.status.success(),
            "timeout helper failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert_eq!(
        rimz::harness::run::load(store.paths(), &overdue.run_id)
            .expect("load overdue run")
            .status,
        RunStatus::TimedOut
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &future.run_id)
            .expect("load future run")
            .status,
        RunStatus::Running
    );
}

/// Runs the hidden timeout helper once for `request` and asserts it exits cleanly.
fn run_timeout_helper(env: &Env, request: &rimz::harness::run_timeout::RunTimeoutRequest) {
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(rimz::child_process::agent_helper_argv(
            "run-timeout",
            request,
        ))
        .output()
        .expect("run timeout helper");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn hidden_timeout_helper_opens_an_interrupt_hold_and_cancels_it_once_expired() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let transcript = env.project_root.join("held.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"half a report\"}]}}\n",
    )
    .unwrap();
    let mut record = create_running_named_run(&env, &store, "held-child");
    record.kind = AgentKind::new_unchecked("claude");
    record.subagent = true;
    record.agent_id = Some(AgentSessionId::from("held-child"));
    record.deadline_at = Some(Timestamp::now() + Duration::from_secs(1800));
    record.transcript_path = Some(transcript.to_string_lossy().into_owned());
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let marker = Timestamp::now() - Duration::from_secs(61);
    let mut request = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: record.run_id.clone(),
        interrupted_at: Some(marker),
        turn_started_at: None,
    };
    run_timeout_helper(&env, &request);
    let held = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(held.status, RunStatus::Running, "the stamp settles nothing");
    assert_eq!(held.interrupted_at, Some(marker));

    request.interrupted_at = None;
    run_timeout_helper(&env, &request);
    let settled = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(settled.status, RunStatus::Canceled);
    assert_eq!(settled.last_message.as_deref(), Some("half a report"));
    assert_eq!(
        std::fs::read_to_string(
            rimz::harness::run::response_path(store.paths(), &settled).unwrap()
        )
        .unwrap(),
        "half a report\n",
        "the expiry publishes the harvested response"
    );
    run_timeout_helper(&env, &request);
    assert_eq!(
        rimz::harness::run::load(store.paths(), &record.run_id).unwrap(),
        settled,
        "a second pass writes nothing"
    );
}

#[test]
fn hidden_timeout_helper_closes_hold_for_recorded_turn_start_before_judging_expiry_or_stop() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let now = Timestamp::now();

    let mut held = create_running_named_run(&env, &store, "lost-prompt-child");
    held.kind = AgentKind::new_unchecked("claude");
    held.subagent = true;
    held.agent_id = Some(AgentSessionId::from("lost-prompt-child"));
    held.deadline_at = Some(now + Duration::from_secs(1800));
    held.interrupted_at = Some(now - Duration::from_secs(30));
    rimz::harness::run::create(store.paths(), &held).unwrap();

    let lost_prompt_at = now - Duration::from_secs(10);
    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: held.run_id.clone(),
            interrupted_at: None,
            turn_started_at: Some(lost_prompt_at),
        },
    );
    let closed = rimz::harness::run::load(store.paths(), &held.run_id).unwrap();
    assert_eq!(closed.status, RunStatus::Running);
    assert_eq!(closed.interrupted_at, None);
    assert_eq!(closed.turn_opened_at, Some(lost_prompt_at));

    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: held.run_id.clone(),
            interrupted_at: Some(now - Duration::from_secs(20)),
            turn_started_at: None,
        },
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &held.run_id)
            .unwrap()
            .interrupted_at,
        None,
        "a marker older than the stamped turn start opens no hold"
    );

    let stop = rimz::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("lost-prompt-child")),
        rimz::agents::LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    let settled = rimz::harness::run::record_lifecycle(
        store.paths(),
        &held.run_id,
        "claude",
        &stop,
        Some("finished answer".to_owned()),
        || None,
    )
    .unwrap()
    .expect("stop settles the run");
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.last_message.as_deref(), Some("finished answer"));

    let mut second_esc = create_running_named_run(&env, &store, "second-esc-child");
    second_esc.kind = AgentKind::new_unchecked("claude");
    second_esc.subagent = true;
    second_esc.agent_id = Some(AgentSessionId::from("second-esc-child"));
    second_esc.deadline_at = Some(now + Duration::from_secs(1800));
    second_esc.interrupted_at = Some(now - Duration::from_secs(100));
    rimz::harness::run::create(store.paths(), &second_esc).unwrap();

    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: second_esc.run_id.clone(),
            interrupted_at: None,
            turn_started_at: Some(now - Duration::from_secs(80)),
        },
    );
    let second_marker = now - Duration::from_secs(61);
    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: second_esc.run_id.clone(),
            interrupted_at: Some(second_marker),
            turn_started_at: None,
        },
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &second_esc.run_id)
            .unwrap()
            .interrupted_at,
        Some(second_marker)
    );
    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: second_esc.run_id.clone(),
            interrupted_at: None,
            turn_started_at: None,
        },
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &second_esc.run_id)
            .unwrap()
            .status,
        RunStatus::Canceled
    );

    let mut stop_vs_expired = create_running_named_run(&env, &store, "stop-vs-expired");
    stop_vs_expired.kind = AgentKind::new_unchecked("kimi");
    stop_vs_expired.subagent = true;
    stop_vs_expired.deadline_at = Some(now - Duration::from_secs(1));
    stop_vs_expired.grace = Some(Duration::from_secs(180));
    stop_vs_expired.interrupted_at = Some(now - Duration::from_secs(70));
    rimz::harness::run::create(store.paths(), &stop_vs_expired).unwrap();
    let newer_request = now - Duration::from_secs(30);
    run_timeout_helper(
        &env,
        &rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: stop_vs_expired.run_id.clone(),
            interrupted_at: None,
            turn_started_at: Some(newer_request),
        },
    );
    let after_stop = rimz::harness::run::load(store.paths(), &stop_vs_expired.run_id).unwrap();
    assert_eq!(after_stop.status, RunStatus::Running);
    assert_eq!(after_stop.interrupted_at, None);
    assert_eq!(after_stop.turn_opened_at, Some(newer_request));
    assert_eq!(after_stop.deadline_notice_at, stop_vs_expired.deadline_at);
}

#[test]
fn hidden_deadline_helper_claims_pane_stop_once_without_timing_out() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = create_running_named_run(&env, &store, "deadline-child");
    record.kind = AgentKind::new_unchecked("kimi");
    record.subagent = true;
    record.deadline_at = Some(Timestamp::now() - Duration::from_secs(1));
    record.grace = Some(Duration::from_secs(180));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let request = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: record.run_id.clone(),
        interrupted_at: None,
        turn_started_at: None,
    };
    for _ in 0..2 {
        let output = env
            .rimz()
            .current_dir(&env.project_root)
            .args(rimz::child_process::agent_helper_argv(
                "run-timeout",
                &request,
            ))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let loaded = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
        assert_eq!(loaded.status, RunStatus::Running);
        assert_eq!(loaded.deadline_notice_at, record.deadline_at);
    }
    assert!(
        store.list_messages().unwrap().is_empty(),
        "no pane or recipient: no stop message can be queued"
    );
}

#[test]
fn hidden_timeout_helper_harvests_last_assistant_and_preserves_existing_response() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let transcript = env.project_root.join("partial.jsonl");
    std::fs::write(&transcript, concat!(
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"first answer\"}]}}\n",
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"last answer\"}]}}\n",
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"  \"}]}}\n"
    )).unwrap();
    for existing in [None, Some("existing answer")] {
        let mut record = create_running_named_run(&env, &store, "deadline-child");
        record.kind = AgentKind::new_unchecked("claude");
        record.subagent = true;
        record.keep = true;
        record.deadline_at = Some(Timestamp::now() - Duration::from_secs(181));
        record.grace = Some(Duration::from_secs(180));
        record.transcript_path = Some(transcript.to_string_lossy().into_owned());
        record.last_message = existing.map(str::to_owned);
        rimz::harness::run::create(store.paths(), &record).unwrap();
        let request = rimz::harness::run_timeout::RunTimeoutRequest {
            workspace_id: env.workspace_id.clone(),
            run_id: record.run_id.clone(),
            interrupted_at: None,
            turn_started_at: None,
        };
        for _ in 0..2 {
            let output = env
                .rimz()
                .current_dir(&env.project_root)
                .args(rimz::child_process::agent_helper_argv(
                    "run-timeout",
                    &request,
                ))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let settled = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
            assert_eq!(settled.status, RunStatus::TimedOut);
            let expected = existing.unwrap_or("last answer");
            assert_eq!(settled.last_message.as_deref(), Some(expected));
            assert_eq!(
                std::fs::read_to_string(
                    rimz::harness::run::response_path(store.paths(), &settled).unwrap()
                )
                .unwrap(),
                format!("{expected}\n")
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn hidden_timeout_helper_signals_pre_hook_provider_without_killing_wrapper() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut provider = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn provider");
    let mut wrapper = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn wrapper");
    let provider_start =
        rimz::proc::process_start_token(provider.id()).expect("provider process start token");

    let mut run = create_running_named_run(&env, &store, "pre-hook-timeout");
    run.subagent = true;
    run.deadline_at = Some(Timestamp::now() - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &run).expect("write overdue subagent");
    rimz::harness::run::record_provider_process(
        store.paths(),
        &run.run_id,
        provider.id(),
        Some(provider_start.clone()),
    )
    .expect("persist provider process");

    let launch_id = AgentSessionId::from("launch-pre-hook-timeout");
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id,
            workspace.session_name,
            &run.kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: launch_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: run.agent_name.clone().expect("run name"),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(run.run_id.clone()),
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%42")),
                runtime_owner: Some(rimz::store::runtime::process_owner(
                    rimz::RuntimeOwnerKind::Agent,
                    launch_id.as_str(),
                    wrapper.id(),
                )),
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some(run.prompt.clone()),
                description: None,
            },
        ))
        .expect("append provisional wrapper-owned row");
    let provisional = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read provisional row")
        .agents
        .into_iter()
        .find(|agent| agent.agent_id == launch_id)
        .expect("provisional row");
    assert_eq!(run.agent_id, None);
    assert_eq!(
        provisional.runtime_owner.as_ref().map(|owner| owner.pid),
        Some(wrapper.id()),
        "before the first hook the lifecycle row is owned by the wrapper"
    );

    let request = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: run.run_id.clone(),
        interrupted_at: None,
        turn_started_at: None,
    };
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(rimz::child_process::agent_helper_argv(
            "run-timeout",
            &request,
        ))
        .output()
        .expect("run timeout helper");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && rimz::proc::process_liveness(provider.id(), Some(&provider_start))
            == rimz::proc::ProcessLiveness::Live
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let provider_live = rimz::proc::process_liveness(provider.id(), Some(&provider_start))
        == rimz::proc::ProcessLiveness::Live;
    let wrapper_live = wrapper.try_wait().expect("probe wrapper").is_none();
    let _ = provider.kill();
    let _ = wrapper.kill();
    let _ = provider.wait();
    let _ = wrapper.wait();

    assert!(
        output.status.success(),
        "timeout helper failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!provider_live, "timeout helper should SIGTERM the provider");
    assert!(
        wrapper_live,
        "timeout helper must target the pre-hook provider, not its wrapper"
    );
}

#[cfg(unix)]
#[test]
fn qwen_supervised_run_exits_125_before_recording_when_exact_quota_is_spent() {
    let env = Env::new();
    let settings = env.agent_config_path("qwen");
    std::fs::create_dir_all(settings.parent().expect("Qwen config parent"))
        .expect("create Qwen config");
    std::fs::write(
        &settings,
        r#"{
            "security":{"auth":{"selectedType":"openai"}},
            "model":{"name":"qwen3-coder-plus"},
            "modelProviders":{"openai":[{
                "id":"qwen3-coder-plus",
                "baseUrl":"https://coding-intl.dashscope.aliyuncs.com/v1",
                "envKey":"BAILIAN_CODING_PLAN_API_KEY"
            }]},
            "env":{"BAILIAN_CODING_PLAN_API_KEY":"sentinel-qwen-secret"}
        }"#,
    )
    .expect("write Qwen settings");
    env.install_agent_hooks("qwen");

    let launch_env = BTreeMap::from([("HOME".to_owned(), env.home_root.display().to_string())]);
    let adapter = rimz::agents::find_definition("qwen").expect("Qwen definition");
    let argv = adapter
        .launch_command(&[], Some("work"))
        .expect("Qwen launch argv");
    let binding = adapter
        .resolve_managed_launch(&env.project_root, &launch_env, None, &argv)
        .binding()
        .cloned()
        .expect("exact Qwen binding");
    let encoded = serde_json::to_value(&binding).expect("serialize binding");
    let account_key = encoded["account_key"]
        .as_str()
        .expect("binding account key")
        .to_owned();
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    rimz::disk::atomic::write_temp_then_rename_cache(
        &RateLimitsCache::shared_path(&runtime),
        &RateLimitsCache {
            entries: [(
                rimz::agents::account::AccountUsageKey::new(
                    rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("qwen")),
                    binding.scope().clone(),
                ),
                RateLimitCacheEntry {
                    scope: binding.scope().clone(),
                    account_key: Some(account_key.clone()),
                    limits: AgentRateLimits {
                        windows: vec![RateLimitWindow {
                            used_percentage: Some(100),
                            resets_at: Some(Timestamp::now() + jiff::SignedDuration::from_hours(1)),
                            duration_mins: Some(5 * 60),
                            ..RateLimitWindow::default()
                        }],
                    },
                    bound_limits: None,
                    pending: Vec::new(),
                    unknown_since_ms: None,
                    reset_spotted_at_ms: None,
                },
            )]
            .into_iter()
            .collect(),
            ..RateLimitsCache::default()
        },
    )
    .expect("write exact quota cache");
    assert!(
        rimz::agents::provider_budget_gate(
            &runtime,
            &rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("qwen")),
            &binding,
            Timestamp::now()
        )
        .is_some(),
        "the exact cache must close the provider gate before the subprocess runs"
    );

    let agent_bin = write_failing_agent_shim(&env, "qwen", 1);
    let shell = write_fake_login_shell(&env, "qwen-quota-test-sh", &[]);
    let out = env
        .rimz()
        .args(["agents", "qwen", "work", "-p"])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env_remove("OPENAI_BASE_URL")
        .env_remove("OPENAI_MODEL")
        .env_remove("QWEN_MODEL")
        .env_remove("QWEN_CODE_SYSTEM_DEFAULTS_PATH")
        .env_remove("QWEN_CODE_SYSTEM_SETTINGS_PATH")
        .bounded_output()
        .expect("spawn Qwen print run");

    assert_eq!(
        out.status.code(),
        Some(125),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Qwen Alibaba International 5h window exhausted"),
        "{stderr}"
    );
    assert!(!stderr.contains("sentinel-qwen-secret"), "{stderr}");
    assert!(!stderr.contains(&account_key), "{stderr}");
    assert!(
        rimz::harness::run::list(env.store().paths())
            .expect("list runs")
            .is_empty(),
        "quota must gate before recording a run"
    );
}

#[test]
fn kiro_supervised_run_requires_hooks_before_recording_or_launching() {
    let env = Env::new();
    let out = env
        .rimz()
        .args(["agents", "kiro", "summarize", "-p"])
        .output()
        .expect("spawn Kiro print run");

    assert!(
        !out.status.success(),
        "Kiro print run without hooks should fail\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("run `rimz hooks install kiro`"),
        "error should name the hook install fix\nstderr:\n{stderr}"
    );
    assert!(
        rimz::harness::run::list(env.store().paths())
            .expect("list runs")
            .is_empty(),
        "refused run must fail before creating state"
    );
}

#[cfg(unix)]
#[test]
fn tier_subagent_routes_spent_provider_and_records_one_assist() {
    for routing in ["fallback", "off"] {
        assert_tier_launch(routing, "subagent");
    }
}

#[cfg(unix)]
#[test]
fn tier_unbuildable_launch_records_the_event_and_one_assist() {
    for routing in ["fallback", "off"] {
        assert_tier_launch(routing, "subagent-unbuildable");
    }
}

#[cfg(unix)]
#[test]
fn tier_all_unavailable_launch_records_no_assist() {
    assert_tier_launch("fallback", "subagent-all-unavailable");
}

#[cfg(unix)]
#[test]
fn tier_same_pane_records_assist_before_exec() {
    assert_tier_launch("fallback", "same-pane");
}

#[cfg(unix)]
#[test]
fn tier_picker_launch_warns_like_a_fresh_launch() {
    assert_tier_launch("fallback", "same-pane-picker");
}

#[cfg(unix)]
#[test]
fn tier_cohort_resume_records_only_fresh_seat_assists() {
    assert_tier_launch("fallback", "resume");
}

#[cfg(unix)]
#[test]
fn tier_lane_resume_records_assist_after_tab_opens() {
    assert_tier_launch("fallback", "lane");
}

#[cfg(unix)]
#[test]
fn lane_resume_refuses_a_login_without_hooks() {
    assert_tier_launch("fallback", "lane-unhooked");
}

#[cfg(unix)]
#[test]
fn tier_lane_resume_failed_tab_closes_launch_without_assist() {
    assert_tier_launch("fallback", "lane-fails");
}

#[cfg(unix)]
#[test]
fn cohort_resume_seat_refilled_after_tab_opens() {
    assert_tier_launch("fallback", "resume-refilled");
}

#[cfg(unix)]
#[test]
fn cohort_resume_seat_refilled_failed_tab_stays_pending() {
    assert_tier_launch("fallback", "resume-refilled-fails");
}

#[cfg(unix)]
#[test]
fn lane_resume_seat_refilled_after_tab_opens() {
    assert_tier_launch("fallback", "lane-refilled");
}

#[cfg(unix)]
#[test]
fn lane_resume_seat_refilled_failed_tab_stays_pending() {
    assert_tier_launch("fallback", "lane-refilled-fails");
}

#[cfg(unix)]
fn assert_tier_launch(routing: &str, surface: &str) {
    let unbuildable = surface == "subagent-unbuildable";
    let all_unavailable = surface == "subagent-all-unavailable";
    let moved = !all_unavailable && (routing == "fallback" || unbuildable);
    let same_pane = surface.starts_with("same-pane");
    let interactive = !surface.starts_with("subagent");
    let lane = surface.starts_with("lane");
    let resume = surface.starts_with("resume") || lane;
    let refilled = surface.contains("refilled");
    let failed_tab = surface.ends_with("-fails");
    let env = Env::new();
    for kind in ["claude", "codex"] {
        env.install_agent_hooks(kind);
        std::fs::create_dir_all(env.rimz_home().join("agents")).unwrap();
        std::fs::write(
            env.rimz_home().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::create_dir_all(env.rimz_home().join("subagents")).unwrap();
    std::fs::write(
        env.rimz_home().join("subagents/worker.md"),
        if unbuildable {
            "---\ndescription: Worker\ntier: senior\ntools: [Bash, Skill]\nskills: [work]\n---\nWork."
        } else {
            "---\ndescription: Worker\ntier: senior\ntools: [Bash]\n---\nWork."
        },
    )
    .unwrap();
    if unbuildable {
        std::fs::create_dir_all(env.rimz_home().join("skills/work")).unwrap();
        std::fs::write(
            env.rimz_home().join("skills/work/SKILL.md"),
            "---\ndescription: Work\ndisable-model-invocation: true\n---\nWork.",
        )
        .unwrap();
    }
    std::fs::copy(
        env.rimz_home().join("subagents/worker.md"),
        env.rimz_home().join("agents/preview.md"),
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[tiers]\nrouting = '{routing}'\n[agents]\nisolation = 'host'\n"),
    )
    .unwrap();
    std::fs::create_dir_all(env.rimz_home().join("teams")).unwrap();
    std::fs::write(env.rimz_home().join("teams/duo.md"), "---\ndescription: Duo\nleader: writer\nstages: [Work]\nroles:\n  - role: writer\n    profile: preview\n    owns: [Work]\n  - role: coder\n    profile: preview\n---\nWork together.").unwrap();
    trust_codex_project(&env, &env.project_root);
    trust_codex_hooks(&env);
    crate::common::trust_claude_project(&env, &env.project_root);
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    write_failing_agent_shim(&env, "claude", 1);
    let shell = write_fake_login_shell(&env, "tier-test-sh", &[]);
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().unwrap();
    let exhausted_entry = || RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(100),
                resets_at: Some("2099-01-01T00:00:00Z".parse().unwrap()),
                duration_mins: Some(300),
                ..Default::default()
            }],
        },
        ..Default::default()
    };
    let mut rate_entries = std::collections::BTreeMap::from([(
        rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
        exhausted_entry(),
    )]);
    if all_unavailable {
        rate_entries.insert(
            rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("codex")).into(),
            exhausted_entry(),
        );
    }
    env.publish_rate_limits(&RateLimitsCache {
        entries: rate_entries,
        ..Default::default()
    });
    let kind = if moved { "codex" } else { "claude" };
    let model = if moved { "astra" } else { "opus" };
    let preview = env
        .rimz()
        .args(["agents", "explain", "preview", "--json"])
        .env("SHELL", &shell)
        .env("PATH", path_with_front(&agent_bin))
        .bounded_output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["kind"], kind);
    assert_eq!(preview["model"], model);
    assert_eq!(preview["tier"], "senior");
    assert_eq!(
        preview["profile"]["chain"],
        serde_json::json!(["preview", kind])
    );
    if unbuildable {
        assert_eq!(preview["tier_unbuildable"][0]["model"], "opus");
        assert!(
            preview["tier_unbuildable"][0]["error"]
                .as_str()
                .unwrap()
                .contains("user-only")
        );
        let human = env
            .rimz()
            .args(["agents", "explain", "preview"])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .bounded_output()
            .unwrap();
        assert!(
            human.status.success(),
            "{}",
            String::from_utf8_lossy(&human.stderr)
        );
        let human = String::from_utf8_lossy(&human.stdout);
        assert!(
            human.contains("opus: not buildable: ") && human.contains("user-only"),
            "{human}"
        );
        let exact = env
            .rimz()
            .args(["agents", "explain", "preview", "--model", "opus"])
            .env("SHELL", &shell)
            .env("PATH", path_with_front(&agent_bin))
            .bounded_output()
            .unwrap();
        assert!(!exact.status.success());
        let error = String::from_utf8_lossy(&exact.stderr);
        for fragment in ["preview", "opus", "claude", "user-only"] {
            assert!(error.contains(fragment), "{error}");
        }
    } else if moved {
        assert_eq!(preview["tier_skipped"][0]["reason"], "exhausted");
    } else if all_unavailable {
        assert!(preview.get("tier_skipped").is_none());
    }
    assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
    let trace = env.project_root.join("tier-launch.log");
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
                agent_id: "parent-session".into(),
                launch_id: Some("parent-launch".into()),
                agent_name: "parent".into(),
                agent_name_explicit: true,
                launch: if resume {
                    LaunchParams {
                        lane: lane.then(|| {
                            crate::common::wait::stamped_lane(&env, &env.project_root, "restore")
                        }),
                        profile: Some("duo.coder".into()),
                        team: Some("duo".into()),
                        role: Some("coder".into()),
                        tier: Some(Box::new(rimz::agents::TierStamp {
                            tier: rimz::config::tiers::ModelTier::Senior,
                            model: "opus".into(),
                            used_tier: None,
                            unbuildable: Vec::new(),
                            skipped: vec![rimz::agents::TierSkip {
                                model: "astra".into(),
                                reason: rimz::agents::TierSkipReason::LoggedOut,
                            }],
                        })),
                        ..Default::default()
                    }
                } else {
                    LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    if resume {
        let transcript = env.project_root.join("closed.jsonl");
        if !refilled {
            std::fs::write(&transcript, "{}\n").unwrap();
        }
        let mut observation =
            AgentLifecycleObservation::new(Some("parent-session".into()), LifecycleSignal::Ended);
        observation.transcript_path = Some(transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &observation,
            ))
            .unwrap();
    }
    if refilled {
        std::fs::create_dir_all(store.paths().pending_recovery.parent().unwrap()).unwrap();
        std::fs::write(
            &store.paths().pending_recovery,
            r#"{"version":1,"agents":[["claude","parent-session"]]}"#,
        )
        .unwrap();
        let parent = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id.as_str() == "parent-session")
            .unwrap();
        assert!(!matches!(
            rimz::store::runtime::agent_liveness(&parent),
            rimz::store::runtime::AgentLiveness::Live { .. }
        ));
        assert!(!rimz::harness::resume::resume_session_present(&parent));
        // A lane needs a backed root before it plans closed-team refills.
        if lane {
            let mut backed = store
                .read_events()
                .unwrap()
                .into_iter()
                .find_map(|event| match event.kind() {
                    rimz::store::event::EventKind::AgentLaunch(payload) => Some(payload),
                    _ => None,
                })
                .unwrap();
            backed.agent_id = "backed-session".into();
            backed.launch_id = Some("backed-launch".into());
            backed.agent_name = "backed".into();
            backed.pane_id = None;
            let backed_path = std::path::PathBuf::from(backed.worktree_path.clone().unwrap());
            backed.launch = LaunchParams {
                lane: Some(crate::common::wait::stamped_lane(
                    &env,
                    &backed_path,
                    "restore",
                )),
                ..Default::default()
            };
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    backed,
                ))
                .unwrap();
            let transcript = env.project_root.join("backed.jsonl");
            std::fs::write(&transcript, "{}\n").unwrap();
            let mut observation = AgentLifecycleObservation::new(
                Some("backed-session".into()),
                LifecycleSignal::Ended,
            );
            observation.transcript_path = Some(transcript.display().to_string());
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    "SessionEnd",
                    &observation,
                ))
                .unwrap();
        }
    }
    seed_live_zellij_room(
        &runtime,
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").unwrap();
    let mut command = env.rimz();
    command
        .args(match surface {
            "same-pane" => vec!["--mux", "zellij", "agents", "preview"],
            "same-pane-picker" => vec!["--mux", "zellij", "agents", "preview", "--resume"],
            _ if resume && !lane => vec!["--mux", "zellij", "agents", "duo", "--continue"],
            _ if lane => vec!["--mux", "zellij", "agents", "resume", "#restore"],
            _ => vec!["--mux", "zellij", "subagents", "worker", "work"],
        })
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_PRESENCE_PLUGIN", presence)
        .env("ZELLIJ_PANE_ID", "2")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        );
    if interactive {
        command.env_remove(rimz::harness::launch::ENV_AGENT_KIND);
        command.env_remove(rimz::harness::launch::ENV_AGENT_ID);
    }
    if lane {
        command.env(
            "RIMZ_TEST_ZELLIJ_ASSIST_LOG",
            env.rimz_home().join("logs/assists.log.jsonl"),
        );
    }
    if refilled {
        command.env("RIMZ_TEST_ZELLIJ_TRACE_TIME", "1");
    }
    if failed_tab {
        command.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB", "1");
    }
    if surface == "lane-unhooked" {
        std::fs::remove_file(env.agent_config_path("claude")).unwrap();
    }
    let binder = (!interactive).then(|| bind_child_panes(&store, &trace, &workspace.session_name));
    let output = command.bounded_output().unwrap();
    assert!(
        same_pane || output.status.success() == !(failed_tab || surface == "lane-unhooked"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(binder);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let moves: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("tier senior chose"))
        .collect();
    assert_eq!(
        moves.len(),
        usize::from(!resume && moved),
        "{surface}: {stderr}"
    );
    if let Some(line) = moves.first() {
        assert!(line.contains("astra"), "{line}");
        assert!(
            line.contains(if interactive { "preview" } else { "worker" }),
            "{line}"
        );
        if unbuildable {
            assert!(
                line.contains("opus: not buildable:") && line.contains("user-only"),
                "{line}"
            );
        } else {
            assert!(line.contains("opus: exhausted"), "{line}");
        }
    }
    if lane && refilled {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.starts_with("resuming 3 agents in '#restore'\n"),
            "the announcement must precede even a failed tab open: {stdout}"
        );
    }
    if resume && !lane && refilled {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.starts_with("resuming duo in #"), "{stdout}");
    }
    let events = env.read_events();
    if refilled {
        let refills: Vec<_> = events
            .iter()
            .filter(|event| matches!(event.kind(),
                rimz::store::event::EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("rimz.seat-refilled")
                        && payload.observation.signal == LifecycleSignal::Ended
                        && payload.observation.agent_id.as_ref().is_some_and(|id| id.as_str() == "parent-session")))
            .collect();
        assert_eq!(refills.len(), usize::from(!failed_tab), "refilled seat end");
        let trace = std::fs::read_to_string(&trace).unwrap();
        let opened_at: i128 = trace
            .lines()
            .find_map(|line| line.strip_prefix("new-tab-at\t"))
            .unwrap()
            .parse()
            .unwrap();
        for event in refills {
            assert!(event.timestamp.as_nanosecond() > opened_at);
        }
        let pending: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&store.paths().pending_recovery).unwrap())
                .unwrap();
        assert_eq!(
            pending["agents"],
            if failed_tab {
                json!([["claude", "parent-session"]])
            } else {
                json!([])
            }
        );
        assert_eq!(
            env.diag_records(&workspace.session_name)
                .iter()
                .filter(|record| matches!(&record.event,
                    rimz::diag::record::DiagEvent::RecoverySeatRefilled { agent_kind, agent_id }
                        if agent_kind.as_str() == "claude" && agent_id.as_str() == "parent-session"))
                .count(),
            usize::from(!failed_tab)
        );
    }
    if surface == "lane-unhooked" {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("RimZ hooks are missing for claude account `default`"),
            "{stderr}"
        );
        assert!(
            stderr.contains("; run `rimz hooks install claude`"),
            "{stderr}"
        );
        assert!(!events.iter().any(|event| matches!(event.kind(),
            rimz::store::event::EventKind::AgentLaunch(payload)
                if payload.state == AgentLaunchState::Starting)));
        assert!(
            !std::fs::read_to_string(&trace)
                .unwrap_or_default()
                .contains("action\tnew-tab")
        );
        assert!(rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None).is_empty());
        return;
    }
    let launches: Vec<_> = events
        .iter()
        .filter_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentLaunch(payload)
                if payload.state == AgentLaunchState::Starting
                    && payload.launch.profile.as_deref()
                        == Some(if resume {
                            "duo.writer"
                        } else if same_pane {
                            "preview"
                        } else {
                            "worker"
                        }) =>
            {
                Some((event, payload))
            }
            _ => None,
        })
        .collect();
    assert_eq!(launches.len(), 1);
    let wire = serde_json::to_value(launches[0].0).unwrap();
    assert_eq!(wire["source"], kind);
    assert_eq!(wire["params"]["tier"]["model"], model);
    assert_eq!(wire["params"]["tier"]["tier"], "senior");
    if unbuildable {
        assert_eq!(wire["params"]["tier"]["unbuildable"][0]["model"], "opus");
        assert!(
            wire["params"]["tier"]["unbuildable"][0]["error"]
                .as_str()
                .unwrap()
                .contains("user-only")
        );
    }
    assert_eq!(
        launches[0].1.launch.tier.as_ref().unwrap().skipped.len(),
        usize::from(moved && !unbuildable)
    );
    if all_unavailable {
        assert!(wire["params"].get("tier_passes").is_none());
        assert!(wire["params"]["tier"].get("passes").is_none());
        assert!(wire["params"]["tier"].get("skipped").is_none());
    }
    let assists = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    let fallbacks: Vec<_> = assists
        .iter()
        .filter(|record| {
            matches!(
                &record.assist,
                rimz::harness::assist_log::Assist::TierFallback { .. }
            )
        })
        .collect();
    assert_eq!(
        fallbacks.len(),
        usize::from(moved && !failed_tab) * (1 + usize::from(refilled))
    );
    if unbuildable {
        let wire = serde_json::to_value(fallbacks[0]).unwrap();
        assert_eq!(wire["unbuildable"][0]["model"], "opus");
        assert!(
            wire["unbuildable"][0]["error"]
                .as_str()
                .unwrap()
                .contains("user-only")
        );
    }
    if refilled {
        assert_eq!(assists.len(), fallbacks.len());
    }
    if lane {
        let trace = std::fs::read_to_string(&trace).unwrap();
        assert!(trace.contains("action\tnew-tab"), "{trace}");
        assert!(trace.contains("assists-before-new-tab\t0"), "{trace}");
    }
    if failed_tab {
        assert!(events.iter().any(|event| matches!(event.kind(),
            rimz::store::event::EventKind::AgentLaunch(payload)
                if payload.agent_id == launches[0].1.agent_id && payload.state == AgentLaunchState::Failed)));
    }
}

#[cfg(unix)]
#[test]
fn supervised_birth_records_warnings_but_live_runs_leave_them_untouched() {
    let env = Env::new();
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let heartbeat = rimz::wakeup::heartbeat::SidebarHeartbeat::new(
        env.workspace_id.clone(),
        rimz::ids::SidebarInstanceId::new(),
        MuxName::Zellij,
        &workspace.session_name,
        runtime.sock_dir.join("supervised-stale.sock"),
        None,
    );
    let heartbeat_path = runtime.heartbeat_dir.join("sidebar.supervised-stale.json");
    std::fs::write(
        &heartbeat_path,
        serde_json::to_vec(&heartbeat).expect("serialize heartbeat"),
    )
    .expect("write heartbeat");
    let trace_path = env.project_root.join("fresh-supervised.log");
    let _room = crate::common::room::ShimRoom::watch(&env, &trace_path);
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().expect("project config dir"))
        .expect("mkdir .rimz");
    std::fs::write(&project_config, "[accounts]\ncodex = \"default\"\n").expect("project config");
    // The room selects a Claude account whose home is gone; a Codex launch
    // judges only its own account.
    let claude_home = env.home_root.join("accounts/claude-work");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.use]\nclaude = \"work\"\n[accounts.claude.work]\nhome = \"{}\"\n",
            claude_home.display()
        ),
    )
    .expect("machine config");
    let untrusted = env
        .rimz()
        .args([
            "--mux", "zellij", "agents", "codex", "fix it", "--stay", "false",
        ])
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .bounded_output()
        .expect("refuse untrusted project accounts");
    let stderr = String::from_utf8_lossy(&untrusted.stderr);
    assert!(
        stderr.contains("account:codex") && stderr.contains("rimz trust grant account:codex"),
        "{stderr}"
    );
    assert!(
        !trace_path.exists(),
        "account refusal must not invoke the mux"
    );
    env.rimz()
        .args(["trust", "grant"])
        .bounded_output()
        .expect("trust grant");

    let output = env
        .rimz()
        .args([
            "--mux", "zellij", "agents", "codex", "fix it", "--stay", "false",
        ])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .env("RIMZ_PRESENCE_PLUGIN", presence)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", "")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .bounded_output()
        .expect("run background supervised birth");
    assert!(
        output.status.success(),
        "supervised birth failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(env.store().paths().workspace_record.clone()).expect("workspace record"),
    )
    .expect("workspace record json");
    assert!(
        record.get("pins").is_none(),
        "birth without --account pins nothing: {record}"
    );
    assert!(
        record.get("logins").is_none(),
        "birth must not freeze inherited accounts: {record}"
    );
    super::start::assert_skipped(
        &env,
        &String::from_utf8_lossy(&output.stderr),
        "accounts.claude.work",
        "rimz accounts add claude work",
    );
    assert!(
        !heartbeat_path.exists(),
        "fresh supervised birth must purge stale heartbeat"
    );
    let events = env.read_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind(), rimz::store::event::EventKind::SessionRebirth))
            .count(),
        1,
        "supervised birth records one boundary"
    );
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.kind(), rimz::store::event::EventKind::SessionDeath(_))),
        "supervised birth skips normal rebirth inspection"
    );
    let trace = std::fs::read_to_string(&trace_path).expect("read supervised trace");
    let create = trace
        .lines()
        .position(|line| line.contains("\tattach\t--create-background\t"))
        .expect("session/sidebar create");
    let presence = trace
        .lines()
        .position(|line| line.contains("\tpipe\t--plugin\t"))
        .expect("presence pipe");
    assert!(
        create < presence,
        "session/sidebar creation must precede presence:\n{trace}"
    );

    // Into the live room, a launch re-reads its accounts from the record.
    std::fs::write(env.rimz_home().join("config.toml"), "").unwrap();
    let hibernation_path = env.store().paths().hibernation.clone();
    std::fs::create_dir_all(hibernation_path.parent().expect("hibernation parent"))
        .expect("mkdir hibernation dir");
    std::fs::write(
        &hibernation_path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "entries": [{
                "kind": "claude",
                "agent_id": "sess-legacy",
                "pane_id": "zellij:9",
                "scope": "/tmp/legacy.scope",
                "provider_pid": 4242,
                "frozen_at": "2026-01-01T00:00:00Z",
                "reclaimed_bytes": 4096,
            }],
        }))
        .expect("serialize legacy hibernation"),
    )
    .expect("seed legacy hibernation");
    assert_eq!(
        rimz::store::hibernate::read_with_legacy(env.store().paths()),
        Some((Vec::new(), true)),
        "seeded legacy hibernation entry must be visible before live launch"
    );
    let live = env
        .rimz()
        .args([
            "--mux", "zellij", "agents", "codex", "fix it", "--stay", "false",
        ])
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .bounded_output()
        .expect("run background supervised launch into the live room");
    assert!(
        live.status.success(),
        "live-room launch failed:\n{}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(env.store().paths().workspace_record.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        live_record["skipped"], record["skipped"],
        "a live supervised run does not judge the room"
    );
    let live_events = env.read_events();
    let rebirth_count = live_events
        .iter()
        .filter(|event| matches!(event.kind(), rimz::store::event::EventKind::SessionRebirth))
        .count();
    assert_eq!(
        rebirth_count, 1,
        "a live supervised run must not append a second SessionRebirth: {live_events:?}"
    );
    let hibernation_after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&hibernation_path).expect("read hibernation"))
            .expect("parse hibernation");
    assert_eq!(
        rimz::store::hibernate::read_with_legacy(env.store().paths()),
        Some((Vec::new(), false)),
        "a live supervised run must release seeded legacy hibernation entries: {hibernation_after}"
    );
    let runs = rimz::harness::run::list(env.store().paths()).expect("list runs");
    assert_eq!(runs.len(), 2);
    // Each launch stamps its run with the leader's launch id, which names that launch's row.
    let rows = env.store().audit_rows().expect("audit rows");
    for run in &runs {
        let launch = run
            .launch_id
            .as_ref()
            .expect("a fresh launch stamps its run");
        assert!(
            rows.iter()
                .any(|row| row.launch_id.as_ref() == Some(launch) && row.name == run.agent_name),
            "{launch:?} names no row of {:?}: {rows:#?}",
            run.agent_name
        );
    }
}

#[cfg(unix)]
#[test]
fn subagent_launch_from_foreign_cwd_uses_parent_checkout() {
    assert_subagent_launch_uses_parent_checkout(false, false);
}

#[cfg(unix)]
#[test]
fn subagent_fanout_from_foreign_cwd_uses_parent_checkout() {
    assert_subagent_launch_uses_parent_checkout(true, false);
}

#[cfg(unix)]
#[test]
fn subagent_launch_preserves_parent_root_subdirectory() {
    assert_subagent_launch_uses_parent_checkout(false, true);
}

#[cfg(unix)]
fn assert_subagent_launch_uses_parent_checkout(fanout: bool, repo_subdir: bool) {
    assert_subagent_checkout(fanout, repo_subdir, None);
}

#[cfg(unix)]
#[test]
fn subagent_explicit_cwd_keeps_room_and_parent() {
    assert_subagent_checkout(false, false, Some("."));
    assert_subagent_checkout(false, false, Some("absolute"));
}

#[cfg(unix)]
#[test]
fn subagent_missing_cwd_refuses_before_launch() {
    assert_subagent_checkout(false, false, Some("missing"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_preserves_root_lane_and_recreates_on_restart() {
    assert_subagent_checkout_case(false, false, None, None, Some("root"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_revoked_grant_restart_names_machine_grant() {
    assert_subagent_checkout_case(false, false, None, None, Some("revoked"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_preserves_named_lane() {
    assert_subagent_checkout_case(false, false, None, None, Some("named"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_grants_undecided_account() {
    assert_subagent_checkout_case(false, false, None, None, Some("grant"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_grant_stands_when_a_later_preflight_refuses() {
    assert_subagent_checkout_case(false, false, None, None, Some("refused"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_malformed_trust_falls_back_without_writing() {
    assert_subagent_checkout_case(false, false, None, None, Some("malformed"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_restricted_account_falls_back_without_writing() {
    assert_subagent_checkout_case(false, false, None, None, Some("restricted"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_concurrent_fresh_launches_share_the_grant() {
    assert_subagent_checkout_case(false, false, None, None, Some("concurrent"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_explicit_cwd_wins_silently() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("override"));
}

#[test]
fn subagent_added_directory_is_canonical_deduplicated_and_replayed_on_restart() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("added"));
}

#[test]
fn subagent_saved_untrusted_added_directory_refuses_without_writing() {
    for case in ["restricted-added", "restricted-added-worktree"] {
        assert_subagent_checkout_case(false, false, Some("absolute"), None, Some(case));
    }
}

#[test]
fn subagent_unsupported_added_directory_warns_and_launches() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("unsupported"));
}

#[test]
fn subagent_undecided_cwd_falls_back_without_trusting_the_target() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("fallback"));
}

#[test]
fn subagent_codex_fallback_honors_workspace_and_read_only_permissions() {
    for case in ["fallback-codex", "fallback-readonly"] {
        assert_subagent_checkout_case(false, false, Some("absolute"), None, Some(case));
    }
}

#[test]
fn subagent_fanout_undecided_cwd_uses_each_childs_empty_directory() {
    assert_subagent_checkout_case(true, false, Some("absolute"), None, Some("fallback"));
}

#[test]
fn subagent_fallback_quotes_the_reusable_command() {
    assert_subagent_checkout_case(
        false,
        false,
        Some("absolute"),
        None,
        Some("fallback-quoted"),
    );
}

#[test]
fn subagent_fallback_reusable_command_preserves_agent_override() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("fallback-agent"));
}

#[test]
fn subagent_fanout_fallback_reusable_command_preserves_agent_override() {
    assert_subagent_checkout_case(true, false, Some("absolute"), None, Some("fallback-agent"));
}

#[test]
fn subagent_budget_refused_fallback_records_no_assist() {
    assert_subagent_checkout_case(
        false,
        false,
        Some("absolute"),
        None,
        Some("fallback-budget"),
    );
}

#[test]
fn subagent_unusable_fallback_refuses_with_both_causes_without_writing() {
    assert_subagent_checkout_case(
        false,
        false,
        Some("absolute"),
        None,
        Some("fallback-restricted"),
    );
}

#[test]
fn subagent_saved_untrusted_cwd_still_refuses() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("restricted-cwd"));
}

#[test]
fn subagent_explicit_empty_directory_displaces_cwd_and_preserves_its_lane() {
    assert_subagent_checkout_case(false, false, Some("absolute"), None, Some("explicit"));
}

#[test]
fn subagent_fanout_can_require_an_empty_directory() {
    assert_subagent_checkout_case(true, false, Some("absolute"), None, Some("explicit"));
}

#[test]
fn subagent_explicit_empty_directory_requires_usable_root() {
    assert_subagent_checkout_case(
        false,
        false,
        Some("absolute"),
        None,
        Some("explicit-restricted"),
    );
}

#[test]
fn subagent_saved_untrusted_displaced_checkout_refuses() {
    assert_subagent_checkout_case(
        false,
        false,
        Some("absolute"),
        None,
        Some("restricted-checkout"),
    );
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_accepts_empty_codex_stubs() {
    assert_subagent_checkout_case(false, false, None, None, Some("stubs"));
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_dirty_root_refuses_even_without_grant() {
    assert_subagent_checkout_case(false, false, None, None, Some("dirty"));
}

#[test]
fn agent_launch_root_mismatch_refuses_without_creating_room() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other-room");
    std::fs::create_dir(&other).unwrap();
    let rooms = env.store().paths().root.parent().unwrap().to_path_buf();
    let before = std::fs::read_dir(&rooms).unwrap().count();
    for command in ["agents", "subagents"] {
        let output = env
            .rimz()
            .arg("--root")
            .arg(&other)
            .args([command, "codex", "hello"])
            .envs(rimz::workspace::pin_env(
                &env.workspace_id,
                &env.project_root,
            ))
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_NAME, "parent")
            .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("but the caller `@parent` lives in room"),
            "{command}: {stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "pass `--cwd {}` to run it there.",
                other.display()
            )),
            "{stderr}"
        );
        assert_eq!(std::fs::read_dir(&rooms).unwrap().count(), before);
        assert!(
            rimz::harness::run::list(env.store().paths())
                .unwrap()
                .is_empty()
        );
    }
}

#[cfg(unix)]
fn assert_subagent_checkout(fanout: bool, repo_subdir: bool, cwd: Option<&str>) {
    assert_subagent_checkout_with_login(fanout, repo_subdir, cwd, None);
}

#[cfg(unix)]
#[test]
fn subagent_inherits_its_parents_account_after_the_room_switches() {
    for (parent_kind, parent_login, child_login) in [
        ("codex", Some("work"), Some("work")),
        ("codex", None, None),
        ("claude", Some("work"), Some("spare")),
    ] {
        assert_subagent_checkout_with_login(
            false,
            false,
            None,
            Some(ParentLogin {
                parent_kind,
                parent_login,
                child_login,
            }),
        );
    }
}

/// A room switched to codex `spare` after a parent launched, and the account
/// its codex child must land on.
#[cfg(unix)]
struct ParentLogin {
    parent_kind: &'static str,
    parent_login: Option<&'static str>,
    child_login: Option<&'static str>,
}

#[cfg(unix)]
fn assert_subagent_checkout_with_login(
    fanout: bool,
    repo_subdir: bool,
    cwd: Option<&str>,
    switch: Option<ParentLogin>,
) {
    assert_subagent_checkout_case(fanout, repo_subdir, cwd, switch, None);
}

#[cfg(unix)]
fn assert_subagent_checkout_case(
    fanout: bool,
    repo_subdir: bool,
    cwd: Option<&str>,
    switch: Option<ParentLogin>,
    empty: Option<&str>,
) {
    let env = Env::new();
    let fallback = empty.is_some_and(|case| case.starts_with("fallback"));
    let agent = (empty == Some("fallback-agent")).then_some("codex");
    let restricted_added = empty.is_some_and(|case| case.starts_with("restricted-added"));
    let checkout = if matches!(empty, Some("root" | "revoked" | "stubs")) {
        env.project_root.clone()
    } else if repo_subdir {
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .arg(&env.home_root)
            .output()
            .expect("init monorepo");
        assert!(git.status.success());
        env.project_root.clone()
    } else {
        env.home_root.join("parent-checkout")
    };
    let foreign = env.home_root.join(if empty == Some("fallback-quoted") {
        "foreign ' $HOME"
    } else {
        "foreign-briefs"
    });
    std::fs::create_dir_all(&checkout).expect("mkdir parent checkout");
    let main_repo = if empty == Some("restricted-added-worktree") {
        if crate::common::git::git_missing() {
            return;
        }
        let main = env.home_root.join("main-checkout");
        std::fs::create_dir(&main).unwrap();
        crate::common::git::init_repo(&main);
        crate::common::git::git(
            &main,
            &["worktree", "add", "-b", "child", checkout.to_str().unwrap()],
        );
        Some(main)
    } else {
        None
    };
    std::fs::create_dir(&foreign).expect("mkdir foreign cwd");
    if matches!(
        empty,
        Some("fallback-codex" | "fallback-readonly" | "fallback-restricted" | "fallback-agent")
    ) {
        crate::common::git::init_repo(&foreign);
    }
    let mut prompt =
        "Read this brief from the foreign cwd, but work in the parent checkout.\n".repeat(1500);
    prompt.truncate(93 * 1024 - 1);
    prompt.push('.');
    std::fs::write(foreign.join("brief.md"), &prompt).expect("write relative prompt file");
    std::fs::write(checkout.join("brief.md"), "wrong checkout brief")
        .expect("write decoy prompt file");
    std::fs::write(
        foreign.join("tasks.json"),
        r#"[{"profile":"codex","prompt_file":"brief.md"},{"profile":"codex","prompt_file":"brief.md"}]"#,
    )
    .expect("write fanout tasks");
    env.install_agent_hooks("codex");
    let kind = match empty {
        Some("unsupported") => {
            env.install_agent_hooks("amp");
            "amp"
        }
        // Missing hooks make the supervised preflight refuse after the grant.
        Some("refused") => "claude",
        Some(
            "grant" | "malformed" | "concurrent" | "dirty" | "revoked" | "added" | "explicit"
            | "fallback" | "fallback-quoted" | "fallback-budget",
        ) => {
            env.install_agent_hooks("claude");
            "claude"
        }
        _ => "codex",
    };
    if empty.is_some() {
        let profile_kind = if agent.is_some() { "claude" } else { kind };
        if let Some(agent) = agent {
            crate::common::write_kind_base(&env, agent);
        }
        crate::common::write_definition(
            &env,
            "subagents",
            "researcher",
            &if empty == Some("unsupported") {
                format!("description: Research\nharness: {kind}")
            } else {
                format!(
                    "description: Research\nharness: {profile_kind}\ntools: [Read]\n\
                     allowed-tools: [Read]\ntimeout: 10m\nempty-dir: {}",
                    !fallback
                        && !matches!(
                            empty,
                            Some("explicit" | "explicit-restricted" | "restricted-checkout")
                        )
                )
            },
            "",
        );
        std::fs::write(
            env.rimz_home().join("config.toml"),
            if empty == Some("fallback-budget") {
                "[agents]\nisolation = 'host'\n[harness]\nbudget = '0/day'\n"
            } else {
                "[agents]\nisolation = 'host'\n"
            },
        )
        .unwrap();
    }
    let empty_root = env.store().paths().empty_dir_root();
    if empty == Some("dirty") {
        std::fs::create_dir_all(&empty_root).unwrap();
        std::fs::write(empty_root.join("CLAUDE.md"), "must not load").unwrap();
    }
    if empty == Some("stubs") {
        for parent in [&empty_root, &env.store().paths().empty_room_dir()] {
            for name in [".agents", ".aws", ".codex", ".git"] {
                std::fs::create_dir_all(parent.join(name)).unwrap();
            }
        }
    }
    trust_codex_preflight_hooks(&env);
    if matches!(
        empty,
        Some("fallback-codex" | "fallback-readonly" | "fallback-agent")
    ) {
        let path = env.agent_config_path("codex");
        let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        config.insert(
            "default_permissions".into(),
            if empty == Some("fallback-readonly") {
                ":read-only"
            } else {
                ":workspace"
            }
            .into(),
        );
        std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
    }
    trust_codex_project(
        &env,
        if cwd.is_some() && !fallback {
            &foreign
        } else {
            &checkout
        },
    );
    if matches!(empty, Some("added" | "explicit")) {
        crate::common::trust_claude_project(&env, &foreign);
    }
    if matches!(empty, Some("grant" | "concurrent" | "refused")) {
        crate::common::trust_claude_project(&env, &checkout);
    }
    let unchanged = match empty {
        Some("malformed") => {
            let path = env.home_root.join(".claude.json");
            std::fs::write(&path, "{ malformed").unwrap();
            Some(path)
        }
        Some(
            "restricted"
            | "restricted-added"
            | "restricted-added-worktree"
            | "explicit-restricted"
            | "restricted-checkout"
            | "restricted-cwd"
            | "fallback-restricted",
        ) => {
            let path = env.agent_config_path("codex");
            let mut table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            table["projects"].as_table_mut().unwrap().insert(
                if matches!(empty, Some("restricted-checkout" | "restricted-cwd")) {
                    foreign.display().to_string()
                } else if restricted_added {
                    main_repo
                        .as_ref()
                        .unwrap_or(&checkout)
                        .display()
                        .to_string()
                } else {
                    empty_root.display().to_string()
                },
                toml::Value::Table(toml::Table::from_iter([(
                    "trust_level".into(),
                    "untrusted".into(),
                )])),
            );
            std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
            Some(path)
        }
        _ => None,
    }
    .map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    });
    if switch.is_some() {
        for name in ["work", "spare"] {
            let home = env.home_root.join(name);
            let output = env
                .rimz()
                .args(["accounts", "add", "codex", name, "--home"])
                .arg(&home)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let config = env.agent_config_path("codex");
            let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
            let state = table["hooks"]["state"].as_table_mut().unwrap();
            let prefix = format!("{}:", config.display());
            let named: Vec<_> = state
                .iter()
                .filter_map(|(key, value)| {
                    key.strip_prefix(&prefix).map(|event| {
                        (
                            format!("{}:{event}", home.join("config.toml").display()),
                            value.clone(),
                        )
                    })
                })
                .collect();
            state.extend(named);
            std::fs::write(config, toml::to_string(&table).unwrap()).unwrap();
        }
    }
    let agent_bin = write_failing_agent_shim(&env, kind, 1);
    if empty == Some("revoked") {
        let output = env
            .rimz()
            .args(["trust", "grant", "--empty-dir", "--harness", "claude"])
            .env("PATH", path_with_front(&agent_bin))
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = rimz::WorkspaceResolver::resolve_under(
        &env.project_root,
        repo_subdir.then(|| env.project_root.clone()),
        &env.rimz_home(),
    )
    .expect("workspace");
    let store = env.store();
    store
        .record_workspace(&workspace)
        .expect("record pinned room");
    let parent_kind = AgentKind::new_unchecked(
        switch
            .as_ref()
            .map_or("claude", |switch| switch.parent_kind),
    );
    if switch.is_some() {
        store
            .switch_room_login(
                &workspace,
                &AgentKind::new_unchecked("codex"),
                &"spare".parse().unwrap(),
            )
            .unwrap();
    }
    let parent_id = AgentSessionId::from("parent-session");
    let parent_launch_id = AgentSessionId::from("parent-launch");
    let (automation, inherited) = if fanout {
        (
            json!({"by": "workflow", "workflow": "land", "step": "triage"}),
            json!({"by": "workflow", "workflow": "land", "step": "triage", "tier": "doorway"}),
        )
    } else {
        (serde_json::Value::Null, serde_json::Value::Null)
    };
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &parent_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: parent_id.clone(),
                launch_id: Some(parent_launch_id.clone()),
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    login: switch
                        .as_ref()
                        .and_then(|switch| switch.parent_login)
                        .map(|name| name.parse().unwrap()),
                    ..serde_json::from_value(json!({"automation": automation})).unwrap()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed parent checkout");
    let trace_path = env.project_root.join("subagent-checkout.log");
    seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_value(json!([
            {"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},
            {"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}
        ]))
        .expect("parent pane topology"),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let override_model = agent.map(|name| {
        if name == "claude" {
            "sonnet"
        } else {
            "gpt-5.4"
        }
    });
    let mut command = env.rimz();
    command.args(["--mux", "zellij", "subagents"]);
    if fanout {
        if empty == Some("explicit") || fallback {
            std::fs::write(
                foreign.join("tasks.json"),
                serde_json::to_vec(&json!([
                    {"profile":"researcher", "harness":agent, "model":override_model,
                     "prompt_file":"brief.md", "cwd":foreign,
                     "add_dirs":if fallback { vec![] } else { vec![foreign.clone()] },
                     "empty_dir":!fallback},
                    {"profile":"researcher", "harness":agent, "model":override_model,
                     "prompt_file":"brief.md", "cwd":foreign,
                     "add_dirs":if fallback { vec![] } else { vec![foreign.clone()] },
                     "empty_dir":!fallback}
                ]))
                .unwrap(),
            )
            .unwrap();
        }
        command.args(["fanout", "tasks.json"]);
    } else {
        command.args([
            if empty.is_some() {
                "researcher"
            } else {
                "codex"
            },
            "--prompt-file",
            "brief.md",
        ]);
        if let Some(agent) = agent {
            command.args(["--harness", agent, "--model", override_model.unwrap()]);
        }
    }
    if let Some(cwd) = cwd.filter(|_| !fanout) {
        command.arg("--cwd").arg(if cwd == "absolute" {
            foreign.as_os_str()
        } else {
            std::ffi::OsStr::new(cwd)
        });
    }
    if restricted_added || matches!(empty, Some("added" | "unsupported")) {
        command
            .arg("--add-dir")
            .arg(&checkout)
            .args(["--add-dir", "../parent-checkout"]);
    }
    if !fanout
        && matches!(
            empty,
            Some("explicit" | "explicit-restricted" | "restricted-checkout")
        )
    {
        command.arg("--empty-dir");
        if empty == Some("explicit") {
            command.arg("--add-dir").arg(&foreign);
        }
    }
    command
        .current_dir(&foreign)
        .envs(rimz::workspace::pin_env(
            &env.workspace_id,
            &env.project_root,
        ))
        .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
        .env(
            rimz::harness::launch::ENV_AGENT_ID,
            parent_launch_id.as_str(),
        )
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .env("RIMZ_PRESENCE_PLUGIN", presence)
        .env("ZELLIJ_PANE_ID", "2")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        );
    // Each of these refuses before opening a child pane.
    let refuses_before_pane = cwd == Some("missing")
        || matches!(
            empty,
            Some(
                "dirty"
                    | "malformed"
                    | "refused"
                    | "restricted-added"
                    | "restricted-added-worktree"
                    | "explicit-restricted"
                    | "restricted-checkout"
                    | "restricted-cwd"
                    | "fallback-restricted"
                    | "fallback-budget"
            )
        );
    let binder = (!refuses_before_pane)
        .then(|| bind_child_panes(&store, &trace_path, &workspace.session_name));
    let (output, second_output) = if empty == Some("concurrent") {
        std::thread::scope(|scope| {
            let mut second = env.rimz();
            second.args(command.get_args()).current_dir(&foreign).envs(
                command
                    .get_envs()
                    .filter_map(|(key, value)| value.map(|value| (key, value))),
            );
            let second = scope.spawn(move || second.bounded_output());
            let output = command.bounded_output();
            let second_output = second.join().unwrap().unwrap();
            (output.unwrap(), Some(second_output))
        })
    } else {
        (command.bounded_output().unwrap(), None)
    };
    if let Some((path, bytes)) = &unchanged {
        assert_eq!(std::fs::read(path).unwrap(), *bytes);
    }
    if empty == Some("fallback-budget") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(125), "{stderr}");
        assert!(
            stderr.contains("has no Claude folder-trust decision; started as"),
            "{stderr}"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
        assert!(!trace.contains("\taction\tnew-tab\t"), "{trace}");
        assert!(!trace.contains("\taction\tnew-pane\t"), "{trace}");
        let assists = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        assert_eq!(
            assists
                .iter()
                .filter(|record| matches!(
                    record.assist,
                    rimz::harness::assist_log::Assist::UntrustedCwdFallback { .. }
                ))
                .count(),
            0,
            "a refused launch must not count as a fallback: {assists:?}"
        );
        let stats = env
            .rimz()
            .args(["stats", "--assists", "--json"])
            .bounded_output()
            .unwrap();
        assert!(stats.status.success());
        let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
        assert_eq!(stats["rollup"]["untrusted_cwd_fallbacks"], 0);
        return;
    }
    if restricted_added || matches!(empty, Some("restricted-checkout" | "restricted-cwd")) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains("is saved untrusted"),
            "{stderr}"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        assert!(!trace_path.exists());
        return;
    }
    if empty == Some("explicit-restricted") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success()
                && stderr.contains("empty-dir ignored:")
                && stderr.contains("saved the empty folder as untrusted"),
            "{stderr}"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        assert!(!trace_path.exists());
        return;
    }
    if empty == Some("fallback-restricted") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success()
                && stderr.contains("rimz trust grant --harness codex")
                && stderr.contains("empty-dir ignored:")
                && stderr.contains("saved the empty folder as untrusted"),
            "{stderr}"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        assert!(!trace_path.exists());
        return;
    }
    if empty == Some("malformed") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("empty-dir ignored:")
                && stderr.contains("cannot write its folder trust")
                && stderr.contains("claude (default)")
                && stderr.contains("rimz doctor"),
            "{stderr}"
        );
        assert!(
            !output.status.success(),
            "the fallback project also has unreadable trust"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        return;
    }
    if empty == Some("dirty") {
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&empty_root.join("CLAUDE.md").display().to_string()),
            "{stderr}"
        );
        assert!(stderr.contains("remove it"), "{stderr}");
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        return;
    }
    if cwd == Some("missing") {
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("create it first"));
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
        assert!(!trace_path.exists());
        assert!(!foreign.join("missing").exists());
        return;
    }
    if empty == Some("refused") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(
                "`rimz agents -p` requires claude hooks so the supervised turn can report \
                 completion; run `rimz hooks install claude`"
            ),
            "{stderr}"
        );
        assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
    } else {
        assert!(
            output.status.success(),
            "subagent launch failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    drop(binder);
    if empty == Some("unsupported") {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("amp has no added-directory permission channel; --add-dir is ignored"),
            "{stderr}"
        );
        return;
    }
    if empty.is_some() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.contains("empty-dir ignored"),
            empty == Some("restricted"),
            "{stderr}"
        );
        if empty == Some("restricted") {
            assert!(
                stderr.contains("codex (default)")
                    && stderr.contains("saved the empty folder as untrusted")
                    && stderr.contains("rimz doctor"),
                "{stderr}"
            );
        }
    }
    if matches!(empty, Some("grant" | "concurrent" | "refused")) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if matches!(empty, Some("grant" | "refused")) {
            assert!(
                stderr.contains("trusted the empty folder") && stderr.contains("claude (default)"),
                "{stderr}"
            );
        }
        let config = env.home_root.join(".claude.json");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        for key in [&empty_root, &checkout] {
            assert_eq!(
                value["projects"][key.to_str().unwrap()]["hasTrustDialogAccepted"],
                true
            );
        }
        let grants = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
            .into_iter()
            .map(|record| serde_json::to_value(record).unwrap())
            .filter(|record| record["assist"] == "empty_dir_grant")
            .collect::<Vec<_>>();
        assert!(
            (1..=if second_output.is_some() { 2 } else { 1 }).contains(&grants.len()),
            "{grants:?}"
        );
        for grant in grants {
            assert_eq!(grant["login"], "claude@default");
            assert_eq!(grant["profile"], "researcher");
            assert_eq!(grant["key"], empty_root.to_str().unwrap());
            assert_eq!(grant["path"], config.to_str().unwrap());
        }
        if empty == Some("grant") {
            let stats = env
                .rimz()
                .args(["stats", "--assists", "--json"])
                .env("PATH", path_with_front(&agent_bin))
                .bounded_output()
                .unwrap();
            assert!(stats.status.success(), "{stats:?}");
            let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
            assert_eq!(stats["rollup"]["empty_dir_grants"], 1);
            let doctor = env
                .rimz()
                .args(["doctor", "--json"])
                .env("PATH", path_with_front(&agent_bin))
                .bounded_output()
                .unwrap();
            let doctor: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
            assert_eq!(doctor["empty_dir"]["rows"], json!([]));
        }
    }
    if empty == Some("refused") {
        return;
    }
    if let Some(second) = &second_output {
        let stderr = String::from_utf8_lossy(&second.stderr);
        assert!(second.status.success(), "second launch: {stderr}");
        assert!(!stderr.contains("empty-dir ignored"), "{stderr}");
    }
    let expected_count = if fanout || second_output.is_some() {
        2
    } else {
        1
    };
    let records = rimz::harness::run::list(store.paths()).expect("list child runs");
    assert_eq!(records.len(), expected_count);
    // `researcher` sets `timeout: 10m`, which drops the default 10m warning; a bare kind takes
    // the `[agents.subagents]` defaults.
    let (timeout, warn) = if empty.is_some() {
        (Duration::from_secs(600), vec![Duration::from_secs(300)])
    } else {
        (
            Duration::from_secs(1800),
            vec![Duration::from_secs(600), Duration::from_secs(300)],
        )
    };
    for record in &records {
        assert_eq!(
            (
                record.timeout,
                &record.warn,
                record.grace,
                record.deadline_at
            ),
            (
                Some(timeout),
                &warn,
                Some(Duration::from_secs(300)),
                record.started_at.checked_add(timeout).ok(),
            ),
            "{record:?}"
        );
    }
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("child launch history")
        .agents;
    if second_output.is_some() {
        for record in records {
            assert_eq!(
                record.worktree_path.parent(),
                Some(store.paths().empty_room_dir().as_path())
            );
            assert!(record.worktree_path.is_dir());
        }
        return;
    }
    assert_eq!(
        agents
            .iter()
            .find(|agent| agent.name.as_deref() == Some("parent"))
            .unwrap()
            .worktree_path
            .as_deref(),
        checkout.to_str()
    );
    let lane_path = if cwd.is_some() { foreign } else { checkout };
    let applied = fallback
        || matches!(
            empty,
            Some("root" | "named" | "revoked" | "grant" | "stubs" | "explicit")
        );
    let checkout = if applied {
        let child = agents
            .iter()
            .find(|agent| agent.name == records[0].agent_name)
            .unwrap();
        let path = std::path::PathBuf::from(child.worktree_path.as_deref().unwrap());
        assert_eq!(child.checkout.as_deref(), lane_path.to_str());
        assert_eq!(
            path.parent(),
            Some(store.paths().empty_room_dir().as_path())
        );
        assert_eq!(
            child.root_lane,
            matches!(empty, Some("root" | "revoked" | "stubs"))
        );
        // The child keeps the lane of its checkout, the project root's or a
        // foreign directory's, and neither carries a name or pins a channel.
        let lane = child.lane.as_ref().unwrap();
        assert_eq!(Some(lane.path()), lane_path.to_str());
        assert_eq!(lane.name(), None);
        assert_eq!(child.channel.as_deref(), None);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        path
    } else {
        lane_path.clone()
    };
    for record in &records {
        assert!(record.subagent);
        assert_eq!(record.workspace_id, env.workspace_id);
        if applied {
            assert_eq!(
                record.worktree_path.parent(),
                Some(store.paths().empty_room_dir().as_path())
            );
        } else {
            assert_eq!(record.worktree_path, checkout);
        }
        assert_eq!(record.prompt, prompt);
        let child = agents
            .iter()
            .find(|agent| agent.name == record.agent_name)
            .expect("child launch card");
        assert_eq!(
            serde_json::to_value(child).unwrap()["automation"],
            inherited
        );
        assert_eq!(
            child.worktree_path.as_deref(),
            record.worktree_path.to_str()
        );
        if applied {
            assert_eq!(child.checkout.as_deref(), lane_path.to_str());
        }
        if cwd.is_some() && !applied {
            assert_eq!(
                child.lane_name().map(String::from).as_deref(),
                checkout.file_name().and_then(|name| name.to_str())
            );
        }
        assert_eq!(child.parent_agent_id.as_ref(), Some(&parent_launch_id));
        if fallback || matches!(empty, Some("added" | "explicit")) {
            let value = serde_json::to_value(child).unwrap();
            let target = if empty == Some("added") {
                env.home_root.join("parent-checkout")
            } else {
                lane_path.clone()
            };
            assert_eq!(value["add_dirs"], json!([target]));
            assert_eq!(
                value["untrusted_checkout"].as_bool().unwrap_or(false),
                fallback
            );
        }
        if fallback {
            let address = format!(
                "@{}#{}",
                child.name.as_deref().unwrap(),
                child.lane_name().map(String::from).unwrap()
            );
            let mut inspect = env.rimz();
            inspect.args(["agents", "show", &address, "--json"]).envs(
                command
                    .get_envs()
                    .filter_map(|(key, value)| value.map(|value| (key, value))),
            );
            let shown = inspect.bounded_output().unwrap();
            assert!(
                shown.status.success(),
                "{}",
                String::from_utf8_lossy(&shown.stderr)
            );
            let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
            assert_eq!(shown["agent"]["checkout"], json!(lane_path));
            assert_eq!(shown["agent"]["add_dirs"], json!([lane_path]));
            assert_eq!(shown["agent"]["untrusted_checkout"], true);
            let explain = env
                .rimz()
                .args(["agents", "explain", &address, "--json"])
                .envs(
                    command
                        .get_envs()
                        .filter_map(|(key, value)| value.map(|value| (key, value))),
                )
                .bounded_output()
                .unwrap();
            assert!(
                explain.status.success(),
                "{}",
                String::from_utf8_lossy(&explain.stderr)
            );
            let explain: serde_json::Value = serde_json::from_slice(&explain.stdout).unwrap();
            assert!(
                explain["prompt"]["reminder"]
                    .as_str()
                    .unwrap()
                    .contains("- target:")
            );
            let argv = explain["provider_argv"].as_array().unwrap();
            if kind == "claude" {
                assert!(!argv.iter().any(|word| word == "--add-dir"));
                let settings: serde_json::Value = serde_json::from_str(
                    argv.windows(2)
                        .find(|pair| pair[0] == "--settings")
                        .unwrap()[1]
                        .as_str()
                        .unwrap(),
                )
                .unwrap();
                assert!(
                    settings["permissions"]["additionalDirectories"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(lane_path))
                );
                let config: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(env.home_root.join(".claude.json")).unwrap(),
                )
                .unwrap();
                assert!(config["projects"][lane_path.to_str().unwrap()].is_null());
            } else {
                assert_eq!(
                    argv.windows(2)
                        .any(|pair| pair[0] == "--add-dir" && pair[1] == json!(lane_path)),
                    empty != Some("fallback-readonly")
                );
                let config: toml::Table = std::fs::read_to_string(env.agent_config_path("codex"))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(
                    !config["projects"]
                        .as_table()
                        .unwrap()
                        .contains_key(lane_path.to_str().unwrap())
                );
            }
        }
        assert_eq!(
            child.login.as_ref().map(|name| name.as_str()),
            switch.as_ref().and_then(|switch| switch.child_login),
            "child of a {parent_kind} parent"
        );
    }
    let trace = std::fs::read_to_string(&trace_path).expect("read child pane trace");
    let panes = trace
        .lines()
        .filter(|line| line.contains("\tnew-pane\t") && line.contains("\t--cwd\t"))
        .collect::<Vec<_>>();
    assert_eq!(panes.len(), expected_count, "child pane launches: {trace}");
    for pane in panes {
        if cwd.is_some() && !applied {
            assert!(
                pane.contains(&format!("RIMZ_WORKTREE_PATH={}", checkout.display())),
                "{pane}"
            );
        }
        let args = pane.split('\t').collect::<Vec<_>>();
        let cwd = args.windows(2).find(|args| args[0] == "--cwd");
        assert!(
            records
                .iter()
                .any(|record| cwd.map(|args| args[1]) == record.worktree_path.to_str()),
            "{pane}"
        );
        let payload = args
            .windows(2)
            .find(|args| args[0] == "--request-file")
            .expect("exec request")[1];
        assert!(
            payload.len() < 4096,
            "large brief must stay out of mux argv"
        );
        let visible_worktree = args
            .windows(2)
            .find(|args| args[0] == "--worktree-path")
            .map(|args| std::path::Path::new(args[1]));
        let payload = std::fs::read_to_string(payload).expect("exec request contents");
        let decoded = rimz::harness::launch::decode_exec_request(kind, visible_worktree, &payload)
            .expect("child prompt artifact");
        assert!(
            matches!(decoded.action, rimz::harness::launch::ExecAction::Launch { prompt: Some(ref actual), .. } if actual == &prompt)
        );
    }
    if (cwd.is_some() || applied) && !fanout {
        let record = &records[0];
        let child = agents
            .iter()
            .find(|agent| agent.name == record.agent_name)
            .unwrap();
        assert_eq!(
            child.pane.as_ref().map(|pane| &pane.pane_id),
            Some(&PaneId::from_parts(MuxName::Zellij, "terminal_3"))
        );
        if applied {
            assert!(
                trace.contains(&format!("RIMZ_WORKTREE_PATH={}", lane_path.display())),
                "{trace}"
            );
            let resolved = env
                .rimz()
                .args(["--mux", "zellij", "agents", "show", "@parent", "--json"])
                .current_dir(&checkout)
                .envs(
                    command
                        .get_envs()
                        .filter_map(|(key, value)| value.map(|value| (key, value))),
                )
                .envs(rimz::room::pane_identity_env(
                    &workspace,
                    &lane_path,
                    child.lane_name().map(String::from).as_deref(),
                ))
                .env(rimz::harness::launch::ENV_AGENT_KIND, kind)
                .env(
                    rimz::harness::launch::ENV_AGENT_ID,
                    child.launch_id.as_ref().unwrap().as_str(),
                )
                .bounded_output()
                .unwrap();
            assert!(
                resolved.status.success(),
                "{}",
                String::from_utf8_lossy(&resolved.stderr)
            );
            assert!(String::from_utf8_lossy(&resolved.stdout).contains("parent"));
            std::fs::remove_dir_all(&checkout).unwrap();
        }
        let address = format!(
            "@{}{}",
            child.name.as_deref().unwrap(),
            child
                .lane_name()
                .map(String::from)
                .map(|channel| format!("#{channel}"))
                .unwrap_or_default()
        );
        if empty == Some("revoked") {
            let config = env.home_root.join(".claude.json");
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            value["projects"]
                .as_object_mut()
                .unwrap()
                .remove(empty_root.to_str().unwrap());
            std::fs::write(config, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let output = env.rimz()
            .args(["--mux", "zellij", "agents", "restart", &address])
            .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
            .envs(command.get_envs().filter_map(|(key, value)| value.map(|value| (key, value))))
            // The child's pane runs its provider, which the restart's lookup reads as the
            // evidence that hosts a lazily registering child there.
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", format!(r#"[{{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"}},{{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}},{{"id":3,"is_plugin":false,"tab_id":1,"title":"codex","pane_command":"{}"}}]"#, child.kind))
            .bounded_output().unwrap();
        if empty == Some("revoked") {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("run `rimz trust grant --empty-dir`\n"),
                "{stderr}"
            );
            assert!(
                !stderr.contains("rimz trust grant --harness claude"),
                "{stderr}"
            );
            assert!(!stderr.contains(" in `/"), "{stderr}");
        }
        assert!(
            output.status.success(),
            "restart: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(checkout.is_dir(), "restart must recreate the recorded cwd");
        let trace = std::fs::read_to_string(&trace_path).unwrap();
        let reopened = trace
            .lines()
            .rev()
            .find(|line| line.contains("\tnew-pane\t"))
            .unwrap();
        assert!(
            reopened.contains(&format!("\t--cwd\t{}\t", checkout.display())),
            "{reopened}"
        );
        let mut room = env.rimz();
        room.envs(
            command
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        let decoded = crate::common::replacement_exec_request(&env, room, &trace_path);
        if fallback || matches!(empty, Some("added" | "explicit")) {
            let value = serde_json::to_value(&decoded.identity.params).unwrap();
            let target = if empty == Some("added") {
                env.home_root.join("parent-checkout")
            } else {
                lane_path.clone()
            };
            assert_eq!(value["add_dirs"], json!([target]));
            assert_eq!(
                value["untrusted_checkout"].as_bool().unwrap_or(false),
                fallback
            );
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            (
                decoded.subagent,
                decoded.run_id,
                empty.and(decoded.allowed_tools),
                stderr.contains("launching as bare"),
            ),
            (
                true,
                None,
                empty.map(|_| vec!["Read".parse().unwrap()]),
                false,
            ),
            "restart: {stderr}"
        );
    }
    if fallback {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let provider = if kind == "claude" { "Claude" } else { "Codex" };
        let target = if empty == Some("fallback-quoted") {
            shlex::try_join([lane_path.to_str().unwrap()]).unwrap()
        } else {
            "~/foreign-briefs".to_owned()
        };
        assert!(
            stderr.contains(&format!(
                "warning: {target} has no {provider} folder-trust decision; started as\n"
            )),
            "{stderr}"
        );
        let override_arg = agent.map_or(String::new(), |agent| {
            format!(" --harness {agent} --model {}", override_model.unwrap())
        });
        let equivalent = format!(
            "rimz subagents researcher{override_arg} --cwd {target} --empty-dir --add-dir {target} \"<brief>\""
        );
        assert!(
            stderr.contains(&format!("  {equivalent}\n  (in an empty directory, ")),
            "{stderr}"
        );
        assert!(!stderr.contains('—'));
        let assists = || {
            rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
                .into_iter()
                .map(|record| serde_json::to_value(record).unwrap())
                .filter(|record| record["assist"] == "untrusted_cwd_fallback")
                .collect::<Vec<_>>()
        };
        assert_eq!(assists().len(), expected_count);
        let stats = env
            .rimz()
            .args(["stats", "--assists", "--json"])
            .bounded_output()
            .unwrap();
        assert!(stats.status.success());
        let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
        assert_eq!(stats["rollup"]["untrusted_cwd_fallbacks"], expected_count);
        if !fanout || agent.is_some() {
            let trace = env.project_root.join("replayed-launch.log");
            let mut replay = Command::new("/bin/sh");
            replay
                .arg("-c")
                .arg(equivalent.replace("<brief>", "read the target"))
                .env_clear()
                .envs(
                    command
                        .get_envs()
                        .filter_map(|(key, value)| value.map(|value| (key, value))),
                )
                .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
                .current_dir(&env.project_root);
            let binary = env.rimz();
            replay.env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(
                        std::path::Path::new(binary.get_program())
                            .parent()
                            .unwrap()
                            .to_path_buf(),
                    )
                    .chain(std::env::split_paths(&path_with_front(&agent_bin))),
                )
                .unwrap(),
            );
            let binder = bind_child_panes(&store, &trace, &workspace.session_name);
            let output = replay.bounded_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            drop(binder);
            let agents = store
                .runtime_projection(rimz::RuntimeScope::Audit)
                .unwrap()
                .agents;
            let child = agents
                .iter()
                .find(|child| child.parent_agent_id.is_some() && !child.untrusted_checkout)
                .unwrap();
            assert_eq!(child.kind.as_str(), kind);
            assert_eq!(child.checkout.as_deref(), lane_path.to_str());
            assert_eq!(child.add_dirs, [lane_path.display().to_string()]);
            assert!(
                std::path::Path::new(child.worktree_path.as_deref().unwrap())
                    .starts_with(&empty_root)
            );
            assert_eq!(
                assists().len(),
                expected_count,
                "the explicit command must not append a fallback assist"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn supervised_codex_saved_untrusted_refuses_before_launch() {
    let env = Env::new();
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    let config = env.agent_config_path("codex");
    let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
    table["projects"][env.project_root.to_str().unwrap()]["trust_level"] = "untrusted".into();
    let original = toml::to_string(&table).unwrap();
    std::fs::write(&config, &original).unwrap();
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    let trace_path = env.project_root.join("restricted-supervised.log");
    let output = env
        .rimz()
        .args([
            "--mux", "zellij", "agents", "codex", "fix it", "--stay", "false",
        ])
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_CODEX_CONFIG", &config)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .bounded_output();
    assert!(
        !trace_path.exists(),
        "preflight must refuse before any mux action"
    );
    let output = output.unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("saved untrusted"), "{stderr}");
    assert!(stderr.contains("Open restricted"), "{stderr}");
    assert!(!stderr.contains("rimz trust grant"), "{stderr}");
    assert!(
        rimz::harness::run::list(env.store().paths())
            .unwrap()
            .is_empty()
    );
    assert!(env.store().snapshot().unwrap().agents.is_empty());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn subagent_home_checkout_refuses_claude_before_launch() {
    assert_unattended_home_refusal("claude", true, false, false, false);
}

#[cfg(unix)]
#[test]
fn subagent_empty_dir_beside_a_home_checkout_refuses_before_launch() {
    assert_unattended_home_refusal("claude", true, false, false, true);
}

#[cfg(unix)]
#[test]
fn subagent_home_checkout_refuses_pi_before_launch() {
    assert_unattended_home_refusal("pi", true, false, false, false);
}

#[cfg(unix)]
#[test]
fn subagent_explicit_home_cwd_refuses_before_launch() {
    assert_unattended_home_refusal("claude", true, true, false, false);
}

#[cfg(unix)]
#[test]
fn subagent_fanout_home_checkout_refuses_before_launch() {
    assert_unattended_home_refusal("claude", true, false, true, false);
}

#[cfg(unix)]
#[test]
fn supervised_home_cwd_refuses_before_launch() {
    assert_unattended_home_refusal("claude", false, false, false, false);
}

#[cfg(unix)]
fn assert_unattended_home_refusal(
    kind: &str,
    subagent: bool,
    explicit_cwd: bool,
    fanout: bool,
    empty_dir: bool,
) {
    let env = Env::new();
    env.install_agent_hooks(kind);
    let agent_bin = write_failing_agent_shim(&env, kind, 1);
    let store = env.store();
    if subagent {
        let workspace =
            rimz::WorkspaceResolver::resolve_under(&env.project_root, None, &env.rimz_home())
                .unwrap();
        store.record_workspace(&workspace).unwrap();
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from("parent-session"),
                    launch_id: Some(AgentSessionId::from("parent-launch")),
                    agent_name: "parent".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                    runtime_owner: None,
                    worktree_path: Some(
                        if explicit_cwd {
                            &env.project_root
                        } else {
                            &env.home_root
                        }
                        .display()
                        .to_string(),
                    ),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    }
    let trace_path = env.project_root.join("home-refusal.log");
    let mut command = env.rimz();
    command.args(["--mux", "zellij"]);
    if subagent {
        command.arg("subagents");
        if fanout {
            let tasks = env.project_root.join("tasks.json");
            std::fs::write(
                &tasks,
                serde_json::to_vec(&json!([
                    {"profile":kind,"prompt":"fix it"}, {"profile":kind,"prompt":"fix it"}
                ]))
                .unwrap(),
            )
            .unwrap();
            command.arg("fanout").arg(tasks);
        } else {
            command.args([kind, "fix it"]);
        }
        command
            .envs(rimz::workspace::pin_env(
                &env.workspace_id,
                &env.project_root,
            ))
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch");
    } else {
        command
            .current_dir(&env.home_root)
            .args(["agents", kind, "fix it", "--stay", "false"]);
    }
    if explicit_cwd {
        command.arg("--cwd").arg(&env.home_root);
    }
    if empty_dir {
        command.arg("--empty-dir");
    }
    let output = command
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("home directory"), "{stderr}");
    assert!(stderr.contains(env.home_root.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("--cwd"), "{stderr}");
    if subagent {
        assert!(!stderr.contains("rimz agents -p"), "{stderr}");
    }
    assert!(!output.status.success(), "{stderr}");
    assert!(rimz::harness::run::list(store.paths()).unwrap().is_empty());
    if !subagent {
        let home_workspace =
            rimz::WorkspaceResolver::resolve_under(&env.home_root, None, &env.rimz_home()).unwrap();
        let home_state = rimz::StatePaths::for_project_root_under(
            &home_workspace.project_root,
            &env.rimz_home(),
        )
        .unwrap();
        assert!(rimz::harness::run::list(&home_state).unwrap().is_empty());
    }
    assert!(!trace_path.exists(), "preflight must not invoke the mux");
}

#[cfg(unix)]
#[test]
fn supervised_codex_without_project_trust_refuses_before_launch() {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    let trace_path = env.project_root.join("untrusted-supervised.log");
    let output = env
        .rimz()
        .args([
            "--mux", "zellij", "agents", "codex", "fix it", "--stay", "false",
        ])
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .bounded_output()
        .expect("refuse untrusted supervised checkout");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "trust",
        "prompt",
        "codex",
        "rimz trust grant --harness codex",
        env.project_root.to_str().expect("project path"),
    ] {
        assert!(stderr.contains(expected), "missing {expected:?}: {stderr}");
    }
    let store = env.store();
    assert!(
        rimz::harness::run::list(store.paths())
            .expect("list runs")
            .is_empty()
    );
    assert!(store.snapshot().expect("snapshot").agents.is_empty());
    assert!(!trace_path.exists(), "preflight must not invoke the mux");
}

#[cfg(unix)]
fn named_launch_account_fixture() -> (Env, Command) {
    let env = Env::new();
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let agent_bin = write_failing_agent_shim(&env, "claude", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    for name in ["work", "rimio"] {
        let home = env.home_root.join(name);
        let added = env
            .rimz()
            .args(["accounts", "add", "claude", name, "--home"])
            .arg(&home)
            .env("PATH", path_with_front(&agent_bin))
            .env("SHELL", &shell)
            .bounded_output()
            .unwrap();
        assert!(
            added.status.success(),
            "{}",
            String::from_utf8_lossy(&added.stderr)
        );
        std::fs::copy(
            env.home_root.join(".claude.json"),
            home.join(".claude.json"),
        )
        .unwrap();
    }
    let workspace = env.resolve_workspace(&env.project_root);
    env.record(&env.project_root);
    env.store()
        .switch_room_login(
            &workspace,
            &AgentKind::new_unchecked("claude"),
            &"work".parse().unwrap(),
        )
        .unwrap();
    seed_live_zellij_room(&env.runtime_paths(), &workspace.session_name, Vec::new());
    let mut command = env.rimz();
    command
        .args(["--mux", "zellij", "agents"])
        .env("PATH", path_with_front(&agent_bin))
        .env("SHELL", shell)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("launch.log"))
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env("RIMZ_TEST_ZELLIJ_TOPOLOGY_PANES", "[]")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        );
    (env, command)
}

#[cfg(unix)]
#[test]
fn supervised_launch_account_overrides_the_room_without_changing_its_pins() {
    let (env, mut command) = named_launch_account_fixture();
    let store = env.store();
    let before = rimz::workspace::record::read(&store.paths().workspace_record).unwrap();
    let output = command
        .args([
            "-p",
            "claude",
            "x",
            "--account",
            "rimio",
            "--name",
            "one-shot",
            "--isolation",
            "host",
            "--new-tab",
        ])
        .env(
            "RIMZ_TEST_ZELLIJ_COMPLETE_RUN_AT_OPEN",
            env.workspace_id.as_str(),
        )
        .bounded_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "completed at pane open\n"
    );
    let projection = store.runtime_projection(rimz::RuntimeScope::Audit).unwrap();
    let agent = projection
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("one-shot"))
        .expect("run's launched agent");
    assert_eq!(agent.login.as_ref().unwrap().as_str(), "rimio");
    let mut after = rimz::workspace::record::read(&store.paths().workspace_record).unwrap();
    // Room entry refreshes this timestamp even without a launch account override.
    after.updated_at = before.updated_at;
    assert_eq!(after, before);
}

#[cfg(unix)]
#[test]
fn unknown_launch_account_refuses_before_panes_or_records() {
    for supervised in [false, true] {
        let (env, mut command) = named_launch_account_fixture();
        command.args(["claude", "x", "--account", "nope", "--isolation", "host"]);
        if supervised {
            command.arg("-p");
        }
        let output = command.bounded_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("unknown claude account `nope`; configured: default, rimio, work; run `rimz accounts add claude nope`"),
            "{stderr}"
        );
        assert!(env.store().snapshot().unwrap().agents.is_empty());
        assert!(
            rimz::harness::run::list(env.store().paths())
                .unwrap()
                .is_empty()
        );
        assert!(!env.home_root.join("launch.log").exists());
    }
}

#[cfg(unix)]
#[test]
fn unknown_supervised_launch_account_leaves_no_worktree() {
    if crate::common::git::git_missing() {
        return;
    }
    let (env, mut command) = named_launch_account_fixture();
    crate::common::git::init_repo(&env.project_root);
    let output = command
        .args(["-p", "claude", "x", "-w", "feat", "--account", "nope"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("unknown claude account `nope`; configured: default, rimio, work; run `rimz accounts add claude nope`"),
        "{stderr}"
    );
    assert!(!env.home_root.join("project-worktrees/feat").exists());
    assert!(env.store().snapshot().unwrap().agents.is_empty());
}

#[cfg(unix)]
#[test]
fn explain_launch_account_previews_the_pin() {
    for json in [false, true] {
        let (env, mut command) = named_launch_account_fixture();
        command.args([
            "explain",
            "claude",
            "--account",
            "rimio",
            "--isolation",
            "host",
        ]);
        if json {
            command.arg("--json");
        }
        let output = command.bounded_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if json {
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["account"], "claude@rimio");
        } else {
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                text.lines()
                    .any(|line| line.split_whitespace().collect::<Vec<_>>()
                        == ["account:", "claude@rimio"]),
                "{text}"
            );
        }
        assert!(env.store().snapshot().unwrap().agents.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn explain_unknown_launch_account_refuses() {
    let (env, mut command) = named_launch_account_fixture();
    let output = command
        .args(["explain", "claude", "--account", "nope"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("unknown claude account `nope`; configured: default, rimio, work; run `rimz accounts add claude nope`"),
        "{stderr}"
    );
    assert!(env.store().snapshot().unwrap().agents.is_empty());
}

#[cfg(unix)]
#[test]
fn supervised_launch_refuses_its_own_unusable_named_account() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    let home = env.home_root.join("accounts/codex-work");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.use]\ncodex = \"work\"\n[accounts.codex.work]\nhome = \"{}\"\n",
            home.display()
        ),
    )
    .expect("machine config");
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    let trace_path = env.project_root.join("own-account.log");
    let output = env
        .rimz()
        .args([
            "--mux",
            "zellij",
            "agents",
            "codex",
            "fix it",
            "--stay",
            "false",
            "-w",
            "account-refusal",
        ])
        .env("PATH", path_with_front(&agent_bin))
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace_path)
        .bounded_output()
        .expect("refuse the launched account");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "codex account `work` home `{}` is not a directory; run `rimz accounts add codex work`",
            home.display()
        )),
        "{stderr}"
    );
    assert!(
        rimz::harness::run::list(env.store().paths())
            .expect("list runs")
            .is_empty()
    );
    assert!(!trace_path.exists(), "preflight must not invoke the mux");
    assert!(
        !env.home_root
            .join("project-worktrees/account-refusal")
            .exists(),
        "account preflight must not create a worktree"
    );
}

#[test]
fn supervised_claude_without_folder_trust_refuses_but_headless_passes() {
    let env = Env::new();
    let config = env.home_root.join(".claude.json");
    let login_env = std::collections::BTreeMap::from([(
        "RIMZ_CLAUDE_GLOBAL_CONFIG".to_owned(),
        config.display().to_string(),
    )]);
    let adapter = rimz::agents::definition_by_kind("claude").unwrap();
    assert!(matches!(
        adapter.folder_trust(&env.project_root, Some(&env.project_root), &login_env),
        Some(rimz::agents::FolderTrust::Undecided(_))
    ));
    let error = rimz::agents::preflight_launch_dir(
        adapter,
        &env.project_root,
        Some(&env.project_root),
        &login_env,
        rimz::agents::LaunchDirMode::Supervised,
    )
    .expect_err("supervised Claude must not stop at an unwatched trust prompt");
    assert!(matches!(
        error,
        rimz::agents::LaunchDirRefusal::Undecided { .. }
    ));
    assert!(
        error
            .to_string()
            .contains("rimz trust grant --harness claude")
    );
    assert!(!config.exists(), "preflight must not grant folder trust");
}

#[cfg(unix)]
#[test]
fn supervised_claude_refuses_before_records_or_panes_until_the_user_trusts() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let shim = write_failing_agent_shim(&env, "claude", 1);
    let trace = env.home_root.join("mux.log");
    let workspace = env.resolve_workspace(&env.project_root);
    env.record(&env.project_root);
    seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let mut command = env.rimz();
    command
        .args([
            "--mux", "zellij", "agents", "claude", "fix it", "--stay", "false",
        ])
        .env("PATH", path_with_front(&shim))
        .env("SHELL", write_fake_login_shell(&env, "rimz-test-sh", &[]))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        );
    let output = command.bounded_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("rimz trust grant --harness claude"),
        "{stderr}"
    );
    assert!(
        rimz::harness::run::list(env.store().paths())
            .unwrap()
            .is_empty()
    );
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert!(!trace.exists(), "preflight must not invoke the mux");
    crate::common::trust_claude_project(&env, &env.project_root);
    let output = command.bounded_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        rimz::harness::run::list(env.store().paths()).unwrap().len(),
        1
    );
    assert!(trace.exists());
}

#[cfg(unix)]
#[test]
fn supervised_folder_trust_refusal_names_the_named_account() {
    let (env, mut command) = named_launch_account_fixture();
    std::fs::remove_file(env.home_root.join("work/.claude.json")).unwrap();
    let output = command
        .args(["claude", "fix it", "--stay", "false"])
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "`rimz agents -p` supervised launch refused: claude account `work` has no trust decision and would stop at its trust prompt for `{}`: answer claude's folder-trust prompt there once on account `work`: run `rimz agents claude --account work` there",
            env.project_root.display()
        )),
        "{stderr}"
    );
}

#[test]
fn hooks_bind_and_complete_supervised_run() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let sessions = env.home_root.join("codex-sessions");
    let day = sessions.join("2026").join("06").join("10");
    std::fs::create_dir_all(&day).expect("mkdir codex sessions");
    let transcript = day.join("rollout-2026-06-10T00-00-00-sess-run.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null}}\n",
    )
    .expect("seed rollout");
    let record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        env.project_root.clone(),
    );
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");

    let prompt_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-run",
        "prompt": "summarize"
    })
    .to_string();
    let mut prompt_cmd = env.hook_command("codex");
    prompt_cmd.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
    prompt_cmd.env("RIMZ_CODEX_SESSIONS", &sessions);
    let out = env
        .spawn_payload(prompt_cmd, &prompt_payload)
        .wait_with_output()
        .expect("wait prompt hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "prompt hook failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let running = rimz::harness::run::load(store.paths(), &run_id).expect("load running run");
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.agent_id.as_deref(), Some("sess-run"));
    assert_eq!(
        running.transcript_path.as_deref(),
        Some(transcript.to_str().unwrap())
    );

    let stop_payload = json!({
        "hook_event_name": "Stop",
        "session_id": "sess-run",
        "last_assistant_message": "done"
    })
    .to_string();
    let mut stop_cmd = env.hook_command("codex");
    stop_cmd.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
    stop_cmd.env("RIMZ_CODEX_SESSIONS", &sessions);
    let out = env
        .spawn_payload(stop_cmd, &stop_payload)
        .wait_with_output()
        .expect("wait stop hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "stop hook failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let completed = rimz::harness::run::load(store.paths(), &run_id).expect("load completed run");
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.last_message.as_deref(), Some("done"));
    assert_eq!(
        completed.transcript_path.as_deref(),
        Some(transcript.to_str().unwrap())
    );
}

#[test]
fn a_ping_only_turn_leaves_the_team_leaders_reply_and_activity_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "lead".to_owned(),
        env.project_root.clone(),
    );
    record.team = Some(rimz::store::run::TeamRun {
        launch_id: AgentSessionId::from("sess-lead"),
        instance: "forge#root"
            .parse::<rimz::ids::TeamInstanceId>()
            .unwrap()
            .to_owned(),
    });
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");
    let hook = |payload: serde_json::Value| {
        let mut command = env.hook_command("codex");
        command.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
        let out = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .expect("wait hook");
        env.drain_hooks();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let turn = |prompt: &str, reply: &str| {
        hook(
            json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-lead", "prompt": prompt}),
        );
        hook(
            json!({"hook_event_name": "Stop", "session_id": "sess-lead", "last_assistant_message": reply}),
        );
    };
    let agent = || store.snapshot().expect("snapshot").agents[0].clone();
    turn("plan the work", "real answer");
    let rested = agent();
    turn(
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
        "ok",
    );
    let led = rimz::harness::run::load(store.paths(), &run_id).expect("load run");
    assert_eq!(led.last_message.as_deref(), Some("real answer"));
    let pinged = agent();
    assert_eq!(pinged.status, rested.status);
    assert_eq!(
        pinged.last_activity, rested.last_activity,
        "the activity heartbeat skips the ping"
    );
    assert!(pinged.pinged_at.is_some());
}

#[test]
fn a_duplicate_real_verdict_inside_a_ping_moves_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("grok"),
        PermissionMode::Auto,
        "lead".to_owned(),
        env.project_root.clone(),
    );
    record.team = Some(rimz::store::run::TeamRun {
        launch_id: AgentSessionId::from("sess-lead"),
        instance: "forge#root"
            .parse::<rimz::ids::TeamInstanceId>()
            .unwrap()
            .to_owned(),
    });
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");
    let hook = |payload: serde_json::Value| {
        let mut command = env.hook_command("grok");
        command.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
        let out = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .expect("wait hook");
        env.drain_hooks();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let start = |id: &str, prompt: &str| {
        hook(
            json!({"hookEventName": "user_prompt_submit", "sessionId": "sess-lead", "promptId": id, "prompt": prompt}),
        );
    };
    let stop = |id: &str, reply: &str| {
        hook(
            json!({"hookEventName": "stop", "sessionId": "sess-lead", "promptId": id, "reason": "end_turn", "lastAssistantMessage": reply}),
        );
    };
    let agent = || store.snapshot().expect("snapshot").agents[0].clone();
    let reply = || {
        rimz::harness::run::load(store.paths(), &run_id)
            .expect("load run")
            .last_message
    };
    start("r1", "plan the work");
    stop("r1", "real answer");
    let rested = agent();
    assert_eq!(reply().as_deref(), Some("real answer"));
    start(
        "p1",
        "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
    );
    stop("r1", "duplicate answer");
    let duplicated = agent();
    assert!(
        duplicated.ping_turn,
        "the duplicate is not the ping's close"
    );
    assert_eq!(duplicated.pinged_at, None);
    stop("p1", "ok");
    let pinged = agent();
    assert_eq!(reply().as_deref(), Some("real answer"));
    for state in [&duplicated, &pinged] {
        assert_eq!(state.status, rested.status);
        assert_eq!(state.last_activity, rested.last_activity);
        assert_eq!(state.turn_started_at, rested.turn_started_at);
        assert_eq!(state.turn_ended_at, rested.turn_ended_at);
    }
    assert!(pinged.pinged_at.is_some() && !pinged.ping_turn);
    start("r2", "next task");
    stop("r2", "next answer");
    let next = agent();
    assert_eq!(reply().as_deref(), Some("next answer"));
    assert!(next.turn_ended_at > rested.turn_ended_at);
    assert_eq!(next.started_turn_id.as_deref(), Some("r2"));
}

mod parked {
    use super::*;
    use crate::common::wait::{register_calling_agent, wait_instances, wait_ok};
    use rimz::harness::run::{ParkCheck, RunCancellation, settle_stranded_park};
    use rimz::harness::run_wake::{ExpectedRunFrame, RunWaiter};
    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};

    struct Fixture {
        env: Env,
        store: rimz::Store,
        run_id: RunId,
        waiter: RunWaiter,
        runtime: tokio::runtime::Runtime,
    }

    impl Fixture {
        fn new(env: Env) -> Self {
            env.record(&env.project_root);
            register_calling_agent(&env);
            let store = env.store();
            let record = RunRecord::new(
                env.workspace_id.clone(),
                AgentKind::new_unchecked("claude"),
                PermissionMode::Auto,
                "finish after the wake".to_owned(),
                env.project_root.clone(),
            );
            rimz::harness::run::create(store.paths(), &record).expect("create parent run");
            let waiter = RunWaiter::bind(
                store.runtime_paths(),
                ExpectedRunFrame {
                    workspace_id: env.workspace_id.clone(),
                    run_id: record.run_id.clone(),
                },
                RunCancellation::new(),
            )
            .expect("bind parent waiter");
            let fixture = Self {
                env,
                store,
                run_id: record.run_id,
                waiter,
                runtime: tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                    .expect("waiter runtime"),
            };
            fixture.hook("UserPromptSubmit", "finish after the wake");
            fixture
        }

        fn hook(&self, event: &str, prompt: &str) {
            self.hook_replying(event, prompt, "finished");
        }

        fn hook_replying(&self, event: &str, prompt: &str, reply: &str) {
            self.hook_payload(json!({
                "hook_event_name": event,
                "session_id": "provider-session",
                "prompt": prompt,
                "last_assistant_message": reply,
                "cwd": self.env.project_root,
            }));
        }

        fn hook_payload(&self, payload: serde_json::Value) {
            let mut command = self.env.hook_command("claude");
            command
                .env(rimz::harness::launch::ENV_RUN_ID, self.run_id.as_str())
                .env("RIMZ_AGENT_ID", "launch-session")
                .env("RIMZ_AGENT_NAME", "planner");
            let output = self
                .env
                .spawn_payload(command, &payload.to_string())
                .wait_with_output()
                .expect("run lifecycle hook");
            self.env.drain_hooks();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn record(&self) -> RunRecord {
            rimz::harness::run::load(self.store.paths(), &self.run_id).expect("load parent run")
        }

        fn arm(&self) -> String {
            wait_ok(&self.env, &["watch", "pr=merged"]);
            let tasks = wait_instances(&self.env);
            assert_eq!(tasks.0.len(), 1);
            tasks.0.into_keys().next().expect("armed wait name")
        }

        fn assert_parked(&self) -> RunRecord {
            let record = self.record();
            assert_eq!(record.status, RunStatus::Running);
            assert!(record.parked_at.is_some());
            assert!(record.completed_at.is_none());
            // The waiter's own timeout settles the run; cancel only this probe.
            self.runtime.block_on(async {
                assert!(
                    tokio::time::timeout(
                        Duration::from_millis(30),
                        self.waiter.wait_terminal(&self.store, None, None),
                    )
                    .await
                    .is_err(),
                    "parked run released its caller"
                );
            });
            assert_eq!(self.record(), record);
            record
        }

        fn wake(&self, notice: HarnessNotice) -> MessageRecord {
            let agent = self
                .store
                .snapshot()
                .expect("parent snapshot")
                .agents
                .iter()
                .find(|agent| agent.agent_id.as_str() == "provider-session")
                .cloned()
                .expect("parent card");
            let message = MessageRecord::new(
                self.env.workspace_id.clone(),
                &agent,
                "wake now".to_owned(),
                DeliveryGate::Done,
            )
            .with_sender(MessageSender::Harness { notice });
            self.store
                .queue_message(&message, "rimz-test")
                .expect("publish wake before retiring source");
            message
        }

        fn resume(&self, message: &MessageRecord, submitted: &str) {
            self.store
                .record_sent_batch(std::slice::from_ref(message), "rimz-test")
                .expect("send wake");
            self.hook("UserPromptSubmit", submitted);
            assert_eq!(self.record().status, RunStatus::Running);
            assert_eq!(self.record().parked_at, None);
            assert!(
                !self
                    .store
                    .list_messages()
                    .expect("pending wakes")
                    .iter()
                    .any(|pending| pending.message_id == message.message_id),
                "turn start did not acknowledge its wake"
            );
            self.hook("Stop", "");
            self.assert_terminal(RunStatus::Completed);
        }

        fn assert_terminal(&self, status: RunStatus) -> RunRecord {
            let terminal = self.runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(1),
                    self.waiter.wait_terminal(&self.store, None, None),
                )
                .await
                .expect("waiter released")
                .expect("terminal run")
            });
            assert_eq!(terminal.status, status);
            assert_eq!(terminal.parked_at, None);
            terminal
        }
    }

    #[test]
    fn non_pausing_stop_failure_fails_the_run_and_releases_waiter() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        fixture.hook_payload(json!({
            "hook_event_name": "StopFailure",
            "session_id": "provider-session",
            "error": "api_error",
            "last_assistant_message": "API Error: Bad Request",
            "cwd": fixture.env.project_root,
        }));
        assert_eq!(fixture.record().status, RunStatus::Failed);
        let failed = fixture.assert_terminal(RunStatus::Failed);
        assert_eq!(failed.status.exit_code(), 1);
        assert_eq!(failed.last_message, None);
        let entries = rimz::transcript::read_all(fixture.store.paths()).expect("transcript");
        let errors: Vec<_> = entries
            .iter()
            .filter(|entry| entry.entry == rimz::transcript::TranscriptKind::Error)
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].text, "API Error: Bad Request");
        assert!(
            entries
                .iter()
                .all(|entry| entry.entry != rimz::transcript::TranscriptKind::Assistant)
        );

        fixture.hook("Stop", "");
        fixture.hook_payload(json!({
            "hook_event_name": "StopFailure",
            "session_id": "provider-session",
            "error": "billing_error",
            "last_assistant_message": "Subscription access denied",
            "cwd": fixture.env.project_root,
        }));
        assert_eq!(fixture.record(), failed);
    }

    #[test]
    fn pausing_stop_failure_keeps_the_run_and_waiter_open() {
        for (error, label) in [
            ("rate_limit", "You've hit your usage limit"),
            ("overloaded", "API Error: Overloaded"),
        ] {
            let env = Env::new();
            if env.skip_if_sandboxed() {
                return;
            }
            let fixture = Fixture::new(env);
            fixture.hook_payload(json!({
                "hook_event_name": "StopFailure",
                "session_id": "provider-session",
                "error": error,
                "last_assistant_message": label,
                "cwd": fixture.env.project_root,
            }));
            let record = fixture.record();
            assert_eq!(record.status, RunStatus::Running, "{error}");
            assert_eq!(record.completed_at, None, "{error}");
            fixture.runtime.block_on(async {
                assert!(
                    tokio::time::timeout(
                        Duration::from_millis(30),
                        fixture.waiter.wait_terminal(&fixture.store, None, None),
                    )
                    .await
                    .is_err(),
                    "paused run released its caller: {error}"
                );
            });
            assert_eq!(fixture.record(), record, "{error}");
        }
    }

    #[test]
    fn armed_wait_keeps_run_open_until_wake_turn_finishes() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        let name = fixture.arm();
        fixture.hook("Stop", "");
        fixture.assert_parked();
        let message = fixture.wake(HarnessNotice::Wait);
        wait_ok(&fixture.env, &["watch", "cancel", &name]);
        assert!(wait_instances(&fixture.env).0.is_empty());
        // With the row gone, the published wake alone must hold the fold.
        fixture.hook("Stop", "");
        fixture.assert_parked();
        fixture.resume(&message, "Type: WAIT\nFrom: @rimz\nContent:\nwake now");
    }

    #[test]
    fn wake_turn_keeps_the_parked_report_in_the_answer() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        let name = fixture.arm();
        fixture.hook_replying("Stop", "", "FINDINGS");
        fixture.assert_parked();
        let message = fixture.wake(HarnessNotice::Wait);
        wait_ok(&fixture.env, &["watch", "cancel", &name]);
        fixture
            .store
            .record_sent_batch(std::slice::from_ref(&message), "rimz-test")
            .expect("send wake");
        fixture.hook(
            "UserPromptSubmit",
            "Type: WAIT\nFrom: @rimz\nContent:\nwake now",
        );
        fixture.hook_replying("Stop", "", "WOKE");
        let terminal = fixture.assert_terminal(RunStatus::Completed);
        assert_eq!(
            terminal.last_message.as_deref(),
            Some("FINDINGS\n\n---\n\nWOKE")
        );
    }

    #[test]
    fn tool_use_inside_a_keepalive_turn_unparks_and_keeps_the_report() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        let name = fixture.arm();
        fixture.hook_replying("Stop", "", "FINDINGS");
        let stale = fixture.assert_parked();
        let at = stale.parked_at.expect("park timestamp");
        fixture.hook(
            "UserPromptSubmit",
            "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
        );
        let pinged = fixture.assert_parked();
        assert_eq!(pinged.parked_at, Some(at));
        assert_eq!(pinged.last_message.as_deref(), Some("FINDINGS"));
        fixture.hook_payload(json!({
            "hook_event_name": "PreToolUse",
            "session_id": "provider-session",
            "tool_name": "Bash",
            "tool_input": {"command": format!("rimz watch cancel {name}")},
            "tool_use_id": "cancel-wait",
            "cwd": fixture.env.project_root,
        }));
        let running = fixture.record();
        assert_eq!(running.parked_at, None);
        assert_eq!(running.parked_answer.as_deref(), Some("FINDINGS"));
        assert_eq!(running.status, RunStatus::Running);
        wait_ok(&fixture.env, &["watch", "cancel", &name]);
        assert_eq!(
            settle_stranded_park(&fixture.store, &stale, None).expect("first stale check"),
            ParkCheck::Stranded(at)
        );
        assert_eq!(
            settle_stranded_park(&fixture.store, &stale, Some(at)).expect("second stale check"),
            ParkCheck::Live
        );
        let fresh = fixture.record();
        assert_eq!(fresh.status, RunStatus::Running);
        assert_eq!(
            settle_stranded_park(&fixture.store, &fresh, None).expect("fresh check"),
            ParkCheck::Live
        );
        fixture.hook_replying("Stop", "", "REPORT");
        let terminal = fixture.assert_terminal(RunStatus::Completed);
        assert_eq!(
            terminal.last_message.as_deref(),
            Some("FINDINGS\n\n---\n\nREPORT")
        );
    }

    #[test]
    fn a_ping_only_turn_leaves_a_solo_run_parked_and_its_answer_untouched() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        fixture.arm();
        fixture.hook_replying("Stop", "", "FINDINGS");
        let parked = fixture.assert_parked();
        fixture.hook(
            "UserPromptSubmit",
            "Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nCache keepalive, no action needed.",
        );
        fixture.hook_replying("Stop", "", "pong");
        let pinged = fixture.assert_parked();
        assert_eq!(pinged.last_message.as_deref(), Some("FINDINGS"));
        assert_eq!(pinged.parked_answer, None);
        assert_eq!(pinged.parked_at, parked.parked_at);
    }

    #[test]
    fn lost_wait_fails_parked_run_and_releases_waiter() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        let name = fixture.arm();
        fixture.hook("Stop", "");
        let parked = fixture.assert_parked();
        wait_ok(&fixture.env, &["watch", "cancel", &name]);
        assert!(wait_instances(&fixture.env).0.is_empty());
        assert!(
            fixture
                .store
                .list_pending_messages()
                .expect("no replacement wake")
                .is_empty()
        );
        let at = parked.parked_at.expect("park timestamp");
        assert_eq!(
            settle_stranded_park(&fixture.store, &parked, None).expect("first check"),
            ParkCheck::Stranded(at)
        );
        fixture.assert_parked();
        assert_eq!(
            settle_stranded_park(&fixture.store, &parked, Some(at)).expect("second check"),
            ParkCheck::Settled
        );
        let failed = fixture.assert_terminal(RunStatus::Failed);
        assert_eq!(failed.status.exit_code(), 1);
        assert_eq!(
            failed.failure_tail.as_deref(),
            Some(
                "parked on a wake that never arrived: no armed wait, no wake in flight, no live subagents"
            )
        );
    }

    /// The consumer's decision: the launcher's turn-end fold reads the live
    /// child's run and either parks on its report or finishes without it.
    #[test]
    fn detached_live_child_lets_its_launcher_finish_while_the_attached_twin_parks() {
        use rimz::store::run::ReportTo;
        for report_to in [ReportTo::Nobody, ReportTo::Launcher] {
            let env = Env::new();
            if env.skip_if_sandboxed() {
                return;
            }
            let fixture = Fixture::new(env);
            let mut child = RunRecord::new(
                fixture.env.workspace_id.clone(),
                AgentKind::new_unchecked("codex"),
                PermissionMode::Auto,
                "child task".to_owned(),
                fixture.env.project_root.clone(),
            );
            child.agent_id = Some("child-session".into());
            child.agent_name = Some("helper".to_owned());
            child.subagent = true;
            child.status = RunStatus::Running;
            child.report_to = report_to;
            rimz::harness::run::create(fixture.store.paths(), &child).expect("create live child");
            let mut observation =
                AgentLifecycleObservation::new(child.agent_id.clone(), LifecycleSignal::Registered);
            observation.agent_name = child.agent_name.clone();
            observation.pane_id = Some(PaneId::parse("tmux:%2").expect("child pane"));
            observation.launch = LaunchParams {
                parent_agent_id: Some("launch-session".into()),
                parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
                launch_depth: Some(1),
                ..LaunchParams::default()
            };
            fixture
                .store
                .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: child.kind.clone(),
                    event_name: "test",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .expect("register launched child");
            fixture.hook("Stop", "");
            if report_to == ReportTo::Launcher {
                fixture.assert_parked();
                continue;
            }
            fixture.assert_terminal(RunStatus::Completed);
            assert_eq!(
                rimz::harness::run::load(fixture.store.paths(), &child.run_id)
                    .expect("load child")
                    .status,
                RunStatus::Running,
                "the detached child is still working when its launcher completes"
            );
        }
    }

    #[test]
    fn live_child_keeps_parent_open_until_report_turn_finishes() {
        let env = Env::new();
        if env.skip_if_sandboxed() {
            return;
        }
        let fixture = Fixture::new(env);
        let mut child = RunRecord::new(
            fixture.env.workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "child task".to_owned(),
            fixture.env.project_root.clone(),
        );
        child.agent_id = Some("child-session".into());
        child.agent_name = Some("helper".to_owned());
        child.subagent = true;
        child.status = RunStatus::Running;
        rimz::harness::run::create(fixture.store.paths(), &child).expect("create live child");
        let mut observation =
            AgentLifecycleObservation::new(child.agent_id.clone(), LifecycleSignal::Registered);
        observation.agent_name = child.agent_name.clone();
        observation.pane_id = Some(PaneId::parse("tmux:%2").expect("child pane"));
        observation.launch = LaunchParams {
            parent_agent_id: Some("launch-session".into()),
            parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
            launch_depth: Some(1),
            ..LaunchParams::default()
        };
        fixture
            .store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: child.kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .expect("register launched child");
        fixture.hook("Stop", "");
        fixture.assert_parked();
        write_run_status(&fixture.store, &mut child, RunStatus::Completed);
        fixture.hook("Stop", "");
        fixture.assert_parked();
        let message = fixture.wake(HarnessNotice::SubagentReport);
        child.report_message_id = Some(message.message_id.clone());
        rimz::harness::run::create(fixture.store.paths(), &child).expect("stamp child report");
        fixture.hook("Stop", "");
        fixture.assert_parked();
        fixture.resume(
            &message,
            "Type: SUBAGENT_REPORT\nFrom: @rimz\nContent:\nwake now",
        );
    }
}

#[test]
fn copilot_hooks_bind_transcript_and_capture_supervised_final_text() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let session_id = "copilot-run";
    let session_dir = env
        .home_root
        .join(".copilot/session-state")
        .join(session_id);
    std::fs::create_dir_all(&session_dir).expect("mkdir Copilot session");
    let transcript = session_dir.join("events.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"user.message\",\"timestamp\":\"2026-07-13T15:13:21Z\",\"data\":{\"content\":\"summarize\"}}\n",
    )
    .expect("seed Copilot events");
    let record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("copilot"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        env.project_root.clone(),
    );
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");

    let mut prompt_cmd = env.copilot_hook_command("userPromptSubmitted");
    prompt_cmd.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
    let out = env
        .spawn_payload(
            prompt_cmd,
            &json!({"sessionId":session_id,"prompt":"summarize"}).to_string(),
        )
        .wait_with_output()
        .expect("wait Copilot prompt hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let running = rimz::harness::run::load(store.paths(), &run_id).expect("load running run");
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.agent_id.as_deref(), Some(session_id));
    assert_eq!(running.transcript_path.as_deref(), transcript.to_str());

    std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap()
        .write_all(
            b"{\"type\":\"assistant.message\",\"timestamp\":\"2026-07-13T15:13:23Z\",\"data\":{\"content\":\"copilot done\"}}\n",
        )
        .unwrap();
    let mut stop_cmd = env.copilot_hook_command("agentStop");
    stop_cmd.env(rimz::harness::launch::ENV_RUN_ID, run_id.as_str());
    let out = env
        .spawn_payload(
            stop_cmd,
            &json!({"sessionId":session_id,"transcriptPath":transcript,"stopReason":"end_turn"})
                .to_string(),
        )
        .wait_with_output()
        .expect("wait Copilot stop hook");
    env.drain_hooks();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());

    let completed = rimz::harness::run::load(store.paths(), &run_id).expect("load completed run");
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.last_message.as_deref(), Some("copilot done"));
    assert_eq!(completed.transcript_path.as_deref(), transcript.to_str());
}

#[test]
fn run_rejects_invalid_agent_env_before_recording() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"codex\"\nenv = { \"BAD=KEY\" = \"yes\" }\n",
    );
    let trust = env
        .rimz()
        .args(["trust", "grant"])
        .output()
        .expect("spawn trust grant");
    assert!(
        trust.status.success(),
        "trust grant failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&trust.stdout),
        String::from_utf8_lossy(&trust.stderr)
    );

    let out = env
        .rimz()
        .args(["agents", "codex", "summarize", "-p"])
        .output()
        .expect("spawn agents print");
    assert!(
        !out.status.success(),
        "agents -p should reject invalid launch env\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("BAD=KEY"),
        "agents -p error should name the invalid key\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let records = rimz::harness::run::list(env.store().paths()).expect("list runs");
    assert!(
        records.is_empty(),
        "invalid launch env should fail before recording a run: {records:?}"
    );
}

#[test]
fn print_text_input_accepts_piped_prompt_without_positional() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"codex\"\nenv = { \"BAD=KEY\" = \"yes\" }\n",
    );
    let trust = env
        .rimz()
        .args(["trust", "grant"])
        .output()
        .expect("spawn trust grant");
    assert!(
        trust.status.success(),
        "trust grant failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&trust.stdout),
        String::from_utf8_lossy(&trust.stderr)
    );

    let mut cmd = env.rimz();
    cmd.args(["agents", "codex", "-p", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn agents print");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(b"summarize\n")
        .expect("write prompt stdin");
    let out = child.wait_with_output().expect("wait agents print");
    assert!(
        !out.status.success(),
        "agents -p should fail after accepting piped prompt\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("BAD=KEY"),
        "piped prompt should advance to launch validation\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("expected a prompt"),
        "explicit stdin should satisfy text input\nstderr:\n{stderr}"
    );
}

#[test]
fn print_json_flag_points_at_output_format() {
    let env = Env::new();
    let out = env
        .rimz()
        .args(["agents", "codex", "summarize", "-p", "--json"])
        .output()
        .expect("spawn agents print json");
    assert!(
        !out.status.success(),
        "`-p --json` should be rejected in favor of --output-format"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--output-format json"),
        "stderr should redirect to --output-format\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn multi_cell_print_name_reports_print_cardinality() {
    let env = Env::new();
    let out = env
        .rimz()
        .args(["agents", "claude,codex", "summarize", "-p", "--name", "one"])
        .output()
        .expect("spawn named multi-cell print run");
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success(), "multi-cell print run should fail");
    assert!(
        stderr.contains("--print requires a layout with exactly one agent cell"),
        "unexpected stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("--name requires"),
        "interactive name validation must not replace print validation:\n{stderr}"
    );
}

#[test]
fn print_stream_json_input_refuses_a_positional_prompt() {
    let env = Env::new();
    for args in [
        &[
            "agents",
            "codex",
            "summarize",
            "-p",
            "--input-format",
            "stream-json",
        ][..],
        &[
            "agents",
            "codex",
            "--prompt",
            "summarize",
            "-p",
            "--input-format",
            "stream-json",
        ],
    ] {
        let out = env
            .rimz()
            .args(args)
            .output()
            .expect("spawn agents print stream-json input");
        assert!(
            !out.status.success(),
            "stream-json input plus a prompt should be rejected ({args:?})"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("drop PROMPT or --prompt"),
            "stderr should name the conflict ({args:?})\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn print_stream_json_input_refuses_stdin_flag() {
    let env = Env::new();
    let out = env
        .rimz()
        .args([
            "agents",
            "codex",
            "-p",
            "--stdin",
            "--input-format",
            "stream-json",
        ])
        .output()
        .expect("spawn agents print stream-json input with stdin flag");
    assert!(
        !out.status.success(),
        "redundant --stdin should be rejected"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("--input-format stream-json already reads stdin; drop --stdin"),
        "unexpected stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Arm one subscription on a session the store binds to Zellij pane 11, then
/// run a `Resume` exec wrapper for that session in `wrapper_pane` — `None` for
/// a wrapper outside any pane — and let it exit. Returns the instance file to
/// read the surviving rows from.
#[cfg(unix)]
fn run_exiting_resume_wrapper(
    env: &Env,
    store: &rimz::Store,
    kind: &AgentKind,
    session_id: &AgentSessionId,
    wrapper_pane: Option<&str>,
) -> std::path::PathBuf {
    use rimz::config::{TaskEntry, TaskTarget, Tasks};
    use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};

    register_running_wait_agent(env, store, "wrapper", session_id.as_str());
    let instances_path = store.paths().root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    let instances = Tasks(BTreeMap::from([(
        "wrapper-listener".to_owned(),
        TaskEntry {
            wait: Some(TaskTarget {
                kind: kind.clone(),
                session: session_id.clone(),
                handle: "wrapper".to_owned(),
            }),
            root: env.project_root.clone(),
            signal: Some("deploy.done".to_owned()),
            // A row on a signal is a team binding's, the one writer of such a row.
            team: Some("binding#root".parse().unwrap()),
            ..TaskEntry::default()
        },
    )]));
    std::fs::write(
        &instances_path,
        serde_json::to_vec(&instances).expect("serialize subscription"),
    )
    .expect("arm wrapper subscription");

    let request = ExecRequest {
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
        close_pane_on_exit: true,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity {
            params: LaunchParams {
                isolation: Some(rimz::config::Isolation::Host),
                ..LaunchParams::default()
            },
            ..ExecIdentity::default()
        },
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    };
    let shell = write_fake_login_shell(env, "rimz-test-sh", &[]);
    let shim_dir = write_failing_agent_shim(env, "codex", 0);
    let mut wrapper = env.rimz();
    wrapper
        .args(crate::common::exec_args(env, &request))
        .env("SHELL", shell)
        .env("PATH", path_with_front(&shim_dir))
        .env(
            "RIMZ_TEST_IDLE_SHELL_MARKER",
            env.home_root.join("idle-shell.marker"),
        );
    if let Some(pane) = wrapper_pane {
        wrapper.env("ZELLIJ_PANE_ID", pane);
    }
    let output = wrapper.bounded_output().expect("wrapper exits");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    instances_path
}

/// The pane the session is bound to is the wrapper's own, so the wrapper owns
/// the session it is exiting: it stamps the end no hook will report and takes
/// the subscriptions down with it.
#[cfg(unix)]
#[test]
fn exec_wrapper_exit_ends_session_and_retires_its_subscription() {
    use rimz::config::Tasks;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let kind = AgentKind::new_unchecked("codex");
    let session_id = AgentSessionId::from("sess-wrapper-exit");
    let instances_path = run_exiting_resume_wrapper(&env, &store, &kind, &session_id, Some("11"));

    assert!(
        store
            .read_events()
            .expect("read exit events")
            .iter()
            .any(|event| matches!(
                event.kind(), rimz::store::event::EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("rimz.agent-ended")
                        && payload.observation.signal == LifecycleSignal::Ended
            ))
    );
    let agent = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read ended session")
        .agents
        .into_iter()
        .find(|agent| agent.kind == kind && agent.agent_id == session_id)
        .expect("wrapper session remains in audit history");
    assert!(agent.ended_at.is_some());
    let remaining: Tasks = serde_json::from_slice(
        &std::fs::read(&instances_path).expect("read subscriptions after wrapper exit"),
    )
    .expect("decode subscriptions");
    assert!(
        remaining.0.is_empty(),
        "ended wrapper must not keep listening"
    );
}

/// The argv-identity fallback claims the session named in the wrapper's own
/// `Resume` argv, which is also the id a same-session `agents restart` gives
/// its replacement. A wrapper that cannot show a pane of its own therefore
/// cannot show that the binding is its: it ends nothing and leaves the
/// session's subscriptions alone rather than risk killing a live agent's.
#[cfg(unix)]
#[test]
fn exec_wrapper_without_its_own_pane_binding_ends_nothing() {
    use rimz::config::Tasks;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let kind = AgentKind::new_unchecked("codex");
    let session_id = AgentSessionId::from("sess-wrapper-exit");
    let instances_path = run_exiting_resume_wrapper(&env, &store, &kind, &session_id, None);

    assert!(
        !store
            .read_events()
            .expect("read exit events")
            .iter()
            .any(|event| matches!(
                event.kind(), rimz::store::event::EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("rimz.agent-ended")
            )),
        "a superseded wrapper must not end the session that moved on"
    );
    let agent = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read the resumed session")
        .agents
        .into_iter()
        .find(|agent| agent.kind == kind && agent.agent_id == session_id)
        .expect("the resumed session is still in the projection");
    assert!(agent.ended_at.is_none());
    let remaining: Tasks = serde_json::from_slice(
        &std::fs::read(&instances_path).expect("read subscriptions after wrapper exit"),
    )
    .expect("decode subscriptions");
    assert_eq!(
        remaining.0.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["wrapper-listener"],
        "the live session kept listening"
    );
}

#[cfg(unix)]
#[test]
fn failed_supervised_run_retries_with_failure_context() {
    let env = Env::new();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let store = env.store();
    let worktree = env
        .home_root
        .join("project-worktrees")
        .join("retry-worktree");
    let mut child = spawn_retrying_print(&env, "retry-success", true, "fix it", &[]);

    let mut records = wait_for_run_count(&store, &mut child, 1);
    assert!(worktree.is_dir(), "attempt 1 created the shared worktree");
    let mut failed = records.pop().expect("first run");
    assert_eq!(failed.agent_name.as_deref(), Some("fixed-name"));
    store
        .switch_room_login(
            &env.resolve_workspace(&env.project_root),
            &rimz::ids::AgentKind::new_unchecked("codex"),
            &"personal".parse().unwrap(),
        )
        .unwrap();
    failed.status = RunStatus::Failed;
    failed.failure_tail = Some("compiler exploded\nlast diagnostic".to_owned());
    failed.transcript_path = Some("/tmp/attempt-one.jsonl".to_owned());
    finish_run(&store, &mut failed);

    let records = wait_for_run_count(&store, &mut child, 2);
    assert!(
        worktree.is_dir(),
        "the failed first attempt must not remove the shared worktree"
    );
    let retry = records
        .iter()
        .find(|record| record.retry_of.as_ref() == Some(&failed.run_id))
        .expect("retry run");
    assert!(
        store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .filter(|agent| agent.kind.as_str() == "codex")
            .all(|agent| agent.login.is_none()),
        "retry must keep its preflighted default account"
    );
    assert!(
        retry
            .agent_name
            .as_deref()
            .is_some_and(|name| !name.is_empty())
    );
    assert!(
        retry
            .prompt
            .starts_with("fix it\n\n<previous-attempt-failure>")
    );
    assert!(retry.prompt.contains("compiler exploded\nlast diagnostic"));
    assert_eq!(
        retry.prompt.matches("<previous-attempt-failure>").count(),
        1
    );

    let mut completed = retry.clone();
    completed.status = RunStatus::Completed;
    completed.last_message = Some("fixed".to_owned());
    end_retry_agents(&env, &store);
    finish_run(&store, &mut completed);

    let out = child.wait_with_output().expect("wait retrying print");
    assert!(
        out.status.success(),
        "retrying print failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fixed\n");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("rimz: run failed (exit 1)"), "{stderr}");
    assert!(
        stderr.contains("compiler exploded\nlast diagnostic"),
        "{stderr}"
    );
    assert!(
        stderr.contains("transcript: /tmp/attempt-one.jsonl"),
        "{stderr}"
    );
    assert!(
        stderr.contains("rimz: retrying (attempt 2 of 2)"),
        "{stderr}"
    );
    assert!(
        !worktree.exists(),
        "the coordinator removes the clean worktree after the terminal attempt"
    );
}

#[cfg(unix)]
#[test]
fn supervised_retry_does_not_rerun_middleware() {
    let env = Env::new();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    let gate_path = mw_dir.join("gate.js");
    std::fs::write(
        &gate_path,
        "export default function (req, ctx, next) {\n\
         if (ctx.origin !== 'typed') return reject('unexpected origin ' + ctx.origin);\n\
         return next({ ...req, isolation: 'host' });\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['gate']\n",
    )
    .unwrap();
    let store = env.store();
    let mut child = spawn_retrying_print(&env, "retry-mw", true, "fix it", &[]);

    let mut failed = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("first run");
    std::fs::write(
        &gate_path,
        "export default function () { return reject('must not run on supervised retry'); }\n",
    )
    .unwrap();
    failed.status = RunStatus::Failed;
    failed.failure_tail = Some("attempt one failed".to_owned());
    finish_run(&store, &mut failed);

    let records = wait_for_run_count(&store, &mut child, 2);
    let retry = records
        .iter()
        .find(|record| record.retry_of.as_ref() == Some(&failed.run_id))
        .expect("retry run");
    let mut completed = retry.clone();
    completed.status = RunStatus::Completed;
    completed.last_message = Some("fixed".to_owned());
    end_retry_agents(&env, &store);
    finish_run(&store, &mut completed);

    let out = child.wait_with_output().expect("wait retrying print");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "supervised retry must skip middleware\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert_eq!(stdout, "fixed\n");
    assert!(
        stderr.contains("rimz: middleware changed codex: isolation unset -> host")
            && stderr.contains("rimz: retrying (attempt 2 of 2)"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("must not run on supervised retry"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn supervised_run_writes_middleware_labels_without_stamp_or_assist() {
    let env = Env::new();
    if !init_git_repo(&env.project_root) {
        crate::common::skip("git unavailable");
        return;
    }
    let mw_dir = env.rimz_home().join("middleware");
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        mw_dir.join("tag.js"),
        "export default (req, _ctx, next) => label(label(next(req), 'heavy'), 'acct:work');\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag']\n",
    )
    .unwrap();
    let store = env.store();
    let mut child = spawn_retrying_print(&env, "label-mw", false, "do task", &[]);

    let mut run = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("supervised run");
    let rows = store.audit_rows().unwrap();
    let expected: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let launched = rows
        .iter()
        .find(|row| row.kind.as_str() == "codex")
        .expect("supervised launched row");
    assert_eq!(launched.labels, expected);
    assert!(launched.middleware.is_none());

    run.status = RunStatus::Completed;
    run.last_message = Some("done".to_owned());
    finish_run(&store, &mut run);
    let out = child.wait_with_output().expect("wait supervised print");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "done\n");
    assert!(
        rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
            .iter()
            .all(|entry| !matches!(
                entry.assist,
                rimz::harness::assist_log::Assist::MiddlewareChange { .. }
            ))
    );
}

#[cfg(unix)]
#[test]
fn oversized_retry_prompt_refuses_before_creating_another_run() {
    let env = Env::new();
    let store = env.store();
    let mut child =
        spawn_retrying_print(&env, "retry-oversized", false, &"x".repeat(120 * 1024), &[]);
    let mut failed = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("first run");
    failed.status = RunStatus::Failed;
    failed.failure_tail = Some("compiler failure".to_owned());
    finish_run(&store, &mut failed);

    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().expect("poll coordinator").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("oversized retry did not refuse before waiting for another run");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().expect("retry refusal");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("122880-byte argv safety limit"));
    assert_eq!(
        rimz::harness::run::list(store.paths()).expect("runs").len(),
        1
    );
    assert_eq!(
        store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("launches")
            .agents
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn timed_out_supervised_run_does_not_retry() {
    let env = Env::new();
    let store = env.store();
    let mut child = spawn_retrying_print(&env, "retry-timeout", false, "fix it", &[]);

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut timed_out = records.pop().expect("first run");
    timed_out.status = RunStatus::TimedOut;
    finish_run(&store, &mut timed_out);

    let out = child.wait_with_output().expect("wait timed-out print");
    assert_eq!(
        out.status.code(),
        Some(124),
        "timed-out print returned wrong status\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        rimz::harness::run::list(store.paths())
            .expect("list terminal runs")
            .len(),
        1
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("retrying"));
}

/// A print run's `--timeout` is its launch's call deadline, so its run record keeps no deadline
/// of its own, and the turn the deadline cuts is the attempt marked timed out.
#[cfg(unix)]
#[test]
fn a_print_timeout_is_its_launchs_deadline_and_times_out_the_turn_it_cuts() {
    let env = Env::new();
    let store = env.store();
    let mut child =
        spawn_retrying_print(&env, "deadline-turn", false, "fix it", &["--timeout", "2s"]);
    let run = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("first run");
    assert_eq!((run.deadline_at, run.timeout), (None, None));
    let launch_id = run.launch_id.clone().expect("the run's launch");
    let call = rimz::store::call::load(store.paths(), &launch_id)
        .unwrap()
        .expect("the launch's call record");
    assert_eq!(
        call.deadline,
        Some(call.created_at + Duration::from_secs(2))
    );

    let out = child.wait_with_output().expect("wait timed-out print");
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    let stored = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(stored.status, RunStatus::TimedOut);
    assert_eq!(rimz::harness::run::list(store.paths()).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_print_deadline_that_passes_between_attempts_starts_no_retry() {
    let env = Env::new();
    let store = env.store();
    let mut child = spawn_retrying_print(
        &env,
        "deadline-retry",
        false,
        "fix it",
        &["--timeout", "1h"],
    );
    let mut failed = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("first run");
    failed.status = RunStatus::Failed;
    failed.failure_tail = Some("compiler failure".to_owned());
    move_call_deadline_and_finish_run(&store, &mut failed, Timestamp::now());

    let out = child.wait_with_output().expect("wait print");
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert_eq!(rimz::harness::run::list(store.paths()).unwrap().len(), 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("retrying"), "{stderr}");
    assert!(
        stderr
            .contains("rimz: the launch's --timeout passed before a retry could start (exit 124)"),
        "{stderr}"
    );
    let stored = rimz::harness::run::load(store.paths(), &failed.run_id).unwrap();
    assert_eq!(
        stored.status,
        RunStatus::Failed,
        "the attempt ended before the deadline"
    );
}

#[cfg(unix)]
#[test]
fn a_print_deadline_caps_its_verify_check_and_times_the_run_out() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = verifying_print_command(
        &env,
        "verify-deadline",
        2,
        &pane_fixture,
        Some("1h"),
        "sleep 30",
    )
    .spawn()
    .expect("spawn verifying print");
    let mut completed = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("initial run");
    completed.status = RunStatus::Completed;
    completed.last_message = Some("claimed done".to_owned());
    let finished = Instant::now();
    move_call_deadline_and_finish_run(
        &store,
        &mut completed,
        Timestamp::now() + Duration::from_secs(1),
    );

    let out = child.wait_with_output().expect("wait capped verify");
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(
        finished.elapsed() < Duration::from_secs(20),
        "the check ran past the time left"
    );
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).unwrap();
    assert_eq!(stored.status, RunStatus::TimedOut);
    let verify = stored.verify.expect("the cut check's detail");
    assert!(verify.timed_out && !verify.passed, "{verify:?}");
}

/// A deadline that passed before the check starts runs no check: a fast passing check never turns
/// the launch's 124 into a 0.
#[cfg(unix)]
#[test]
fn a_print_deadline_passed_before_its_verify_check_exits_124() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = verifying_print_command(
        &env,
        "verify-passed-deadline",
        2,
        &pane_fixture,
        Some("1h"),
        "true",
    )
    .spawn()
    .expect("spawn verifying print");
    let mut completed = wait_for_run_count(&store, &mut child, 1)
        .pop()
        .expect("initial run");
    completed.status = RunStatus::Completed;
    completed.last_message = Some("claimed done".to_owned());
    move_call_deadline_and_finish_run(&store, &mut completed, Timestamp::now());

    let out = child.wait_with_output().expect("wait verify");
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).unwrap();
    assert_eq!(stored.status, RunStatus::TimedOut);
    let verify = stored.verify.expect("deadline cut before verify check");
    assert!(
        verify.timed_out && !verify.passed && verify.code.is_none() && verify.attempts == 1,
        "{verify:?}"
    );
}

#[cfg(unix)]
fn move_call_deadline_and_finish_run(
    store: &rimz::Store,
    record: &mut RunRecord,
    deadline: Timestamp,
) {
    let mut running = rimz::harness::run::load(store.paths(), &record.run_id)
        .expect("reload running record before moving deadline");
    running.deadline_at = Some(Timestamp::now() + Duration::from_secs(3600));
    running.updated_at = Timestamp::now();
    rimz::harness::run::create(store.paths(), &running)
        .expect("shield wait_terminal from deadline move");
    move_call_deadline(store, record, deadline);
    record.deadline_at = None;
    finish_run(store, record);
}

/// Move the deadline of `run`'s launch to `deadline`.
#[cfg(unix)]
fn move_call_deadline(store: &rimz::Store, run: &RunRecord, deadline: Timestamp) {
    let launch_id = run.launch_id.as_ref().expect("the run's launch");
    rimz::store::call::update(store.paths(), launch_id, |call| {
        call.deadline = Some(deadline);
        Some(())
    })
    .unwrap()
    .expect("the launch's call record");
}

#[cfg(unix)]
#[test]
fn completed_run_reprompts_same_session_until_verify_passes() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = spawn_verifying_print(&env, "verify-pass", 3, &pane_fixture, None);

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    register_verify_agent(&env, &store, &mut completed);
    completed.status = RunStatus::Completed;
    completed.last_message = Some("first answer".to_owned());
    finish_run(&store, &mut completed);

    let reopened = wait_for_run_status(&store, &mut child, &completed.run_id, RunStatus::Running);
    let verify = reopened.verify.as_ref().expect("red verify detail");
    assert_eq!(verify.attempts, 1);
    assert!(!verify.passed);
    assert_eq!(verify.code, Some(1));
    assert!(verify.output.contains("verify red"));
    let messages = wait_for_message_count(&store, &mut child, 1);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].text.contains("Verification failed"));
    assert!(messages[0].text.contains("--- verify `"));
    assert!(messages[0].text.contains("verify red"));

    std::fs::write(env.project_root.join(".verify-green"), "green\n").expect("green marker");
    let mut second = reopened;
    second.status = RunStatus::Completed;
    second.last_message = Some("fixed answer".to_owned());
    finish_run(&store, &mut second);

    let out = child.wait_with_output().expect("wait verified print");
    assert!(
        out.status.success(),
        "verified print failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fixed answer\n");
    let stored = rimz::harness::run::load(store.paths(), &second.run_id).expect("verified run");
    assert_eq!(stored.status, RunStatus::Completed);
    let verify = stored.verify.expect("green verify detail");
    assert!(verify.passed);
    assert_eq!(verify.attempts, 2);
    assert_eq!(verify.code, Some(0));
    assert!(verify.output.contains("verify red"));
}

#[cfg(unix)]
#[test]
fn red_verify_at_attempt_cap_exits_123_with_forensics() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = spawn_verifying_print(&env, "verify-cap", 1, &pane_fixture, None);

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    completed.status = RunStatus::Completed;
    completed.last_message = Some("claimed done".to_owned());
    finish_run(&store, &mut completed);

    let out = child.wait_with_output().expect("wait capped verify");
    assert_eq!(
        out.status.code(),
        Some(123),
        "capped verify returned wrong status\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "claimed done\n");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("rimz: run verify failed (exit 123)"),
        "{stderr}"
    );
    assert!(stderr.contains("verify `"), "{stderr}");
    assert!(stderr.contains("exited 1 (attempt 1)"), "{stderr}");
    assert!(stderr.contains("verify red"), "{stderr}");
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).expect("failed verify");
    assert_eq!(stored.status, RunStatus::VerifyFailed);
}

#[cfg(unix)]
#[test]
fn verify_reprompt_behind_a_closed_gate_is_withdrawn_with_its_run() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child =
        spawn_verifying_print(&env, "verify-closed-gate", 2, &pane_fixture, Some("30s"));

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    register_verify_agent(&env, &store, &mut completed);
    let mut observation =
        AgentLifecycleObservation::new(completed.agent_id.clone(), LifecycleSignal::Compacting);
    observation.pane_id = completed.pane_id.clone();
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            env.resolve_workspace(&env.project_root).session_name,
            "codex",
            "PreCompact",
            &observation,
        ))
        .expect("close verify delivery gate during compaction");
    completed.status = RunStatus::Completed;
    finish_run(&store, &mut completed);

    let out = child.wait_with_output().expect("wait closed-gate verify");
    assert!(!out.status.success());
    // The re-prompt is about the reopened run, so the run's end withdraws it from the queue the
    // closed gate held it in: it is never typed and never errored.
    let run = rimz::harness::run::load(store.paths(), &completed.run_id).unwrap();
    assert!(store.list_pending_messages().unwrap().is_empty());
    let history = store.list_message_history().unwrap();
    let [message] = history.as_slice() else {
        panic!("one re-prompt in history: {history:?}");
    };
    assert!(message.text.contains("Verification failed"));
    assert_eq!(message.pane_id, None);
    assert_eq!(
        (message.status, message.last_error.clone()),
        (
            rimz::store::message::MessageStatus::Canceled,
            Some(format!("child run {} before delivery", run.status.as_str())),
        ),
    );
}

#[cfg(unix)]
#[test]
fn verify_reprompt_wait_timeout_stays_terminal() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = spawn_verifying_print(&env, "verify-timeout", 2, &pane_fixture, Some("30s"));

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    register_verify_agent(&env, &store, &mut completed);
    completed.status = RunStatus::Completed;
    move_call_deadline_and_finish_run(
        &store,
        &mut completed,
        Timestamp::now() + Duration::from_secs(3),
    );

    let out = child
        .wait_with_output()
        .expect("wait timed verify re-prompt");
    assert_eq!(out.status.code(), Some(124));
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).expect("timed run");
    assert_eq!(stored.status, RunStatus::TimedOut);
}

#[cfg(unix)]
#[test]
fn verify_reprompt_interrupt_stays_canceled() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut child = spawn_verifying_print(&env, "verify-interrupt", 2, &pane_fixture, None);

    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    register_verify_agent(&env, &store, &mut completed);
    completed.status = RunStatus::Completed;
    finish_run(&store, &mut completed);
    wait_for_run_status(&store, &mut child, &completed.run_id, RunStatus::Running);
    wait_for_message_count(&store, &mut child, 1);

    let signal = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("signal supervised run");
    assert!(signal.success());
    let out = child.wait_with_output().expect("wait interrupted verify");
    assert_eq!(out.status.code(), Some(130));
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).expect("canceled run");
    assert_eq!(stored.status, RunStatus::Canceled);
}

#[cfg(unix)]
#[test]
fn sigterm_during_verify_cancels_without_reprompting() {
    let env = Env::new();
    let store = env.store();
    let pane_fixture = env.write_pane_fixture(&[verify_agent_pane(&env)]);
    let mut command = verifying_print_command(
        &env,
        "verify-term",
        2,
        &pane_fixture,
        None,
        "trap 'exit 0' TERM; touch verify-ready; while :; do sleep 0.05; done",
    );
    let mut child = command.spawn().expect("spawn verifying print");
    let mut records = wait_for_run_count(&store, &mut child, 1);
    let mut completed = records.pop().expect("initial run");
    register_verify_agent(&env, &store, &mut completed);
    completed.status = RunStatus::Completed;
    finish_run(&store, &mut completed);
    let ready = env.project_root.join("verify-ready");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "runner exited before verify"
        );
        assert!(Instant::now() < deadline, "verify never started");
        std::thread::sleep(Duration::from_millis(25));
    }
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stored = rimz::harness::run::load(store.paths(), &completed.run_id).unwrap();
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "SIGTERM did not end verify: {stored:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    let stored = rimz::harness::run::load(store.paths(), &completed.run_id).unwrap();
    assert_eq!(stored.status, RunStatus::Canceled);
    assert_eq!(stored.verify.unwrap().attempts, 1);
    assert!(
        store.list_messages().unwrap().is_empty(),
        "SIGTERM must never queue a verify re-prompt"
    );
}

#[cfg(unix)]
fn spawn_retrying_print(
    env: &Env,
    trace_name: &str,
    use_worktree: bool,
    prompt: &str,
    extra: &[&str],
) -> std::process::Child {
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(env);
    trust_codex_project(env, &env.project_root);
    let agent_bin = write_failing_agent_shim(env, "codex", 1);
    let shell = write_fake_login_shell(env, "rimz-test-sh", &[]);
    let trace_log = env.project_root.join(format!("{trace_name}.log"));
    let workspace = env.resolve_workspace(&env.project_root);
    seed_live_zellij_room(&env.runtime_paths(), &workspace.session_name, Vec::new());
    let mut command = env.rimz();
    command
        .args([
            "--mux",
            "zellij",
            "agents",
            "codex",
            prompt,
            "-p",
            "--retries",
            "1",
            "-n",
            "fixed-name",
        ])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", trace_log)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env("RIMZ_TEST_ZELLIJ_TOPOLOGY_PANES", "[]")
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if use_worktree {
        command.arg("--worktree=retry-worktree");
    }
    command.args(extra);
    command.spawn().expect("spawn retrying print")
}

#[cfg(unix)]
fn spawn_verifying_print(
    env: &Env,
    trace_name: &str,
    max_attempts: u32,
    pane_fixture: &std::path::Path,
    timeout: Option<&str>,
) -> std::process::Child {
    verifying_print_command(
        env,
        trace_name,
        max_attempts,
        pane_fixture,
        timeout,
        "printf 'verify red\\n' >&2; test -f .verify-green",
    )
    .spawn()
    .expect("spawn verifying print")
}

#[cfg(unix)]
fn verifying_print_command(
    env: &Env,
    trace_name: &str,
    max_attempts: u32,
    pane_fixture: &std::path::Path,
    timeout: Option<&str>,
    verify: &str,
) -> Command {
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(env);
    trust_codex_project(env, &env.project_root);
    let agent_bin = write_failing_agent_shim(env, "codex", 1);
    let shell = write_fake_login_shell(env, "rimz-test-sh", &[]);
    let trace_log = env.project_root.join(format!("{trace_name}.log"));
    let workspace = env.resolve_workspace(&env.project_root);
    seed_live_zellij_room(&env.runtime_paths(), &workspace.session_name, Vec::new());
    let mut command = env.rimz();
    command
        .args([
            "--mux",
            "zellij",
            "agents",
            "codex",
            "fix it",
            "-p",
            "--verify",
            verify,
            "--max-attempts",
            &max_attempts.to_string(),
        ])
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_TEST_PANE_LIST", pane_fixture)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", trace_log)
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(timeout) = timeout {
        command.args(["--timeout", timeout]);
    }
    command
}

#[cfg(unix)]
fn register_verify_agent(env: &Env, store: &rimz::Store, record: &mut RunRecord) {
    let workspace = env.resolve_workspace(&env.project_root);
    let agent_id = AgentSessionId::from("sess-verify");
    let pane_id = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let mut observation =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    observation.agent_name = record.agent_name.clone();
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(pane_id.clone());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            workspace.session_name,
            "codex",
            "SessionStart",
            &observation,
        ))
        .expect("register verify agent");
    record.agent_id = Some(agent_id);
    record.pane_id = Some(pane_id);
}

#[cfg(unix)]
fn verify_agent_pane(env: &Env) -> rimz::pane::PaneRef {
    let workspace = env.resolve_workspace(&env.project_root);
    rimz::pane::PaneRef {
        pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_9"),
        session_name: workspace.session_name,
        view_id: Some("tab_1".to_owned()),
        view_kind: Some(ViewKind::Tab),
        view_name: Some("project".to_owned()),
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
        resumed_session_id: Some(AgentSessionId::from("sess-verify")),
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

#[cfg(unix)]
fn init_git_repo(root: &std::path::Path) -> bool {
    if !git_ok(root, &["init", "-q", "-b", "main"]) {
        return false;
    }
    let _ = git_ok(root, &["config", "user.email", "test@example.com"]);
    let _ = git_ok(root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("README.md"), "base\n").expect("write README");
    git_ok(root, &["add", "README.md"]) && git_ok(root, &["commit", "-q", "-m", "base"])
}

#[cfg(unix)]
fn git_ok(cwd: &std::path::Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
fn end_retry_agents(env: &Env, store: &rimz::Store) {
    let workspace = env.resolve_workspace(&env.project_root);
    // The trace backend opens no real wrapper process, so drain the provisional
    // launch cards an exiting wrapper would stamp ended before cleanup.
    for _ in 0..3 {
        let agents = store.snapshot().expect("snapshot agents").agents;
        if agents.is_empty() {
            return;
        }
        for agent in agents.iter() {
            let observation = rimz::agents::AgentLifecycleObservation::new(
                Some(agent.agent_id.clone()),
                LifecycleSignal::Ended,
            );
            store
                .append_event(&rimz::EventEnvelope::agent_lifecycle(
                    env.workspace_id.clone(),
                    &workspace.session_name,
                    agent.kind.as_str(),
                    "rimz.agent-ended",
                    &observation,
                ))
                .expect("stamp retry agent ended");
        }
    }
    panic!("retry launch cards did not end");
}

#[cfg(unix)]
fn wait_for_run_count(
    store: &rimz::Store,
    child: &mut std::process::Child,
    expected: usize,
) -> Vec<RunRecord> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let records = rimz::harness::run::list(store.paths()).expect("list runs");
        if records.len() >= expected {
            return records;
        }
        if let Some(status) = child.try_wait().expect("poll supervised run") {
            let mut stdout = String::new();
            let mut stderr = String::new();
            child
                .stdout
                .take()
                .expect("child stdout")
                .read_to_string(&mut stdout)
                .expect("read child stdout");
            child
                .stderr
                .take()
                .expect("child stderr")
                .read_to_string(&mut stderr)
                .expect("read child stderr");
            panic!(
                "supervised run exited {status} before {expected} records\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} run records; saw {records:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn wait_for_run_status(
    store: &rimz::Store,
    child: &mut std::process::Child,
    run_id: &rimz::RunId,
    expected: RunStatus,
) -> RunRecord {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let record = rimz::harness::run::load(store.paths(), run_id).expect("load run");
        if record.status == expected {
            return record;
        }
        assert!(
            child.try_wait().expect("poll supervised run").is_none(),
            "supervised run exited before reaching {expected:?}: {record:?}"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected:?}: {record:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn wait_for_message_count(
    store: &rimz::Store,
    child: &mut std::process::Child,
    expected: usize,
) -> Vec<rimz::store::message::MessageRecord> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let messages = store.list_messages().expect("list messages");
        if messages.len() >= expected
            && messages
                .iter()
                .take(expected)
                .all(|message| message.status == rimz::store::message::MessageStatus::Sent)
        {
            return messages;
        }
        assert!(
            child.try_wait().expect("poll supervised run").is_none(),
            "supervised run exited before queueing {expected} messages"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} messages"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Write `record` whole, stamped completed now, and wake the run's waiter. The write is
/// unconditional: a child whose `--timeout` deadline passed first has already written
/// `TimedOut`, which this overwrites, so a child launched with `--timeout` gets one its setup
/// cannot reach.
#[cfg(unix)]
fn finish_run(store: &rimz::Store, record: &mut RunRecord) {
    record.updated_at = Timestamp::now();
    record.completed_at = Some(record.updated_at);
    rimz::harness::run::create(store.paths(), record).expect("write terminal run");
    rimz::store::run::wake_run(store.runtime_paths(), record);
}

#[test]
fn run_stop_marks_canceled_and_wakes_waiter() {
    let env = Env::new();
    env.record(&env.project_root);
    if env.skip_if_sandboxed() {
        return;
    }
    let store = env.store();
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        env.project_root.clone(),
    );
    record.status = RunStatus::Running;
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");
    let waiter = rimz::harness::run_wake::RunWaiter::bind(
        store.runtime_paths(),
        rimz::harness::run_wake::ExpectedRunFrame {
            workspace_id: env.workspace_id.clone(),
            run_id: run_id.clone(),
        },
        rimz::harness::run::RunCancellation::new(),
    )
    .expect("bind run socket");

    let out = env
        .rimz()
        .args(["agents", "stop", run_id.as_str()])
        .output()
        .expect("spawn agents stop");
    assert!(
        out.status.success(),
        "agents stop failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let canceled = rimz::harness::run::load(store.paths(), &run_id).expect("load canceled run");
    assert_eq!(canceled.status, RunStatus::Canceled);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("runtime");
    let terminal = runtime
        .block_on(waiter.wait_terminal(&store, Some(Duration::from_secs(1)), None))
        .expect("wait for wake");
    assert_eq!(terminal.status, RunStatus::Canceled);
}

#[test]
fn run_status_honors_pinned_room_inside_nested_repo() {
    let env = Env::new();
    env.record(&env.project_root);
    let nested = env.project_root.join("code").join("query-engine");
    std::fs::create_dir_all(&nested).expect("mkdir nested repo");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&nested)
        .status();
    match status {
        Ok(status) if status.success() => {}
        _ => {
            crate::common::skip("git unavailable");
            return;
        }
    }

    let store = env.store();
    let record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        nested.clone(),
    );
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");
    store
        .paths()
        .ensure_temp_unit(None)
        .expect("create room tmp");

    let out = env
        .rimz()
        .current_dir(&nested)
        .env(rimz::workspace::ENV_WORKSPACE_ID, env.workspace_id.as_str())
        .env(rimz::workspace::ENV_PROJECT_ROOT, &env.project_root)
        .args(["agents", "show", run_id.as_str(), "--json"])
        .output()
        .expect("spawn agents show");
    assert!(
        out.status.success(),
        "agents show should read the pinned room store\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status json");
    assert_eq!(parsed["run"]["run_id"], run_id.as_str());
    assert_eq!(parsed["run"]["workspace_id"], env.workspace_id.as_str());
    assert!(
        parsed.get("tmp_dir").is_none(),
        "a run without an agent has no temp unit"
    );
}

#[test]
fn agents_show_retains_ended_pidless_audit_card_and_keeps_fresh_context() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    std::fs::write(store.paths().cache_dir.join("dead-reap.stamp"), b"")
        .expect("defer initial reap");
    let mut stale = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-stale".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    stale.agent_name = Some("lucid-atlas".to_owned());
    stale.worktree_branch = Some("pets".to_owned());
    let mut event = rimz::EventEnvelope::agent_lifecycle(
        env.workspace_id.clone(),
        "session",
        "claude",
        "SessionStart",
        &stale,
    );
    event.timestamp = jiff::Timestamp::now() - Duration::from_secs(4 * 60 * 60);
    store.append_event(&event).expect("append stale lifecycle");

    let before_reap = env
        .rimz()
        .args(["agents", "show", "lucid-atlas", "--json"])
        .output()
        .expect("spawn agents show before reap");
    assert!(
        before_reap.status.success(),
        "agents show should resolve the audit card before convergence\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&before_reap.stdout),
        String::from_utf8_lossy(&before_reap.stderr)
    );
    let before_reap: serde_json::Value =
        serde_json::from_slice(&before_reap.stdout).expect("show json before reap");
    assert_eq!(before_reap["agent"]["id"], "sess-stale");
    assert_eq!(before_reap["stale"], true);

    let mut fresh = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-fresh".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    fresh.agent_name = Some("vivid-ocean".to_owned());
    fresh.worktree_branch = Some("fresh".to_owned());
    std::fs::remove_file(store.paths().cache_dir.join("dead-reap.stamp"))
        .expect("force convergence reap");
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "session",
            "claude",
            "SessionStart",
            &fresh,
        ))
        .expect("append fresh lifecycle and reap stale card");

    let after_reap = env
        .rimz()
        .args(["agents", "show", "lucid-atlas", "--json"])
        .output()
        .expect("spawn agents show after reap");
    assert!(
        after_reap.status.success(),
        "ended audit card should remain inspectable\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&after_reap.stdout),
        String::from_utf8_lossy(&after_reap.stderr)
    );
    let after_reap: serde_json::Value =
        serde_json::from_slice(&after_reap.stdout).expect("show json after reap");
    assert_eq!(after_reap["agent"]["id"], "sess-stale");
    assert!(after_reap["agent"]["stats"]["active_secs"].is_null());
    assert_eq!(after_reap["stale"], true);

    // A fresh session remains runtime-visible, and its rich statusline sidecar
    // still reaches the `show --json` payload.
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.tokens = Some(rimz::testkit::context_tokens_call_split(
        Some(1_000_000),
        Some(5_000),
        None,
        Some(300_000),
        None,
    ));
    let record =
        rimz::agents::context::record::AgentContextRecord::new("claude", "sess-fresh", context);
    rimz::store::agent_context::write_record(&runtime, &record).expect("write context sidecar");

    let out = env
        .rimz()
        .args(["agents", "show", "vivid-ocean", "--json"])
        .output()
        .expect("spawn agents show for fresh card");

    assert!(
        out.status.success(),
        "agents show should resolve fresh card\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("show json");
    assert_eq!(parsed["agent"]["id"], "sess-fresh");
    assert!(parsed.get("stale").is_none());
    assert_eq!(
        parsed["agent"]["context"]["window"], 1_000_000,
        "show --json folds the rich context window: {parsed}"
    );
    assert_eq!(
        parsed["agent"]["context"]["used_tokens"], 305_000,
        "normalized context occupancy reaches the payload: {parsed}"
    );
}

#[test]
fn agents_show_filters_live_and_delivered_system_messages_in_human_and_json_views() {
    use rimz::store::event::MessageEventMethod;
    use rimz::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };

    for conversation in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let mut observation = AgentLifecycleObservation::new(
            Some("sess-messages".into()),
            LifecycleSignal::Registered,
        );
        observation.agent_name = Some("lucid-atlas".to_owned());
        observation.worktree_branch = Some("docs".to_owned());
        observation.launch.lane = Some(crate::common::wait::stamped_lane(
            &env,
            &env.project_root,
            "docs",
        ));
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("register agent");
        // A same-named agent in another lane makes the bare handle ambiguous once a command
        // drops the reader's lane.
        let mut rival =
            AgentLifecycleObservation::new(Some("sess-rival".into()), LifecycleSignal::Registered);
        rival.launch.lane = Some(crate::common::wait::stamped_lane(
            &env,
            &env.project_root,
            "other",
        ));
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "session",
                "claude",
                "SessionStart",
                &rival,
            ))
            .expect("register rival");

        let mut visible_ids = Vec::new();
        let mut hidden_ids = Vec::new();
        for delivered in [false, true] {
            for (text, sender) in [
                ("human conversation", MessageSender::Human),
                (
                    "agent conversation",
                    MessageSender::Agent {
                        agent_id: None,
                        kind: AgentKind::new_unchecked("codex"),
                        name: Some("planner".to_owned()),
                        profile: None,
                        role: None,
                        channel: None,
                    },
                ),
                ("more conversation", MessageSender::Human),
                ("system-only text", MessageSender::System),
                (
                    "harness-only text",
                    MessageSender::Harness {
                        notice: HarnessNotice::Wait,
                    },
                ),
            ] {
                let is_conversation =
                    matches!(sender, MessageSender::Human | MessageSender::Agent { .. });
                if is_conversation && !conversation {
                    continue;
                }
                let mut message = MessageRecord::new_for_card(
                    env.workspace_id.clone(),
                    AgentKind::new_unchecked("claude"),
                    "sess-messages".into(),
                    Some("lucid-atlas".to_owned()),
                    text.to_owned(),
                    DeliveryGate::Done,
                )
                .with_sender(sender)
                .with_channel(Some(rimz::ids::LaneName::dashed("docs")));
                if is_conversation {
                    visible_ids.push(message.message_id.to_string());
                } else {
                    hidden_ids.push(message.message_id.to_string());
                }
                if delivered {
                    message.status = MessageStatus::Delivered;
                    store
                        .append_event(&EventEnvelope::message_event(
                            &message,
                            "session",
                            MessageEventMethod::Delivered,
                            None,
                        ))
                        .expect("append delivered message");
                } else {
                    store
                        .queue_message(&message, "session")
                        .expect("queue message");
                }
            }
        }

        // The hint runs as printed from the root and from a seat in the agent's own lane.
        for lane in [None, Some("docs")] {
            let rimz = || {
                let mut command = env.rimz();
                if let Some(lane) = lane {
                    command.env("RIMZ_CHANNEL", lane);
                }
                command
            };
            let output = rimz()
                .args(["agents", "show", "lucid-atlas"])
                .output()
                .expect("human agents show");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let human = String::from_utf8(output.stdout).expect("human show output");
            assert!(human.contains("Messages"), "{human}");
            assert!(
                human.contains(
                    "4 system messages hidden — rimz message list --all --system '@claude#docs'"
                ),
                "{human}"
            );
            assert_eq!(
                human.lines().any(|line| line
                    .split_whitespace()
                    .eq(["ID", "STATUS", "FROM", "AGE", "TEXT"])),
                conversation,
                "{human}"
            );
            // The human view names each message by the short id an agent types back.
            let short = |id: &str| rimz::ids::MessageId::parse(id).unwrap().shown();
            for id in &visible_ids {
                assert!(
                    human.contains(&short(id)),
                    "missing conversation {id}: {human}"
                );
            }
            for id in &hidden_ids {
                assert!(
                    !human.contains(&short(id)),
                    "system message {id} leaked: {human}"
                );
            }
            assert!(!human.contains("system-only text"), "{human}");
            assert!(!human.contains("harness-only text"), "{human}");

            let hint = human
                .lines()
                .find_map(|line| {
                    line.split_once(" — rimz message list ")
                        .map(|(_, args)| args)
                })
                .expect("message list hint");
            let output = rimz()
                .args(["message", "list"])
                .args(shlex::split(hint).expect("hint parses as shell words"))
                .arg("--json")
                .output()
                .expect("run hint");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let rows: serde_json::Value =
                serde_json::from_slice(&output.stdout).expect("hint JSON");
            for id in &hidden_ids {
                assert!(
                    rows.as_array()
                        .unwrap()
                        .iter()
                        .any(|row| row["message_id"] == *id),
                    "hidden message {id} missing from hint: {rows}"
                );
            }
        }

        let output = env
            .rimz()
            .args(["agents", "show", "lucid-atlas", "--json"])
            .output()
            .expect("JSON agents show");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("show JSON");
        assert!(report.get("system_messages_hidden").is_none(), "{report}");
        if conversation {
            let messages = report["messages"]
                .as_array()
                .expect("conversation messages");
            let ids: Vec<_> = messages
                .iter()
                .map(|message| message["id"].as_str().expect("message ID"))
                .collect();
            assert_eq!(ids, visible_ids, "{report}");
        } else {
            assert!(report.get("messages").is_none(), "{report}");
        }
    }
}

#[test]
fn agents_show_capture_errors_when_agent_has_no_bound_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-captureless".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.agent_name = Some("lucid-atlas".to_owned());
    observation.worktree_path = Some(env.project_root.display().to_string());
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "session",
            "claude",
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");

    let out = env
        .rimz()
        .args(["agents", "show", "lucid-atlas", "--capture"])
        .output()
        .expect("spawn agents show --capture");

    assert!(
        !out.status.success(),
        "agents show --capture should fail without a bound pane\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("agent lucid-atlas has no bound pane"),
        "missing no-pane error: {stderr}"
    );
}

#[test]
fn agents_list_requires_live_room() {
    let env = Env::new();
    env.record(&env.project_root);

    assert_agents_list_requires_live_room(&env, &["agents", "list"]);
    assert_agents_list_requires_live_room(&env, &["agents", "list", "--all"]);
}

fn assert_agents_list_requires_live_room(env: &Env, args: &[&str]) {
    let out = env.rimz().args(args).output().expect("spawn agents list");
    assert!(
        !out.status.success(),
        "agents list should require a live room\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no live RimZ room"),
        "missing live-room guidance: {stderr}"
    );
    assert!(
        stderr.contains("rimz start") && stderr.contains("rimz attach"),
        "guidance should name start and attach: {stderr}"
    );
}

#[test]
fn agents_cli_routes_launch_role_to_successful_same_instance_successor() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%1");
    let owner_pid = std::process::id();
    let append_lifecycle =
        |agent_id: &str, name: &str, origin: SessionOrigin, signal: LifecycleSignal| {
            let mut observation =
                AgentLifecycleObservation::new(Some(AgentSessionId::from(agent_id)), signal);
            observation.agent_name = Some(name.to_owned());
            observation.origin = Some(origin);
            observation.worktree_path = Some(workspace.project_root.display().to_string());
            observation.pane_id = Some(pane_id.clone());
            observation.runtime_owner = Some(rimz::store::runtime::process_owner(
                rimz::RuntimeOwnerKind::Agent,
                agent_id,
                owner_pid,
            ));
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    workspace.session_name.clone(),
                    "codex",
                    "agent-hook",
                    &observation,
                ))
                .expect("append lifecycle");
        };
    let launch_id = AgentSessionId::from("launch-coder");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            workspace.session_name.clone(),
            &AgentKind::new_unchecked("codex"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: launch_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: "coder-card".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    role: Some("coder".to_owned()),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(pane_id.clone()),
                runtime_owner: Some(rimz::store::runtime::process_owner(
                    rimz::RuntimeOwnerKind::Agent,
                    launch_id.as_str(),
                    owner_pid,
                )),
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("append launch");

    for (agent_id, name, origin, terminal_signal) in [
        (
            "first",
            "coder-card",
            SessionOrigin::Fresh,
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "second",
            "second-card",
            SessionOrigin::Fresh,
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
        (
            "successful",
            "successful-card",
            SessionOrigin::Forked,
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
        ),
    ] {
        append_lifecycle(agent_id, name, origin, LifecycleSignal::Registered);
        append_lifecycle(agent_id, name, origin, terminal_signal);
    }
    for agent_id in ["first", "second"] {
        let at = Timestamp::now();
        let mut context = AgentContext::new("codex", at);
        context.turn_error = Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedOverloaded,
            at,
            label: Some("server_overloaded".to_owned()),
            refill_at: None,
        });
        rimz::store::agent_context::write_record(
            &env.runtime_paths(),
            &rimz::agents::context::record::AgentContextRecord::new("codex", agent_id, context),
        )
        .expect("write provider rest certificate");
    }
    publish_pane_frame(
        &env,
        &workspace.session_name,
        vec![list_pane(
            &workspace.session_name,
            "%1",
            "codex",
            &env.project_root,
        )],
    );

    let listed = run_agents_json_command(&env, &workspace.session_name, &["agents", "list"]);
    assert_agent_ids(&listed, &["successful"]);
    assert_eq!(listed["agents"][0]["handle"], "@coder");

    let shown =
        run_agents_json_command(&env, &workspace.session_name, &["agents", "show", "@coder"]);
    assert_eq!(shown["agent"]["id"], "successful");
}

#[test]
fn agents_scope_positional_refuses_with_the_lane_list_and_address_hint_is_actionable() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    register_list_agent(&env, &workspace, "sess-auth", "claude", "auth", "%1");
    register_list_agent(&env, &workspace, "sess-ops", "codex", "ops", "%2");
    publish_pane_frame(
        &env,
        &workspace.session_name,
        vec![
            list_pane(
                &workspace.session_name,
                "%1",
                "claude",
                &env.home_root.join("auth"),
            ),
            list_pane(
                &workspace.session_name,
                "%2",
                "codex",
                &env.home_root.join("ops"),
            ),
        ],
    );

    let top_level = env
        .rimz()
        .args(["--mux", "zellij", "agents", "#auth", "--json"])
        .output()
        .expect("agents scope positional");
    assert_usage_refusal(&top_level, "rimz agents list '#auth' --json");

    let subcommand =
        run_agents_json_command(&env, &workspace.session_name, &["agents", "list", "#auth"]);
    assert_agent_ids(&subcommand, &["sess-auth"]);

    // From inside a channel the bare command refuses rather than listing;
    // `list` lists that lane alone, and `list --all` widens it to the room.
    let bare = env
        .rimz()
        .args(["--mux", "zellij", "agents"])
        .env(rimz::workspace::ENV_CHANNEL, "auth")
        .output()
        .expect("bare agents in a channel");
    assert_usage_refusal(&bare, "rimz agents list");
    let orientation = String::from_utf8_lossy(&bare.stderr);
    for line in [
        "rimz agents <SPEC> [PROMPT]",
        "See:     list  show  logs  history  top  attribution",
        "Define:  validate  register  check",
    ] {
        assert!(orientation.contains(line), "{line}: {orientation}");
    }
    let scoped = run_agents_json_command_in(
        &env,
        &workspace.session_name,
        &["agents", "list"],
        Some("auth"),
    );
    assert_agent_ids(&scoped, &["sess-auth"]);
    let widened = run_agents_json_command_in(
        &env,
        &workspace.session_name,
        &["agents", "list", "--all"],
        Some("auth"),
    );
    let mut widened_ids = widened["agents"]
        .as_array()
        .expect("agent array")
        .iter()
        .map(|agent| agent["id"].as_str().expect("id"))
        .collect::<Vec<_>>();
    widened_ids.sort_unstable();
    assert_eq!(
        widened_ids,
        ["sess-auth", "sess-ops"],
        "`--all` must widen past the current channel: {widened:#}"
    );

    let out = env
        .rimz()
        .args(["agents", "@coder"])
        .output()
        .expect("agents address hint");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "address-as-spec is a usage error: {stderr}"
    );
    assert!(
        stderr.contains("agent address, not a launch spec")
            && stderr.contains("rimz agents show @coder")
            && stderr.contains("rimz message @coder"),
        "hint should name address verbs: {stderr}"
    );
}

#[test]
fn agents_list_tells_an_unknown_lane_from_an_empty_one() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    register_list_agent(&env, &workspace, "sess-auth", "claude", "auth", "%1");
    register_list_agent(&env, &workspace, "sess-ops", "codex", "ops", "%2");
    let auth_pane = || {
        list_pane(
            &workspace.session_name,
            "%1",
            "claude",
            &env.home_root.join("auth"),
        )
    };
    publish_pane_frame(&env, &workspace.session_name, vec![auth_pane()]);
    let list = |args: &[&str], channel: Option<&str>| {
        let mut command = env.rimz();
        command
            .args(["--mux", "zellij", "agents", "list"])
            .args(args)
            .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("zellij.log"))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            );
        if let Some(channel) = channel {
            command.env(rimz::workspace::ENV_CHANNEL, channel);
        }
        let out = command.output().expect("agents list");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let empty_json = |stdout: &str| {
        let json: serde_json::Value = serde_json::from_str(stdout).expect("list json");
        json["schema"] == 2 && json["agents"].as_array().is_some_and(Vec::is_empty)
    };

    for args in [&["#nope"][..], &["-w", "nope"], &["#nope", "--json"]] {
        let (code, stdout, stderr) = list(args, None);
        assert_eq!(code, Some(1), "{args:?}: {stderr}");
        assert!(stdout.is_empty(), "{args:?}: {stdout}");
        assert!(
            stderr.contains("no lane '#nope' in this workspace; lanes: #ops, #auth"),
            "{args:?}: {stderr}"
        );
    }

    let (code, stdout, stderr) = list(&["#ops"], None);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        stdout.trim_end(),
        "no live agents in '#ops'; reopen closed ones with rimz agents resume '#ops'"
    );
    let (code, stdout, stderr) = list(&["-w", "ops", "--json"], None);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(empty_json(&stdout), "{stdout}");

    let (code, stdout, stderr) = list(&[], Some("ops"));
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        stdout.trim_end(),
        "no live agents in '#ops'; reopen closed ones with rimz agents resume '#ops'"
    );

    let (code, stdout, _) = list(&["#auth", "--json"], None);
    assert_eq!(code, Some(0));
    assert!(
        !empty_json(&stdout),
        "a live lane lists as before: {stdout}"
    );

    publish_pane_frame(&env, &workspace.session_name, Vec::new());
    let (code, stdout, stderr) = list(&["--all"], None);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout.trim_end(), "no live agents in this room");
    let (code, stdout, stderr) = list(&["--all", "--json"], None);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(empty_json(&stdout), "{stdout}");
}

#[cfg(unix)]
#[test]
fn bare_word_naming_a_live_agent_launches_without_reading_the_room() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    crate::common::trust_claude_project(&env, &env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let made = env
        .rimz()
        .args(["worktree", "new", "auth"])
        .bounded_output()
        .expect("worktree new");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let auth = env.home_root.join("project-worktrees/auth");
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-planner")),
        LifecycleSignal::Registered,
    );
    observation.worktree_path = Some(auth.display().to_string());
    observation.worktree_branch = Some("auth".to_owned());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%1"));
    observation.launch.profile = Some("worker".to_owned());
    observation.launch.role = Some("planner".to_owned());
    observation.launch.team = Some("forge".to_owned());
    crate::common::wait::stamp_hook_lane(&env, &mut observation);
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            workspace.session_name.clone(),
            "claude",
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");
    publish_pane_frame(
        &env,
        &workspace.session_name,
        vec![list_pane(&workspace.session_name, "%1", "claude", &auth)],
    );
    let profile = |name: &str| {
        crate::common::write_definition(
            &env,
            "agents",
            name,
            &format!("description: {name}\nharness: claude\ntools: []"),
            "",
        )
    };
    profile("worker");
    profile("coder");
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: planner\nstages: [Build]\nroles:\n  - {role: planner, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    // A run home another RimZ version wrote: a launch that read it would
    // say so on stderr.
    let stale = env
        .state_path_for(&env.project_root)
        .workflow(&rimz::ids::WorkflowRunId::new());
    std::fs::create_dir_all(&stale.home).unwrap();
    std::fs::write(&stale.record, r#"{"version":1}"#).unwrap();
    let agent_bin = crate::common::write_long_lived_agent_shim(&env, "claude");
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);

    let run_in = |args: &[&str], channel: Option<&str>| {
        let mut command = env.rimz();
        command
            .args(["--mux", "zellij"])
            .args(args)
            .env("PATH", path_with_front(&agent_bin))
            .env("SHELL", &shell)
            .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.project_root.join("zellij.log"))
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            );
        if let Some(channel) = channel {
            command.env(rimz::workspace::ENV_CHANNEL, channel);
        }
        if channel == Some("auth") {
            command.current_dir(&auth);
        }
        command.bounded_output().expect("bare agents word")
    };
    let launches = |args: &[&str], channel: Option<&str>, receipt: &str| {
        let out = run_in(args, channel);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?} in {channel:?} launches whoever is live:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.starts_with(receipt),
            "{args:?} in {channel:?} prints its receipt:\n{stdout}"
        );
        assert!(
            !stderr.contains("skipping workflow with unreadable record")
                && !stderr.contains("another RimZ version wrote"),
            "{args:?} in {channel:?} reads no workflow record: {stderr}"
        );
        stdout.into_owned()
    };

    let seat = launches(
        &["agents", "planner"],
        Some("auth"),
        "launched forge in worktree #auth\n",
    );
    assert!(
        seat.contains("  @forge.planner ("),
        "the bare role beside its live seat starts a second planner under a minted name:\n{seat}"
    );
    let planner_profile = profile("planner");
    launches(
        &["agents", "planner"],
        Some("billing"),
        "launched @planner (",
    );
    launches(&["agents", "planner"], None, "launched @planner (");
    launches(&["agents", "coder"], None, "launched @coder (");

    std::fs::remove_file(planner_profile).expect("drop the planner profile");
    crate::common::write_definition(
        &env,
        "teams",
        "planner",
        "leader: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
        "Complete the work.",
    );
    launches(&["teams", "planner"], None, "launched planner in ");
}

#[test]
fn scenes_without_a_verb_or_launch_target_refuse_with_their_list_command() {
    let env = Env::new();
    for (argv, list) in [
        (&["agents"][..], "rimz agents list"),
        (
            &["agents", "--all", "--json"],
            "rimz agents list --all --json",
        ),
        (
            &["agents", "-w", "feat"],
            "rimz agents list --worktree feat",
        ),
        (&["agents", "--yolo"], "rimz agents list"),
        (&["agents", ""], "rimz agents list"),
        (&["agents", "launch", "#auth"], "rimz agents list '#auth'"),
        (&["subagents"], "rimz subagents list"),
        (&["subagents", "--json"], "rimz subagents list --json"),
        (&["subagents", "--keep"], "rimz subagents list"),
        (&["subagents", " "], "rimz subagents list"),
        (&["teams"], "rimz teams list"),
        (&["teams", "--json"], "rimz teams list --json"),
        (&["teams", "--existing"], "rimz teams list"),
        (&["teams", ""], "rimz teams list"),
    ] {
        // Outside any room: the refusal needs no workspace, store, or caller.
        let out = env
            .rimz()
            .current_dir(&env.home_root)
            .args(argv)
            .output()
            .expect("run scene without a verb");
        assert_usage_refusal(&out, list);
    }
    for argv in [
        &["subagents", "--detach"][..],
        &["subagents", "codex", "task", "--detach"],
        &["subagents", "launch", "codex", "task", "--detach"],
        &["subagents", "fanout", "--detach"],
    ] {
        let out = env
            .rimz()
            .current_dir(&env.home_root)
            .args(argv)
            .output()
            .expect("refuse retired subagent detach");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{argv:?}: {stderr}");
        assert!(
            out.stdout.is_empty(),
            "{argv:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(
            stderr.lines().next(),
            Some(
                "error: --detach was removed from `rimz subagents`: a subagent ends with its parent. For a run that outlives you, launch a peer: `rimz agents <spec> \"<prompt>\" --stay false --report=false`"
            ),
            "{argv:?}: {stderr}"
        );
    }
}

/// A refusal is exit 2 with nothing on stdout and the runnable list
/// command on stderr's first line.
fn assert_usage_refusal(out: &std::process::Output, list: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(
        out.stdout.is_empty(),
        "stdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let first = stderr.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("error: ") && first.ends_with(&format!("run `{list}`")),
        "stderr:\n{stderr}"
    );
}

#[test]
fn agents_list_and_show_share_seat_active_time() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    for (id, name, pane, parent) in [
        ("parent", "seat-parent", "%1", None),
        ("child", "seat-child", "%2", Some("parent")),
        ("unknown", "seat-unknown", "%3", None),
    ] {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_name = Some(name.to_owned());
        observation.worktree_path = Some(env.project_root.display().to_string());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane));
        if let Some(parent) = parent {
            observation.launch.parent_agent_id = Some(parent.into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        }
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &observation,
            ))
            .expect("register seat record");
    }
    publish_pane_frame(
        &env,
        &workspace.session_name,
        ["%1", "%2", "%3"]
            .into_iter()
            .map(|pane| list_pane(&workspace.session_name, pane, "claude", &env.project_root))
            .collect(),
    );
    let start = Timestamp::from_second(1_000).unwrap();
    for (id, seconds) in [("parent", 60), ("child", 120)] {
        rimz::store::active_time::record_progress(&env.runtime_paths(), "claude", id, start, 180)
            .unwrap();
        rimz::store::active_time::record_stop(
            &env.runtime_paths(),
            "claude",
            id,
            start + jiff::SignedDuration::from_secs(seconds),
            180,
        )
        .unwrap();
    }
    let listed =
        run_agents_json_command(&env, &workspace.session_name, &["agents", "list", "--all"]);
    let entries = listed["agents"].as_array().expect("listed agents");
    let parent = entries
        .iter()
        .find(|entry| entry["id"] == "parent")
        .expect("listed parent");
    let shown = run_agents_json_command(
        &env,
        &workspace.session_name,
        &["agents", "show", "@seat-parent"],
    );
    assert_eq!(parent["stats"]["active_secs"], 180);
    assert_eq!(
        parent["stats"]["active_secs"],
        shown["agent"]["stats"]["active_secs"]
    );
    let unknown = entries
        .iter()
        .find(|entry| entry["id"] == "unknown")
        .expect("listed unknown");
    assert!(unknown["stats"]["active_secs"].is_null());
    let child = run_agents_json_command(
        &env,
        &workspace.session_name,
        &["agents", "show", "@seat-child"],
    );
    assert_eq!(child["agent"]["stats"]["active_secs"], 120);

    let ended = AgentLifecycleObservation::new(Some("parent".into()), LifecycleSignal::Ended);
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &ended,
        ))
        .expect("end parent");
    let stopped = run_agents_json_command(
        &env,
        &workspace.session_name,
        &["agents", "show", "@seat-parent"],
    );
    assert_eq!(stopped["agent"]["stats"]["active_secs"], 180);
}

#[test]
fn agents_list_filter_selects_children_closed_sessions_and_addresses() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    // `kin` names its parent by the parent's launch id, as a launched
    // subagent records its caller.
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "parent".into(),
                launch_id: Some("launch-parent".into()),
                agent_name: "seat-parent".into(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("launch parent");
    // Each registration is stamped a second after the one before it: the list
    // orders newest first, and two that share a millisecond fall back to
    // pane order.
    let first_registered = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(10);
    for (order, (id, name, pane, parent)) in [
        ("parent", "seat-parent", "%1", None),
        ("child", "seat-child", "%2", Some("parent")),
        ("gone", "seat-gone", "%3", None),
        ("kin", "seat-kin", "%4", Some("launch-parent")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_name = Some(name.to_owned());
        observation.worktree_path = Some(env.project_root.display().to_string());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane));
        if let Some(parent) = parent {
            observation.launch.parent_agent_id = Some(parent.into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        }
        let mut registered = EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        );
        registered.timestamp = first_registered + jiff::SignedDuration::from_secs(order as i64);
        env.store()
            .append_event(&registered)
            .expect("register seat record");
    }
    let ended = AgentLifecycleObservation::new(Some("gone".into()), LifecycleSignal::Ended);
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &ended,
        ))
        .expect("end gone");
    publish_pane_frame(
        &env,
        &workspace.session_name,
        ["%1", "%2", "%4"]
            .into_iter()
            .map(|pane| list_pane(&workspace.session_name, pane, "claude", &env.project_root))
            .collect(),
    );
    let session = workspace.session_name.as_str();
    let list = |filters: &[&str]| {
        let mut args = vec!["agents", "list", "--all"];
        args.extend(filters);
        run_agents_json_command(&env, session, &args)
    };
    assert_agent_ids(&list(&[]), &["parent"]);
    assert_agent_ids(&list(&["--filter", "parent=*"]), &["child", "kin"]);
    assert_agent_ids(
        &list(&["--filter", "parent=@seat-parent"]),
        &["child", "kin"],
    );
    let closed = list(&["--filter", "live=no"]);
    assert_agent_ids(&closed, &["gone"]);
    assert_eq!(closed["agents"][0]["live"], false);
    let both = list(&["--filter", "parent=*,none", "--filter", "live=yes"]);
    let mut ids = both["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .map(|agent| agent["id"].as_str().expect("id"))
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["child", "kin", "parent"], "{both:#}");
    for id in ["child", "kin"] {
        let child = both["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|agent| agent["id"] == id)
            .expect("child row");
        assert_eq!(child["parent"], "@seat-parent", "{child:#}");
        assert!(child.get("sub_agents").is_none(), "{child:#}");
    }

    let quiet = agents_command(
        &env,
        session,
        &[
            "agents",
            "list",
            "--all",
            "--filter",
            "parent=*,none live=*",
            "-q",
        ],
    )
    .output()
    .expect("quiet list");
    assert!(quiet.status.success(), "{quiet:?}");
    let addresses = String::from_utf8(quiet.stdout).expect("utf8");
    let mut resolved = addresses
        .lines()
        .map(|address| {
            run_agents_json_command(&env, session, &["agents", "show", address])["agent"]["id"]
                .as_str()
                .expect("shown id")
                .to_owned()
        })
        .collect::<Vec<_>>();
    resolved.sort_unstable();
    assert_eq!(resolved, ["child", "gone", "kin", "parent"], "{addresses}");

    let none = agents_command(
        &env,
        session,
        &[
            "agents",
            "list",
            "--all",
            "--filter",
            "status=waiting",
            "-q",
        ],
    )
    .output()
    .expect("empty quiet list");
    assert!(none.status.success() && none.stdout.is_empty(), "{none:?}");

    for filter in [
        "",
        "stauts=idle",
        "status",
        "name=\"open",
        "status=idle,",
        "ctx>soon",
        "parent=@",
    ] {
        let out = env
            .rimz()
            .args(["agents", "list", "--filter", filter])
            .output()
            .expect("refused filter");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{filter:?}: {stderr}");
        assert!(stderr.contains(filter), "{filter:?}: {stderr}");
    }
    let help = env
        .rimz()
        .args(["agents", "list", "--filter", "help"])
        .output()
        .expect("filter help");
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("FIELD"));
}

#[test]
fn subagents_list_is_a_preset_over_the_agent_selector() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    // The children name `seat-parent` by its launch id, as a launched
    // subagent records its caller.
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "parent".into(),
                launch_id: Some("launch-parent".into()),
                agent_name: "seat-parent".into(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Tmux, "%1")),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("launch parent");
    let silent_since = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(45);
    for (order, (id, name, pane, parent)) in [
        ("parent", "seat-parent", "%1", None),
        ("other", "seat-other", "%2", None),
        ("quiet", "seat-quiet", "%3", Some("launch-parent")),
        ("kid", "seat-kid", "%4", Some("launch-parent")),
        ("done", "seat-done", "%5", Some("launch-parent")),
        ("stray", "seat-stray", "%6", Some("other")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        observation.agent_name = Some(name.to_owned());
        observation.worktree_path = Some(env.project_root.display().to_string());
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane));
        if let Some(parent) = parent {
            observation.launch.parent_agent_id = Some(parent.into());
            observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
            observation.launch.launch_depth = Some(1);
        }
        let mut registered = EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &observation,
        );
        registered.timestamp = silent_since + jiff::SignedDuration::from_secs(order as i64);
        env.store()
            .append_event(&registered)
            .expect("register seat record");
    }
    // `quiet` started its turn 45 minutes ago and has said nothing since,
    // past the 30-minute stall window; `kid` started one just now.
    for (id, at) in [
        ("quiet", silent_since + jiff::SignedDuration::from_secs(10)),
        ("kid", jiff::Timestamp::now()),
    ] {
        let mut started = EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(id.into()),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        );
        started.timestamp = at;
        env.store().append_event(&started).expect("start turn");
    }
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &AgentLifecycleObservation::new(Some("done".into()), LifecycleSignal::Ended),
        ))
        .expect("end done");
    publish_pane_frame(
        &env,
        &workspace.session_name,
        ["%1", "%2", "%3", "%4", "%6"]
            .into_iter()
            .map(|pane| list_pane(&workspace.session_name, pane, "claude", &env.project_root))
            .collect(),
    );
    let session = workspace.session_name.as_str();
    let caller = [
        (rimz::harness::launch::ENV_AGENT_KIND, "claude"),
        (rimz::harness::launch::ENV_AGENT_ID, "parent"),
    ];
    let subagents = |args: &[&str], as_agent: bool| {
        let mut command = agents_command(&env, session, &[&["subagents", "list"], args].concat());
        if as_agent {
            command.envs(caller);
        }
        let out = command.output().expect("subagents list");
        assert!(out.status.success(), "{out:?}");
        out
    };
    let json = |args: &[&str], as_agent: bool| {
        let out = subagents(&[args, &["--json"]].concat(), as_agent);
        serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("subagents json")
    };
    let names = |rows: &serde_json::Value| {
        let mut names = rows
            .as_array()
            .expect("a bare array")
            .iter()
            .map(|row| row["name"].as_str().expect("name").to_owned())
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    };

    // Parity: each child reads the status `agents list` gives it.
    let shell = json(&[], false);
    assert_eq!(
        names(&shell),
        ["seat-done", "seat-kid", "seat-quiet", "seat-stray"],
        "{shell:#}"
    );
    let agents = run_agents_json_command(
        &env,
        session,
        &[
            "agents",
            "list",
            "--filter",
            "parent=*",
            "--filter",
            "live=yes,no",
        ],
    );
    for row in shell.as_array().expect("rows") {
        let entry = agents["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|agent| agent["name"] == row["name"])
            .unwrap_or_else(|| panic!("{} missing from {agents:#}", row["name"]));
        assert_eq!(row["status"], entry["status"], "{row:#}\n{entry:#}");
        assert_eq!(row["handle"], entry["handle"], "{row:#}\n{entry:#}");
        assert_eq!(row["parent"], entry["parent"], "{row:#}\n{entry:#}");
    }
    let quiet = shell
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "seat-quiet")
        .expect("silent child");
    assert_eq!(quiet["status"], "failed", "{quiet:#}");
    let table = String::from_utf8(subagents(&[], false).stdout).expect("utf-8 table");
    assert!(table.contains("silent 4"), "{table}");

    // Scope: an agent sees its own children, finished ones included, and a
    // `parent` term scopes it like a shell.
    assert_eq!(
        names(&json(&[], true)),
        ["seat-done", "seat-kid", "seat-quiet"]
    );
    assert_eq!(
        names(&json(&["--filter", "live=yes"], true)),
        ["seat-kid", "seat-quiet"]
    );
    assert_eq!(
        names(&json(&["--filter", "parent=*"], true)),
        ["seat-done", "seat-kid", "seat-quiet", "seat-stray"]
    );
    assert!(names(&json(&["--filter", "parent=none"], false)).is_empty());

    // `-q`: every address resolves back to its row's agent.
    let addresses = String::from_utf8(subagents(&["-q"], false).stdout).expect("utf-8");
    let mut resolved = addresses
        .lines()
        .map(|address| {
            run_agents_json_command(&env, session, &["agents", "show", address])["agent"]["id"]
                .as_str()
                .expect("shown id")
                .to_owned()
        })
        .collect::<Vec<_>>();
    resolved.sort_unstable();
    assert_eq!(resolved, ["done", "kid", "quiet", "stray"], "{addresses}");

    let none = subagents(&["--filter", "status=waiting"], false);
    assert!(none.stdout.is_empty(), "{none:?}");
    assert_eq!(
        String::from_utf8_lossy(&none.stderr),
        "No subagent in this room matches the filter\n"
    );
    let none = subagents(&["--filter", "status=waiting", "-q"], false);
    assert!(none.stdout.is_empty() && none.stderr.is_empty(), "{none:?}");
    let help = subagents(&["--filter", "help"], false);
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("FIELD"));
    for filter in ["stauts=idle", "parent=@"] {
        let out = agents_command(&env, session, &["subagents", "list", "--filter", filter])
            .output()
            .expect("refused filter");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{filter:?}: {stderr}");
        assert!(stderr.contains(filter), "{filter:?}: {stderr}");
    }

    // Room down: the refusal `agents list` gives.
    let refusal = |verb: &str| {
        let out = env
            .rimz()
            .args([verb, "list"])
            .output()
            .expect("list without a room");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let down = refusal("subagents");
    assert_ne!(down.0, Some(0), "{down:?}");
    assert_eq!(down, refusal("agents"));
}

fn register_list_agent(
    env: &Env,
    workspace: &rimz::ResolvedWorkspace,
    session_id: &str,
    kind: &str,
    branch: &str,
    pane_raw: &str,
) {
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from(session_id)),
        LifecycleSignal::Registered,
    );
    observation.worktree_path = Some(env.home_root.join(branch).display().to_string());
    observation.worktree_branch = Some(branch.to_owned());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, pane_raw));
    crate::common::wait::stamp_hook_lane(env, &mut observation);
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            workspace.session_name.clone(),
            kind,
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");
}

fn list_pane(
    session_name: &str,
    raw: &str,
    command: &str,
    cwd: &std::path::Path,
) -> rimz::pane::PaneRef {
    rimz::pane::PaneRef {
        pane_id: PaneId::from_parts(MuxName::Tmux, raw),
        session_name: session_name.to_owned(),
        view_id: Some("@0".to_owned()),
        view_kind: Some(ViewKind::Window),
        view_name: Some("room".to_owned()),
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(cwd.display().to_string()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

fn publish_pane_frame(env: &Env, session_name: &str, panes: Vec<rimz::pane::PaneRef>) {
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().expect("runtime dirs");
    let frame =
        rimz::sidebar::frame::assemble_frame(panes, rimz::utils::time::unix_now_ms(), session_name);
    rimz::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame)
        .expect("publish pane frame");
}

fn run_agents_json_command(env: &Env, session_name: &str, args: &[&str]) -> serde_json::Value {
    run_agents_json_command_in(env, session_name, args, None)
}

/// The same call, optionally from inside a channel — the pin that scopes a bare
/// listing, which `Env` scrubs unless a test sets it.
fn run_agents_json_command_in(
    env: &Env,
    session_name: &str,
    args: &[&str],
    channel: Option<&str>,
) -> serde_json::Value {
    let mut command = agents_command(env, session_name, args);
    command.arg("--json");
    if let Some(channel) = channel {
        command.env(rimz::workspace::ENV_CHANNEL, channel);
    }
    let out = command.output().expect("agents json command");
    assert!(
        out.status.success(),
        "agents command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("agents json")
}

/// An agents command against the shimmed live Zellij session.
fn agents_command(env: &Env, session_name: &str, args: &[&str]) -> std::process::Command {
    let trace_log = env.project_root.join(format!("{}.log", args.join("-")));
    let mut command = env.rimz();
    command
        .args(["--mux", "zellij"])
        .args(args)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", trace_log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session_name} [Created 1s ago]\n"),
        );
    command
}

/// Asserts which agents a listing holds, whatever their row order: `expected`
/// is given sorted. Fixtures registered back to back can share a registration
/// millisecond, and the ranking then orders them by pane.
fn assert_agent_ids(json: &serde_json::Value, expected: &[&str]) {
    assert_eq!(json["schema"], 2);
    let mut actual: Vec<&str> = json
        .get("agents")
        .and_then(serde_json::Value::as_array)
        .expect("agent array")
        .iter()
        .map(|agent| agent["id"].as_str().expect("id"))
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, expected, "scoped list returned {json:#}");
}

#[test]
fn run_stream_prints_codex_and_copilot_text_until_terminal_record() {
    for (kind, line) in [
        (
            "codex",
            b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"hello\"}}\n"
                .as_slice(),
        ),
        (
            "copilot",
            b"{\"type\":\"assistant.message\",\"data\":{\"content\":\"hello\"}}\n".as_slice(),
        ),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let transcript = env.runtime_root.join("run-stream.jsonl");
        std::fs::write(&transcript, "").expect("seed transcript");
        let mut record = RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked(kind),
            PermissionMode::Auto,
            "summarize".to_owned(),
            env.project_root.clone(),
        );
        record.status = RunStatus::Running;
        record.transcript_path = Some(transcript.to_string_lossy().into_owned());
        let run_id = record.run_id.clone();
        rimz::harness::run::create(store.paths(), &record).expect("create run");

        let child = env
            .rimz()
            .args([
                "agents",
                "wait",
                run_id.as_str(),
                "--stream",
                "--from-start",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agents wait stream");
        std::thread::sleep(Duration::from_millis(100));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .expect("open transcript")
            .write_all(line)
            .expect("append transcript");
        let mut terminal = rimz::harness::run::load(store.paths(), &run_id).expect("load run");
        terminal.status = RunStatus::Completed;
        terminal.last_message = Some("hello".to_owned());
        terminal.updated_at = Timestamp::now();
        terminal.completed_at = Some(terminal.updated_at);
        rimz::harness::run::create(store.paths(), &terminal).expect("write terminal");

        let out = child.wait_with_output().expect("wait agents stream");
        assert!(
            out.status.success(),
            "{kind} agents wait --stream failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n", "{kind}");
    }
}

#[test]
fn run_stream_json_polls_transcript_until_terminal_record() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let transcript = env.runtime_root.join("run-stream-json.jsonl");
    std::fs::write(&transcript, "").expect("seed transcript");
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        env.project_root.clone(),
    );
    record.status = RunStatus::Running;
    record.transcript_path = Some(transcript.to_string_lossy().into_owned());
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");

    let child = env
        .rimz()
        .args([
            "agents",
            "wait",
            run_id.as_str(),
            "--stream",
            "--json",
            "--from-start",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn agents wait stream");
    std::thread::sleep(Duration::from_millis(100));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .expect("open transcript")
        .write_all(
            b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"hello\"}}\n",
        )
        .expect("append transcript");
    let mut terminal = rimz::harness::run::load(store.paths(), &run_id).expect("load run");
    terminal.status = RunStatus::Completed;
    terminal.last_message = Some("hello".to_owned());
    terminal.updated_at = Timestamp::now();
    terminal.completed_at = Some(terminal.updated_at);
    rimz::harness::run::create(store.paths(), &terminal).expect("write terminal");

    let out = child.wait_with_output().expect("wait agents stream");
    assert!(
        out.status.success(),
        "agents wait --stream --json failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("ndjson line"))
        .collect::<Vec<_>>();
    assert_eq!(lines[0], json!({ "event": "message", "text": "hello" }));
    assert_eq!(
        lines.last().unwrap(),
        &json!({ "event": "end", "status": "completed", "last_message": "hello" })
    );
}

#[test]
fn run_stream_timeout_stops_watching_without_timing_out_run() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "summarize".to_owned(),
        env.project_root.clone(),
    );
    record.status = RunStatus::Running;
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");

    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            run_id.as_str(),
            "--stream",
            "--timeout",
            "0s",
        ])
        .output()
        .expect("spawn agents wait stream timeout");
    assert_eq!(
        out.status.code(),
        Some(124),
        "agents wait stream timeout should exit 124 without marking the run terminal\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let loaded = rimz::harness::run::load(store.paths(), &run_id).expect("load run");
    assert_eq!(loaded.status, RunStatus::Running);
}

fn create_running_named_run(env: &Env, store: &rimz::Store, name: &str) -> RunRecord {
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        format!("task for {name}"),
        env.project_root.clone(),
    );
    record.agent_name = Some(name.to_owned());
    record.status = RunStatus::Running;
    rimz::harness::run::create(store.paths(), &record).expect("create running run");
    record
}

fn write_run_status(store: &rimz::Store, record: &mut RunRecord, status: RunStatus) {
    record.status = status;
    record.updated_at = Timestamp::now();
    record.completed_at = status.is_terminal().then_some(record.updated_at);
    rimz::harness::run::create(store.paths(), record).expect("write run status");
}

fn create_finished_subagent(
    env: &Env,
    store: &rimz::Store,
) -> (RunRecord, AgentKind, AgentSessionId) {
    let workspace = env.resolve_workspace(&env.project_root);
    let parent_kind = AgentKind::new_unchecked("claude");
    let parent_id = AgentSessionId::from("parent-session");
    let parent_launch_id = AgentSessionId::from("parent-launch");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &parent_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: parent_id.clone(),
                launch_id: Some(parent_launch_id.clone()),
                agent_name: "parent".to_owned(),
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
        .expect("seed subagent parent");

    let child_kind = AgentKind::new_unchecked("codex");
    let child_id = AgentSessionId::from("child-session");
    let child_launch_id = AgentSessionId::from("child-launch");
    let mut record = RunRecord::new(
        workspace.workspace_id.clone(),
        child_kind.clone(),
        PermissionMode::Auto,
        "inspect the wait path".to_owned(),
        env.project_root.clone(),
    );
    record.agent_id = Some(child_id.clone());
    record.agent_name = Some("quiet-fox".to_owned());
    record.subagent = true;
    record.last_message = Some("durable child answer\n".to_owned());
    record.status = RunStatus::Completed;
    record.completed_at = Some(record.updated_at);
    rimz::harness::run::create(store.paths(), &record).expect("create completed subagent run");

    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &child_kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: child_id.clone(),
                launch_id: Some(child_launch_id),
                agent_name: "quiet-fox".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    parent_agent_id: Some(parent_id),
                    parent_agent_kind: Some(parent_kind.clone()),
                    launch_depth: Some(1),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: Some(record.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some(record.prompt.clone()),
                description: None,
            },
        ))
        .expect("seed completed subagent");
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            child_kind.as_str(),
            "Stop",
            &AgentLifecycleObservation::new(
                Some(child_id.clone()),
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
        ))
        .expect("settle completed subagent");
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            workspace.session_name,
            child_kind.as_str(),
            "SessionEnd",
            &AgentLifecycleObservation::new(Some(child_id.clone()), LifecycleSignal::Ended),
        ))
        .expect("end completed subagent");
    let child = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("read completed subagent")
        .agents
        .into_iter()
        .find(|agent| agent.agent_id == child_id)
        .expect("completed subagent remains in audit history");
    assert!(child.ended_at.is_some());

    (record, parent_kind, parent_launch_id)
}

fn register_running_wait_agent(env: &Env, store: &rimz::Store, name: &str, session_id: &str) {
    let workspace = env.resolve_workspace(&env.project_root);
    let agent_id = AgentSessionId::from(session_id);
    let mut registered =
        AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Registered);
    registered.agent_name = Some(name.to_owned());
    registered.worktree_path = Some(env.project_root.display().to_string());
    crate::common::wait::stamp_hook_lane(env, &mut registered);
    registered.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_11"));
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionStart",
            &registered,
        ))
        .expect("register wait agent");
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(agent_id),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ))
        .expect("start wait agent turn");
}

#[cfg(target_os = "linux")]
fn end_wait_agent(env: &Env, store: &rimz::Store, session_id: &str) {
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            workspace.session_name,
            "codex",
            "SessionEnd",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from(session_id)),
                LifecycleSignal::Ended,
            ),
        ))
        .expect("end wait agent");
}

/// Watches the runs directory for a spawned `agents wait` resolving its
/// targets. The command reads one snapshot, then lists the run records while
/// resolving each reference against it, so its first open of the directory
/// proves every agent live now is already resolved; one removed after that
/// is seen gone only by the polls. Linux-only: kqueue reports no opens.
#[cfg(target_os = "linux")]
struct WaitResolutionWatch {
    _watcher: notify::RecommendedWatcher,
    events: std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
}

#[cfg(target_os = "linux")]
impl WaitResolutionWatch {
    /// Arm before spawning the wait, after the fixture's last run write.
    fn arm(store: &rimz::Store) -> Self {
        use notify::Watcher as _;
        let (tx, events) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(tx).expect("create runs watcher");
        watcher
            .watch(&store.paths().runs_dir, notify::RecursiveMode::NonRecursive)
            .expect("watch runs directory");
        Self {
            _watcher: watcher,
            events,
        }
    }

    fn wait_resolved(&self, child: &mut std::process::Child) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self
                .events
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(Ok(event))
                    if matches!(
                        event.kind,
                        notify::EventKind::Access(notify::event::AccessKind::Open(_))
                    ) =>
                {
                    return;
                }
                Ok(result) => {
                    result.expect("runs watcher event");
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(err) => panic!("runs watcher closed: {err}"),
            }
            assert!(
                child.try_wait().expect("poll wait").is_none(),
                "wait exited before resolving its targets"
            );
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the wait to resolve its targets"
            );
        }
    }
}

#[test]
fn wait_single_run_prints_full_human_output_and_terminal_exit() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = create_running_named_run(&env, &store, "swift-otter");
    record.last_message = Some("finished review\n".to_owned());
    record.failure_tail = Some("review failed".to_owned());
    record.transcript_path = Some("/tmp/swift-otter.jsonl".to_owned());
    write_run_status(&store, &mut record, RunStatus::VerifyFailed);

    let out = env
        .rimz()
        .args(["agents", "wait", record.run_id.as_str()])
        .output()
        .expect("wait for one run");

    assert_eq!(out.status.code(), Some(123));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "finished review\n");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("rimz: run verify failed (exit 123)"));
    assert!(stderr.contains("review failed"));
    assert!(stderr.contains("transcript: /tmp/swift-otter.jsonl"));
}

#[test]
fn wait_single_run_json_prints_keyed_entry() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = create_running_named_run(&env, &store, "swift-otter");
    record.last_message = Some("done".to_owned());
    record.cost_usd = Some(0.42);
    write_run_status(&store, &mut record, RunStatus::Completed);

    let out = env
        .rimz()
        .args(["agents", "wait", record.run_id.as_str(), "--json"])
        .output()
        .expect("wait for one JSON run");

    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("wait result map");
    let entries = json.as_object().expect("keyed wait entries");
    assert_eq!(entries.len(), 1);
    let entry = &entries[record.run_id.as_str()];
    assert_eq!(entry["status"], "completed");
    assert_eq!(entry["exit"], 0);
    assert_eq!(entry["last_message"], "done");
    assert_eq!(entry["cost"], 0.42);
    assert!(entry.get("run_id").is_none());
    assert!(entry.get("prompt").is_none());
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 1);
}

#[test]
fn subagent_report_publishes_response_files_in_host_and_sandbox_views() {
    for isolation in ["host", "scoped"] {
        for message in [Some("first\n\nlast"), Some("answer\n"), Some(""), None] {
            let env = Env::new();
            env.record(&env.project_root);
            let store = env.store();
            let (mut record, _, parent_id) = create_finished_subagent(&env, &store);
            record.last_message = message.map(str::to_owned);
            rimz::harness::run::create(store.paths(), &record).expect("seed response");
            let config = env.rimz_home();
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(
                config.join("config.toml"),
                format!("[agents]\nisolation = \"{isolation}\"\n"),
            )
            .unwrap();
            let request = json!({"workspace_id": env.workspace_id, "parent_agent_id": parent_id});
            let host_path = rimz::harness::run::response_path(store.paths(), &record).unwrap();
            let reader_dir = host_path.parent().unwrap();
            if isolation == "host" && message == Some("first\n\nlast") {
                std::fs::create_dir_all(reader_dir.parent().unwrap()).unwrap();
                std::fs::write(reader_dir, "blocked output directory").unwrap();
                let output = env
                    .rimz()
                    .args([
                        "agents",
                        "subagent-digest",
                        "--request",
                        &request.to_string(),
                    ])
                    .output()
                    .unwrap();
                assert!(!output.status.success());
                assert!(store.list_messages().unwrap().is_empty());
                assert!(
                    rimz::harness::run::load(store.paths(), &record.run_id)
                        .unwrap()
                        .report_message_id
                        .is_none()
                );
                std::fs::remove_file(reader_dir).unwrap();
            }
            let output = env
                .rimz()
                .args([
                    "agents",
                    "subagent-digest",
                    "--request",
                    &request.to_string(),
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let messages = store.list_messages().expect("queued report");
            assert_eq!(messages.len(), 1);
            let report = &messages[0].text;
            assert!(report.contains("task: \"inspect the wait path\""));
            if let Some(message) = message.filter(|message| !message.is_empty()) {
                let expected = if message.ends_with('\n') {
                    message.to_owned()
                } else {
                    format!("{message}\n")
                };
                assert_eq!(std::fs::read_to_string(&host_path).unwrap(), expected);
                let lines = if message == "first\n\nlast" {
                    "3 lines"
                } else {
                    "1 line"
                };
                assert!(
                    report.contains(&format!(
                        "response: {} (<1k tokens, {lines})",
                        host_path.display()
                    )),
                    "{report}"
                );
                assert!(!report.contains(message));
            } else {
                assert!(!host_path.exists());
                assert!(report.contains("no response"));
            }
            let reloaded = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
            assert_eq!(
                reloaded.report_message_id.as_ref(),
                Some(&messages[0].message_id)
            );
            assert_eq!(reloaded.joined_at, None);
        }
    }
}

#[test]
fn completed_subagent_wait_prints_the_durable_result_after_the_child_ends() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (mut record, parent_kind, parent_launch_id) = create_finished_subagent(&env, &store);
    record.status = RunStatus::Running;
    record.completed_at = None;
    rimz::harness::run::create(store.paths(), &record).unwrap();
    for event in ["UserPromptSubmit", "Stop", "SessionEnd"] {
        let mut hook = env.hook_command("codex");
        hook.env(rimz::harness::launch::ENV_RUN_ID, record.run_id.as_str());
        let output = env.spawn_payload(hook, &json!({"hook_event_name": event, "session_id": "child-session", "prompt": "inspect the wait path"}).to_string()).wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        env.drain_hooks();
    }

    let out = env
        .rimz()
        .args(["subagents", "wait", "quiet-fox"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
        .env(
            rimz::harness::launch::ENV_AGENT_ID,
            parent_launch_id.as_str(),
        )
        .output()
        .expect("wait for completed subagent");

    assert!(
        out.status.success(),
        "completed subagent wait failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The parent gets the report's row for the answer, not the answer itself.
    let response = rimz::harness::run::response_path(store.paths(), &record).unwrap();
    let summary = rimz::disk::summary::FileSummary::measure(&response).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("- @quiet-fox: completed in ")
            && stdout.ends_with(&format!(
                ", task: \"inspect the wait path\", response: {} ({})\n",
                response.display(),
                summary.label()
            )),
        "{stdout}"
    );
    assert!(out.stderr.is_empty());

    let out = env
        .rimz()
        .args(["subagents", "wait", "quiet-fox", "--json"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
        .env(
            rimz::harness::launch::ENV_AGENT_ID,
            parent_launch_id.as_str(),
        )
        .output()
        .expect("wait for completed subagent JSON");

    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("subagent wait map");
    assert!(json["quiet-fox"].get("last_message").is_none(), "{json}");
    assert_eq!(json["quiet-fox"]["response_path"], json!(response));
    assert_eq!(json["quiet-fox"]["status"], "completed");

    for args in [
        vec!["subagents", "wait"],
        vec!["subagents", "wait", "--any"],
    ] {
        let out = env
            .rimz()
            .args(args)
            .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
            .env(
                rimz::harness::launch::ENV_AGENT_ID,
                parent_launch_id.as_str(),
            )
            .output()
            .expect("reject nameless subagent wait");

        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("needs at least one child name"), "{stderr}");
        assert!(stderr.contains("quiet-fox"), "{stderr}");
        assert!(stderr.contains("rimz subagents list"), "{stderr}");
    }
}

/// A launch's `--wait` is the launcher's join: it prints the petname, then a still-running
/// line for the child, still at work, and exits 75 at once instead of blocking.
#[cfg(unix)]
#[test]
fn a_launch_wait_prints_the_petname_then_a_still_running_line() {
    let (output, env) = launch_waiting_subagents(false);
    assert_launch_wait_defers(&output, &env, 1);
}

#[cfg(unix)]
#[test]
fn a_fanout_wait_prints_each_petname_then_a_still_running_line_per_child() {
    let (output, env) = launch_waiting_subagents(true);
    assert_launch_wait_defers(&output, &env, 2);
}

#[cfg(unix)]
fn launch_waiting_subagents(fanout: bool) -> (std::process::Output, Env) {
    let env = Env::new();
    env.install_agent_hooks("codex");
    trust_codex_preflight_hooks(&env);
    trust_codex_project(&env, &env.project_root);
    std::fs::write(
        env.project_root.join("tasks.json"),
        r#"[{"profile":"codex","prompt":"audit the parser"},{"profile":"codex","prompt":"audit the lexer"}]"#,
    )
    .expect("write fanout tasks");
    let agent_bin = write_failing_agent_shim(&env, "codex", 1);
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).expect("record room");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("parent-session"),
                launch_id: Some(AgentSessionId::from("parent-launch")),
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .expect("seed the parent");
    seed_live_zellij_room(
        store.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.project_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").expect("write presence fixture");
    let trace = env.project_root.join("launch-wait.log");
    let mut command = env.rimz();
    command.args(["--mux", "zellij", "subagents"]);
    if fanout {
        command.args(["fanout", "tasks.json", "--wait=1m"]);
    } else {
        command.args(["codex", "audit the parser", "--wait=1m"]);
    }
    command
        .current_dir(&env.project_root)
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "parent-launch")
        .env("SHELL", shell)
        .env("PATH", path_with_front(&agent_bin))
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
        .env("RIMZ_PRESENCE_PLUGIN", presence)
        .env("ZELLIJ_PANE_ID", "2")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        );
    let binder = bind_child_panes(&store, &trace, &workspace.session_name);
    let output = command.bounded_output().expect("launch with --wait");
    assert_eq!(
        output.status.code(),
        Some(75),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    drop(binder);
    (output, env)
}

#[cfg(unix)]
fn assert_launch_wait_defers(output: &std::process::Output, env: &Env, children: usize) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(75), "{stdout}{stderr}");
    let mut records = rimz::harness::run::list(env.store().paths()).expect("list child runs");
    records.sort_by_key(|record| record.started_at);
    assert_eq!(records.len(), children, "{records:?}");
    let names = records
        .iter()
        .map(|record| record.agent_name.clone().expect("a minted petname"))
        .collect::<Vec<_>>();
    let lines = stdout.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2 * children, "{stdout}");
    assert_eq!(lines[..children], names, "{stdout}");
    for (line, name) in lines[children..].iter().zip(&names) {
        let rest = line
            .strip_prefix(&format!("- @{name}: still running ("))
            .unwrap_or_else(|| panic!("{line}"));
        assert!(
            rest.ends_with(" so far); it will be in your report"),
            "{line}"
        );
    }
    assert!(!stderr.contains("timed out"), "{stderr}");
    for record in &records {
        assert!(!record.status.is_terminal(), "{record:?}");
        assert!(record.joined_at.is_none(), "{record:?}");
    }
}

/// A launcher's join on a settled `--stay false` run that reports to it, after the run's session
/// ended and its row left the live snapshot, prints the report row and claims the answer, as
/// the join did while the run ran.
#[test]
fn a_launchers_join_on_an_ended_background_run_prints_its_report_row() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (finished, parent_kind, parent_launch_id) = create_finished_subagent(&env, &store);
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            parent_kind.as_str(),
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("parent-session")),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ))
        .expect("start parent turn");
    let kind = AgentKind::new_unchecked("codex");
    let session = AgentSessionId::from("bg-session");
    let launch = AgentSessionId::from("bg-launch");
    let mut record = RunRecord::new(
        workspace.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Auto,
        "audit the migration".to_owned(),
        env.project_root.clone(),
    );
    record.agent_name = Some("calm-otter".to_owned());
    record.launch_id = Some(launch.clone());
    record.last_message = Some("background answer\n".to_owned());
    rimz::harness::run::create(store.paths(), &record).expect("create background run");
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: session.clone(),
                launch_id: Some(launch),
                agent_name: "calm-otter".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    launched_by: Some(Box::new(rimz::agents::LaunchedBy {
                        kind: parent_kind.clone(),
                        agent_id: parent_launch_id.clone(),
                    })),
                    ..LaunchParams::default()
                },
                state: AgentLaunchState::Bound,
                run_id: Some(record.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some(record.prompt.clone()),
                description: None,
            },
        ))
        .expect("seed background run's agent");
    let join = || {
        env.rimz()
            .args(["agents", "wait", "calm-otter"])
            .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
            .env(
                rimz::harness::launch::ENV_AGENT_ID,
                parent_launch_id.as_str(),
            )
            .output()
            .expect("join the background run")
    };
    let running = join();
    assert_eq!(running.status.code(), Some(75), "{running:?}");
    for event in ["UserPromptSubmit", "Stop", "SessionEnd"] {
        let mut hook = env.hook_command("codex");
        hook.env(rimz::harness::launch::ENV_RUN_ID, record.run_id.as_str());
        let output = env.spawn_payload(hook, &json!({"hook_event_name": event, "session_id": "bg-session", "prompt": "audit the migration"}).to_string()).wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        env.drain_hooks();
    }
    let record = rimz::harness::run::load(store.paths(), &record.run_id).expect("reload run");
    assert!(record.status.is_terminal(), "{:?}", record.status);
    // The wrapper closes a settled run's pane, and its row ends and leaves the live snapshot.
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            kind.as_str(),
            "SessionEnd",
            &AgentLifecycleObservation::new(Some(session.clone()), LifecycleSignal::Ended),
        ))
        .expect("end the background run's session");
    assert!(
        !store
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.agent_id == session)
    );

    let out = join();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("- @calm-otter: completed in "),
        "a settled run joins like a running one, as a report row: {stdout}"
    );
    let response = rimz::harness::run::response_path(store.paths(), &record).unwrap();
    let summary = rimz::disk::summary::FileSummary::measure(&response).unwrap();
    assert!(
        stdout.starts_with("- @calm-otter: completed in ")
            && stdout.ends_with(&format!(
                ", task: \"audit the migration\", response: {} ({})\n",
                response.display(),
                summary.label()
            )),
        "{stdout}"
    );
    assert!(out.stderr.is_empty(), "{out:?}");
    let record = rimz::harness::run::load(store.paths(), &record.run_id).expect("reload run");
    assert!(
        record.joined_at.is_some(),
        "the launcher's join claims the printed row"
    );
    assert!(
        rimz::harness::run::load(store.paths(), &finished.run_id)
            .expect("reload subagent run")
            .joined_at
            .is_none()
    );
}

#[test]
fn wait_rechecks_parent_turn_before_each_printed_result() {
    assert_wait_rechecks_parent_turn(false);
}

#[test]
fn wait_rechecks_parent_rest_certificate_before_each_printed_result() {
    assert_wait_rechecks_parent_turn(true);
}

fn assert_wait_rechecks_parent_turn(settle_without_hook: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (attended, parent_kind, parent_launch_id) = create_finished_subagent(&env, &store);
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            parent_kind.as_str(),
            "UserPromptSubmit",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("parent-session")),
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ))
        .expect("start parent turn");
    assert!(
        store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .expect("read active parent")
            .agents
            .iter()
            .find(|agent| agent.launch_id.as_ref() == Some(&parent_launch_id))
            .expect("parent remains in projection")
            .holds_open_turn()
    );
    let mut unattended = create_running_named_run(&env, &store, "late-child");
    unattended.subagent = true;
    unattended.last_message = Some("late child answer\n".to_owned());
    write_run_status(&store, &mut unattended, RunStatus::Running);

    let mut child = env
        .rimz()
        .args([
            "agents",
            "wait",
            attended.run_id.as_str(),
            unattended.run_id.as_str(),
            "--timeout",
            "15s",
        ])
        .env(rimz::harness::launch::ENV_AGENT_KIND, parent_kind.as_str())
        .env(
            rimz::harness::launch::ENV_AGENT_ID,
            parent_launch_id.as_str(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wait during parent turn");

    // The first join proves this process reached its print decision while
    // the parent was active; a startup delay cannot satisfy the regression.
    let deadline = Instant::now() + Duration::from_secs(10);
    while rimz::harness::run::load(store.paths(), &attended.run_id)
        .expect("read attended join")
        .joined_at
        .is_none()
    {
        assert!(child.try_wait().expect("poll wait").is_none());
        assert!(Instant::now() < deadline, "first result was not joined");
        std::thread::sleep(Duration::from_millis(25));
    }
    if settle_without_hook {
        let at = Timestamp::now();
        let mut context = AgentContext::new(parent_kind.as_str(), at);
        context.settle = Some(rimz::agents::TurnSettle::new(
            at,
            rimz::agents::TurnSettleOutcome::Complete,
        ));
        rimz::store::agent_context::write_record(
            &env.runtime_paths(),
            &rimz::agents::context::record::AgentContextRecord::new(
                parent_kind.as_str(),
                "parent-session",
                context,
            ),
        )
        .expect("settle parent turn without a Stop hook");
    } else {
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                &workspace.session_name,
                parent_kind.as_str(),
                "Stop",
                &AgentLifecycleObservation::new(
                    Some(AgentSessionId::from("parent-session")),
                    LifecycleSignal::TurnEnded {
                        errored: false,
                        parked_on_background: false,
                        turn_id: None,
                    },
                ),
            ))
            .expect("end parent turn while wait is pending");
    }
    assert!(
        !store
            .snapshot_cached()
            .expect("read resting parent")
            .agents
            .iter()
            .find(|agent| agent.launch_id.as_ref() == Some(&parent_launch_id))
            .expect("parent remains in projection")
            .holds_open_turn()
    );
    write_run_status(&store, &mut unattended, RunStatus::Completed);

    let out = child.wait_with_output().expect("collect wait results");
    assert!(out.status.success(), "wait failed: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("durable child answer"), "{stdout}");
    assert!(stdout.contains("late child answer"), "{stdout}");
    assert!(
        rimz::harness::run::load(store.paths(), &attended.run_id)
            .expect("reload attended result")
            .joined_at
            .is_some()
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &unattended.run_id)
            .expect("reload unattended result")
            .joined_at,
        None,
        "a result printed after the parent turn ends must remain available to the digest"
    );
}

#[test]
fn wait_multi_blocks_until_all_terminal() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");

    let child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn multi-target wait");
    std::thread::sleep(Duration::from_millis(100));
    write_run_status(&store, &mut otter, RunStatus::Completed);
    std::thread::sleep(Duration::from_millis(600));
    write_run_status(&store, &mut fox, RunStatus::Completed);

    let out = child
        .wait_with_output()
        .expect("wait for multi-target wait");
    assert!(
        out.status.success(),
        "multi-target wait failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "--- swift-otter (completed) ---\n\n--- quiet-fox (completed) ---\n\n"
    );
}

#[test]
fn wait_multi_exits_with_first_failed_code() {
    let env = Env::new();
    let store = env.store();
    let mut completed = create_running_named_run(&env, &store, "swift-otter");
    let mut failed = create_running_named_run(&env, &store, "quiet-fox");

    let child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn failed multi-target wait");
    std::thread::sleep(Duration::from_millis(100));
    write_run_status(&store, &mut completed, RunStatus::Completed);
    write_run_status(&store, &mut failed, RunStatus::Failed);

    let out = child.wait_with_output().expect("wait for failed join");
    assert_eq!(
        out.status.code(),
        Some(1),
        "failed join returned wrong status\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wait_multi_json_emits_labeled_map() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");

    let child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn JSON multi-target wait");
    std::thread::sleep(Duration::from_millis(100));
    write_run_status(&store, &mut otter, RunStatus::Completed);
    write_run_status(&store, &mut fox, RunStatus::Completed);

    let out = child.wait_with_output().expect("wait for JSON join");
    assert!(out.status.success());
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("labeled wait result map");
    assert_eq!(result.as_object().map(serde_json::Map::len), Some(2));
    assert_eq!(result["swift-otter"]["status"], "completed");
    assert_eq!(result["swift-otter"]["exit"], 0);
    assert_eq!(result["quiet-fox"]["status"], "completed");
    assert_eq!(result["quiet-fox"]["exit"], 0);
}

#[test]
fn wait_preserves_typed_references_and_deduplicates() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut run = create_running_named_run(&env, &store, "swift-otter");
    write_run_status(&store, &mut run, RunStatus::Completed);
    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            run.run_id.as_str(),
            "swift-otter",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result[run.run_id.as_str()]["name"], "swift-otter");
    assert_eq!(result["swift-otter"]["status"], "completed");
    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            run.run_id.as_str(),
            run.run_id.as_str(),
            "--json",
        ])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        result.as_object().map(serde_json::Map::len),
        Some(1),
        "duplicate refs become a single wait"
    );
    assert_eq!(result[run.run_id.as_str()]["status"], "completed");
}

#[test]
fn wait_agent_timeout_keeps_typed_address_name_and_reason() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let mut registered = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-never-started")),
        LifecycleSignal::Registered,
    );
    registered.agent_name = Some("quiet-fox".to_owned());
    registered.worktree_path = Some(env.project_root.display().to_string());
    crate::common::wait::stamp_hook_lane(&env, &mut registered);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionStart",
            &registered,
        ))
        .unwrap();
    let out = env
        .rimz()
        .args(["agents", "wait", "@codex#root", "--timeout", "1s", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["@codex#root"]["name"], "quiet-fox");
    assert_eq!(result["@codex#root"]["reason"], "no turn started");
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.matches("no turn started").count(), 1, "{err}");
}

#[test]
fn wait_settled_agent_keeps_typed_address_in_json_and_headers() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    register_running_wait_agent(&env, &store, "quiet-fox", "sess-settled");
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "Stop",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-settled")),
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
        ))
        .unwrap();
    for json in [true, false] {
        let mut command = env.rimz();
        command.args([
            "agents",
            "wait",
            "@codex#root",
            "quiet-fox",
            "--timeout",
            "0s",
        ]);
        if json {
            command.arg("--json");
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        if json {
            let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["@codex#root"]["name"], "quiet-fox");
            assert_eq!(result["quiet-fox"]["status"], "completed");
        } else {
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(text.contains("--- @codex#root (completed) ---"), "{text}");
        }
    }
}

#[test]
fn wait_subagent_keeps_typed_name() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (_, kind, parent) = create_finished_subagent(&env, &store);
    let out = env
        .rimz()
        .args(["subagents", "wait", "@quiet-fox", "--any", "--json"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, kind.as_str())
        .env(rimz::harness::launch::ENV_AGENT_ID, parent.as_str())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["@quiet-fox"]["name"], "quiet-fox");
}

#[test]
fn wait_stream_run_reports_its_agents_blocker() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let mut registered = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-stream-wait")),
        LifecycleSignal::Registered,
    );
    registered.agent_name = Some("quiet-fox".to_owned());
    registered.worktree_path = Some(env.project_root.display().to_string());
    crate::common::wait::stamp_hook_lane(&env, &mut registered);
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            &workspace.session_name,
            "codex",
            "SessionStart",
            &registered,
        ))
        .unwrap();
    let record = create_running_named_run(&env, &store, "quiet-fox");
    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            record.run_id.as_str(),
            "--stream",
            "--json",
            "--timeout",
            "1s",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.matches("waiting on ").count(), 1, "{err}");
    assert!(err.contains("timed out: no turn started"), "{err}");
}

#[test]
fn wait_run_ignores_reason_read_error() {
    assert_run_wait_ignores_reason_read_error(false);
}

#[test]
fn wait_stream_run_ignores_reason_read_error() {
    assert_run_wait_ignores_reason_read_error(true);
}

fn assert_run_wait_ignores_reason_read_error(stream: bool) {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut record = create_running_named_run(&env, &store, "quiet-fox");
    // Run as an agent, so the wait's queued-message check meets the read
    // error too and skips its poll rather than failing the wait.
    crate::common::wait::register_calling_agent(&env);
    std::fs::create_dir_all(&store.paths().messages_dir).unwrap();
    std::fs::write(
        store.paths().messages_dir.join("messages.jsonl"),
        "invalid\n",
    )
    .unwrap();
    assert!(store.list_messages().is_err());
    for status in [RunStatus::Running, RunStatus::Completed] {
        write_run_status(&store, &mut record, status);
        let mut command = crate::common::wait::agent_wait(&env);
        command.args([
            "agents",
            "wait",
            record.run_id.as_str(),
            "--json",
            "--timeout",
            "1s",
        ]);
        if stream {
            command.arg("--stream");
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(if status.is_terminal() { 0 } else { 124 }),
            "{output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("reading agent snapshot"), "{stderr}");
        assert!(!stderr.contains("timed out:"), "{stderr}");
        if !stream {
            let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            if status.is_terminal() {
                assert_eq!(result[record.run_id.as_str()]["status"], "completed");
            } else {
                assert_eq!(result[record.run_id.as_str()]["status"], "timed_out");
                assert!(result[record.run_id.as_str()].get("reason").is_none());
            }
        }
    }
}

#[test]
fn wait_multi_json_reports_failed_entry_and_exit() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut completed = create_running_named_run(&env, &store, "swift-otter");
    let mut failed = create_running_named_run(&env, &store, "quiet-fox");
    write_run_status(&store, &mut completed, RunStatus::Completed);
    failed.failure_tail = Some("review failed".to_owned());
    write_run_status(&store, &mut failed, RunStatus::Failed);

    let out = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--json"])
        .output()
        .expect("run failed JSON join");

    assert_eq!(out.status.code(), Some(1));
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("failed wait result map");
    assert_eq!(result["swift-otter"]["status"], "completed");
    assert_eq!(result["quiet-fox"]["status"], "failed");
    assert_eq!(result["quiet-fox"]["exit"], 1);
    assert_eq!(result["quiet-fox"]["error"], "review failed");
}

#[test]
fn wait_any_prints_first_finisher_and_leaves_rest_running() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");

    let child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--any"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn first-finisher wait");
    std::thread::sleep(Duration::from_millis(100));
    write_run_status(&store, &mut fox, RunStatus::Completed);

    let out = child.wait_with_output().expect("wait for first finisher");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "--- quiet-fox (completed) ---\n\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "--- quiet-fox (completed) ---\nrimz: run completed but no final assistant message was extracted\n"
    );
    let other = rimz::harness::run::load(store.paths(), &otter.run_id).expect("load other run");
    assert_eq!(other.status, RunStatus::Running);
}

#[test]
fn wait_any_json_prints_winner_map() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");
    write_run_status(&store, &mut fox, RunStatus::Completed);

    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            "swift-otter",
            "quiet-fox",
            "--any",
            "--json",
        ])
        .output()
        .expect("run JSON first-finisher wait");

    assert!(out.status.success());
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("winner wait result map");
    assert_eq!(result.as_object().map(serde_json::Map::len), Some(1));
    assert_eq!(result["quiet-fox"]["status"], "completed");
    assert_eq!(result["quiet-fox"]["exit"], 0);
    let other = rimz::harness::run::load(store.paths(), &otter.run_id).expect("load other run");
    assert_eq!(other.status, RunStatus::Running);
}

#[test]
fn wait_any_first_finisher_failure_is_nonzero() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");

    let child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--any"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn failing first-finisher wait");
    std::thread::sleep(Duration::from_millis(100));
    write_run_status(&store, &mut fox, RunStatus::Failed);

    let out = child
        .wait_with_output()
        .expect("wait for failed first finisher");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "--- quiet-fox (failed) ---\n\n"
    );
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("--- quiet-fox (failed) ---\n"));
}

#[test]
fn wait_any_same_poll_selects_first_input_reference() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut otter = create_running_named_run(&env, &store, "swift-otter");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");
    write_run_status(&store, &mut otter, RunStatus::Completed);
    write_run_status(&store, &mut fox, RunStatus::Failed);

    let out = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--any"])
        .output()
        .expect("wait on same-poll terminals");

    assert!(out.status.success(), "first input exit code must win");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "--- swift-otter (completed) ---\n\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "--- swift-otter (completed) ---\nrimz: run completed but no final assistant message was extracted\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wait_single_disappearing_agent_returns_resolution_error() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    register_running_wait_agent(&env, &store, "swift-otter", "sess-wait-single");
    let resolution = WaitResolutionWatch::arm(&store);

    let mut child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "--timeout", "3s"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn single agent wait");
    resolution.wait_resolved(&mut child);
    end_wait_agent(&env, &store, "sess-wait-single");

    let out = child
        .wait_with_output()
        .expect("wait for disappearing agent");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no agent matches target `swift-otter`"),
        "{stderr}"
    );
    assert!(!stderr.contains("swift-otter: agent disappeared while waiting"));
}

#[cfg(target_os = "linux")]
#[test]
fn wait_multi_disappearing_agent_records_failed_entry_and_diagnostic() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    register_running_wait_agent(&env, &store, "swift-otter", "sess-wait-multi");
    let mut fox = create_running_named_run(&env, &store, "quiet-fox");
    let resolution = WaitResolutionWatch::arm(&store);

    let mut child = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn multi agent wait");
    resolution.wait_resolved(&mut child);
    end_wait_agent(&env, &store, "sess-wait-multi");
    write_run_status(&store, &mut fox, RunStatus::Completed);

    let out = child
        .wait_with_output()
        .expect("wait for disappearing join");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "swift-otter: agent disappeared while waiting\n"
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("wait result map");
    assert_eq!(json["swift-otter"]["status"], "failed");
    assert_eq!(
        json["swift-otter"]["error"],
        "agent disappeared while waiting"
    );
    assert_eq!(json["quiet-fox"]["status"], "completed");
}

#[test]
fn wait_multi_rejects_stream() {
    let env = Env::new();
    let out = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "quiet-fox", "--stream"])
        .output()
        .expect("run invalid streamed join");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("--stream tails one target; wait on a single reference")
    );
}

#[test]
fn wait_multi_timeout_exits_124() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let otter = create_running_named_run(&env, &store, "swift-otter");
    let fox = create_running_named_run(&env, &store, "quiet-fox");

    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            "swift-otter",
            "quiet-fox",
            "--timeout",
            "0s",
        ])
        .output()
        .expect("run timed multi-target wait");
    assert_eq!(out.status.code(), Some(124));
    for run_id in [&otter.run_id, &fox.run_id] {
        let record = rimz::harness::run::load(store.paths(), run_id).expect("load running run");
        assert_eq!(record.status, RunStatus::Running);
    }
}

#[test]
fn wait_single_timeout_names_the_pending_target() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let otter = create_running_named_run(&env, &store, "swift-otter");

    let out = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "--timeout", "0s"])
        .output()
        .expect("run timed single-target wait");
    assert_eq!(out.status.code(), Some(124));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "--- swift-otter (timed out) ---\n"
    );

    let out = env
        .rimz()
        .args(["agents", "wait", "swift-otter", "--timeout", "0s", "--json"])
        .output()
        .expect("run timed single-target JSON wait");
    assert_eq!(out.status.code(), Some(124));
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("timed wait result map");
    assert_eq!(result["swift-otter"]["status"], "timed_out");
    assert_eq!(result["swift-otter"]["exit"], 124);
    let pending = rimz::harness::run::load(store.paths(), &otter.run_id).expect("load pending run");
    assert_eq!(pending.status, RunStatus::Running);
}

#[test]
fn wait_multi_json_timeout_stamps_pending_entries() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut otter = create_running_named_run(&env, &store, "swift-otter");
    let fox = create_running_named_run(&env, &store, "quiet-fox");
    write_run_status(&store, &mut otter, RunStatus::Completed);

    let out = env
        .rimz()
        .args([
            "agents",
            "wait",
            "swift-otter",
            "quiet-fox",
            "--timeout",
            "0s",
            "--json",
        ])
        .output()
        .expect("run timed JSON join");

    assert_eq!(out.status.code(), Some(124));
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("timed wait result map");
    assert_eq!(result["swift-otter"]["status"], "completed");
    assert_eq!(result["swift-otter"]["exit"], 0);
    assert_eq!(result["quiet-fox"]["status"], "timed_out");
    assert_eq!(result["quiet-fox"]["exit"], 124);
    let pending = rimz::harness::run::load(store.paths(), &fox.run_id).expect("load pending run");
    assert_eq!(pending.status, RunStatus::Running);
}

#[cfg(unix)]
#[test]
fn retrying_print_cleans_up_owned_worktree_on_verify_error() {
    let env = Env::new();
    if !init_git_repo(&env.project_root) {
        return;
    }
    env.record(&env.project_root);
    let store = env.store();
    let worktree = env
        .home_root
        .join("project-worktrees")
        .join("retry-worktree");
    let mut child = spawn_retrying_print(
        &env,
        "retry-verify-err",
        true,
        "fix it",
        &["--verify", "exit 1", "--max-attempts", "2"],
    );

    let mut records = wait_for_run_count(&store, &mut child, 1);
    assert!(worktree.is_dir(), "attempt 1 created the owned worktree");
    let mut completed = records.pop().expect("first run");
    completed.status = RunStatus::Completed;
    completed.last_message = Some("done".to_owned());
    end_retry_agents(&env, &store);
    finish_run(&store, &mut completed);

    let out = child.wait_with_output().expect("wait retrying print");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "verify error must exit non-zero\nstdout:\n{}\nstderr:\n{stderr}",
        String::from_utf8_lossy(&out.stdout),
    );
    assert!(
        stderr.contains("verify re-prompt"),
        "expected verify error on stderr:\n{stderr}"
    );
    assert!(
        !worktree.exists(),
        "owned clean worktree must be cleaned up when verify errors under --retries:\n{stderr}"
    );
}
