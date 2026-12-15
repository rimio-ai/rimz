use super::*;

use rimz::harness::stall_interrupt::StallInterruptRequest;
use rimz::store::run::{ParkCause, RunRecord, RunStatus};

fn stall_request(
    env: &Env,
    kind: &str,
    quiet_since: jiff::Timestamp,
    window_secs: u64,
) -> StallInterruptRequest {
    StallInterruptRequest {
        workspace_id: env.workspace_id.clone(),
        kind: AgentKind::new_unchecked(kind),
        agent_id: "sess-interrupt".into(),
        pane_id: PaneId::from_parts(MuxName::Zellij, TRACE_PANE),
        label: format!("@{kind}"),
        quiet_since,
        stalled_after_secs: window_secs,
    }
}

fn write_live_pane_frame(env: &Env, kind: &str) -> PathBuf {
    let program = rimz::agents::spec_by_kind(kind).map_or(kind, |spec| spec.bin_names[0]);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut pane = agent_pane(env, program);
    pane.session_name = session.clone();
    let panes = env.write_pane_fixture(std::slice::from_ref(&pane));
    let frame =
        rimz::sidebar::frame::assemble_frame(vec![pane], rimz::utils::time::unix_now_ms(), session);
    rimz::disk::atomic::write_temp_then_rename_cache(
        &env.runtime_paths().pane_frame_path(),
        &frame,
    )
    .unwrap();
    panes
}

fn agent_row(env: &Env, kind: &str) -> rimz::agents::AgentState {
    env.store()
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|agent| agent.kind == kind && agent.agent_id == "sess-interrupt")
        .cloned()
        .expect("agent row")
}

fn helper_cmd(
    env: &Env,
    trace: &Path,
    panes: &Path,
    request: &StallInterruptRequest,
    confirm_ms: u64,
) -> std::process::Command {
    let mut cmd = traced_rimz(env, trace);
    cmd.env("RIMZ_TEST_PANE_LIST", panes)
        .env("RIMZ_MESSAGE_SETTLE_MS", "0")
        .env("RIMZ_MESSAGE_INTERVAL_MS", "0")
        .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", confirm_ms.to_string())
        .args(rimz::child_process::agent_helper_argv(
            "stall-interrupt",
            request,
        ));
    cmd
}

fn run_hook_with_run(env: &Env, kind: &str, payload: &str, run_id: &str) -> std::process::Output {
    let mut cmd = env.hook_command(kind);
    cmd.env("RIMZ_RUN_ID", run_id);
    let output = env
        .spawn_payload(cmd, payload)
        .wait_with_output()
        .expect("wait hook");
    env.drain_hooks();
    output
}

fn stall_note_wire(body: &str) -> String {
    format!("Type: STALL_INTERRUPT\nFrom: @rimz\nContent:\n{body}")
}

fn assist_stats(env: &Env) -> serde_json::Value {
    let out = run_success(
        env.rimz().args(["stats", "--assists", "--all", "--json"]),
        "read assist stats",
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn stalled_agent_gets_one_interrupt_note_assist_and_mark_and_resists_repeat_move_wait_hold_and_unconfirmed_resend()
 {
    // 1. Happy path + second run sends nothing + note-opened turn keeps mark + human turn re-arms.
    {
        let (env, _) = interrupt_fixture("codex");
        let panes = write_live_pane_frame(&env, "codex");
        let quiet_since = agent_row(&env, "codex").last_activity;
        let request = stall_request(&env, "codex", quiet_since, 900);
        let trace = env.project_root.join("happy-trace.log");

        run_success(
            &mut helper_cmd(&env, &trace, &panes, &request, 100),
            "first stall interrupt",
        );

        let lines = trace_lines(&trace);
        assert_eq!(
            lines.iter().filter(|line| is_escape_key(line)).count(),
            1,
            "one Escape key: {lines:?}"
        );
        let escape = lines.iter().position(|line| is_escape_key(line)).unwrap();
        let paste = lines.iter().position(|line| is_paste_start(line));
        assert!(
            paste.is_some_and(|paste| escape < paste),
            "note pasted after Escape: {lines:?}"
        );

        let messages = env.store().list_messages().unwrap();
        assert_eq!(messages.len(), 1, "{messages:?}");
        let note = &messages[0];
        assert_eq!(
            note.sender,
            MessageSender::Harness {
                notice: HarnessNotice::StallInterrupt
            }
        );
        assert_eq!(note.status, MessageStatus::Sent);
        assert!(note.automated);
        assert!(note.text.contains("15m"), "{}", note.text);
        assert!(note.text.contains("rimz shell -- <cmd>"), "{}", note.text);

        let row = agent_row(&env, "codex");
        let mark = row.stall_interrupt.as_ref().expect("mark set on row");
        assert_eq!(mark.message_id, note.message_id);
        assert!(mark.typed_at.is_some(), "{mark:?}");

        let stats = assist_stats(&env);
        assert_eq!(stats["rollup"]["stall_interrupts"], 1, "{stats}");
        let events: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["assist"] == "stall_interrupt")
            .collect();
        assert_eq!(events.len(), 1, "{stats}");
        assert_eq!(events[0]["outcome"], "stop_not_confirmed", "{stats}");

        // Second helper run sends nothing and appends no second assist.
        let before_writes = trace_lines(&trace).len();
        run_success(
            &mut helper_cmd(&env, &trace, &panes, &request, 100),
            "second stall interrupt is a no-op",
        );
        assert_eq!(trace_lines(&trace).len(), before_writes);
        assert_eq!(env.store().list_messages().unwrap().len(), 1);
        assert_eq!(assist_stats(&env)["rollup"]["stall_interrupts"], 1);

        // Unconfirmed Sent note is finalized as TimedOut (never requeued or typed twice) and keeps
        // the mark.
        let workspace = env.resolve_workspace(&env.project_root);
        let far_future = jiff::Timestamp::now() + Duration::from_secs(600);
        let report = env
            .store()
            .reconcile_stale_messages(&workspace.session_name, far_future, 3)
            .unwrap();
        assert_eq!(report.requeued, 0, "stall interrupt must never requeue");
        assert_eq!(report.timed_out, 1, "unconfirmed stall interrupt times out");
        assert!(env.store().list_messages().unwrap().is_empty());
        let archived = env.store().list_message_history().unwrap();
        let archived_note = archived
            .iter()
            .find(|m| m.message_id == note.message_id)
            .expect("archived timed-out note");
        assert_eq!(archived_note.status, MessageStatus::TimedOut);
        assert!(
            agent_row(&env, "codex").stall_interrupt.is_some(),
            "typed mark survives TimedOut"
        );

        // Opening the next turn with the STALL_INTERRUPT note keeps the mark.
        let formatted_note = stall_note_wire(&note.text);
        let turn2 = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-interrupt",
            "prompt": formatted_note,
            "cwd": env.project_root,
        });
        assert!(env.run_hook("codex", &turn2.to_string()).status.success());
        assert!(
            agent_row(&env, "codex").stall_interrupt.is_some(),
            "note-opened turn keeps mark"
        );
        let quiet2 = agent_row(&env, "codex").last_activity;
        run_success(
            &mut helper_cmd(
                &env,
                &trace,
                &panes,
                &stall_request(&env, "codex", quiet2, 900),
                100,
            ),
            "note-opened turn gets no second interrupt",
        );
        assert_eq!(trace_lines(&trace).len(), before_writes);

        // A human prompt re-arms the mark.
        let turn3 = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "sess-interrupt",
            "prompt": "try a different approach",
            "cwd": env.project_root,
        });
        assert!(env.run_hook("codex", &turn3.to_string()).status.success());
        assert_eq!(agent_row(&env, "codex").stall_interrupt, None);
    }

    // 2. Agent that moved since the request gets nothing, no mark, and no assist.
    {
        let (env, _) = interrupt_fixture("codex");
        let panes = write_live_pane_frame(&env, "codex");
        let stale_quiet = agent_row(&env, "codex").last_activity - Duration::from_secs(30);
        let request = stall_request(&env, "codex", stale_quiet, 900);
        let trace = env.project_root.join("moved-trace.log");

        run_success(
            &mut helper_cmd(&env, &trace, &panes, &request, 100),
            "moved agent skipped",
        );

        assert!(trace_lines(&trace).iter().all(|l| !is_escape_key(l)));
        assert!(env.store().list_messages().unwrap().is_empty());
        assert!(env.store().list_message_history().unwrap().is_empty());
        assert_eq!(agent_row(&env, "codex").stall_interrupt, None);
        assert!(assist_stats(&env)["events"].as_array().unwrap().is_empty());
    }

    // 3. Waiting agent gets nothing and no mark.
    {
        let (env, _) = interrupt_fixture("codex");
        let panes = write_live_pane_frame(&env, "codex");
        append_lifecycle(
            &env,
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
            |obs| {
                obs.pane_id = Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE));
            },
        );
        let quiet_since = agent_row(&env, "codex").last_activity;
        let request = stall_request(&env, "codex", quiet_since, 900);
        let trace = env.project_root.join("waiting-trace.log");

        run_success(
            &mut helper_cmd(&env, &trace, &panes, &request, 100),
            "waiting agent spared",
        );

        assert!(trace_lines(&trace).iter().all(|l| !is_escape_key(l)));
        assert!(env.store().list_messages().unwrap().is_empty());
        assert_eq!(agent_row(&env, "codex").stall_interrupt, None);
    }

    // 4. Typing-held attempt withdraws the note at once, leaves no mark, and logs held NotSent
    //    assist.
    {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("codex");
        trust_codex_preflight_hooks(&env);
        let program = rimz::agents::spec_by_kind("codex").map_or("codex", |s| s.bin_names[0]);
        let bin = env.project_root.join("bin");
        let clients = env.project_root.join("clients.txt");
        let trace = env.project_root.join("tmux-typing.log");
        let tty = env.project_root.join("pane-tty");
        std::fs::write(&tty, b"").unwrap();
        let session = env.resolve_workspace(&env.project_root).session_name;
        crate::common::write_path_shim(
            &bin,
            "tmux",
            &format!(
                r#"if [ "$1" = -S ]; then shift 3; fi
printf '%s\n' "$*" >> "$RIMZ_TEST_TYPING_TRACE"
case "$1" in
  -V) printf 'tmux 3.8\n' ;;
  list-clients) cat "$RIMZ_TEST_TYPING_CLIENTS" ;;
  list-panes) printf '%s,@1,%%3,{program}\n' "$RIMZ_TEST_TYPING_SESSION" ;;
  load-buffer) dd of=/dev/null status=none ;;
esac"#
            ),
        );
        let pane_id = PaneId::from_parts(MuxName::Tmux, "%3");
        for (event, signal) in [
            ("SessionStart", LifecycleSignal::Registered),
            (
                "UserPromptSubmit",
                LifecycleSignal::TurnStarted { turn_id: None },
            ),
        ] {
            append_lifecycle(&env, "codex", event, "sess-interrupt", signal, |obs| {
                obs.pane_id = Some(pane_id.clone());
            });
        }
        let mut pane = agent_pane(&env, program);
        pane.pane_id = pane_id.clone();
        pane.session_name = session.clone();
        let panes = env.write_pane_fixture(std::slice::from_ref(&pane));
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            session.clone(),
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &env.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();
        let input_s = u64::try_from(jiff::Timestamp::now().as_second()).unwrap() + 1;
        std::fs::File::open(&tty)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(std::time::UNIX_EPOCH + Duration::from_secs(input_s)),
            )
            .unwrap();
        std::fs::write(&clients, format!("human|%3|{input_s}|root||focused\n")).unwrap();
        rimz::disk::atomic::write_temp_then_rename_cache(
            &env.runtime_paths().lane_path("typing.json"),
            &json!({
                "panes": {
                    "tmux:%3": {
                        "tty": tty,
                        "atime_s": 1,
                        "viewers": [rimz::ids::MuxClientId::Tmux("human".into())],
                        "quiet_until_ms": 0,
                        "input_ms": null
                    }
                }
            }),
        )
        .unwrap();
        run_success(
            env.rimz()
                .args(["config", "set", "harness.typing_hold", "2m"]),
            "long typing hold",
        );

        let quiet_since = agent_row(&env, "codex").last_activity;
        let request = StallInterruptRequest {
            workspace_id: env.workspace_id.clone(),
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "sess-interrupt".into(),
            pane_id,
            label: "@codex".into(),
            quiet_since,
            stalled_after_secs: 900,
        };
        let mut cmd = env.rimz();
        cmd.env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("RIMZ_TEST_TYPING_CLIENTS", &clients)
        .env("RIMZ_TEST_TYPING_TRACE", &trace)
        .env("RIMZ_TEST_TYPING_SESSION", &session)
        .env("RIMZ_TEST_PANE_LIST", &panes)
        .args(["--mux", "tmux"])
        .args(rimz::child_process::agent_helper_argv(
            "stall-interrupt",
            &request,
        ));
        run_success(&mut cmd, "typing-held stall interrupt");

        assert!(
            env.store().list_messages().unwrap().is_empty(),
            "typing-held stall interrupt is withdrawn at once"
        );
        let history = env.store().list_message_history().unwrap();
        assert_eq!(history.len(), 1, "{history:?}");
        assert_eq!(history[0].status, MessageStatus::Canceled);
        assert_eq!(
            agent_row(&env, "codex").stall_interrupt,
            None,
            "withdrawn untyped attempt drops the mark"
        );
        let stats = assist_stats(&env);
        assert_eq!(stats["rollup"]["stall_interrupts"], 0, "{stats}");
        assert_eq!(stats["rollup"]["held"]["stall_interrupts"], 1, "{stats}");
        let events: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["assist"] == "stall_interrupt")
            .collect();
        assert_eq!(events.len(), 1, "{stats}");
        assert!(
            events[0]["outcome"]["not_sent"]["reason"].is_string(),
            "{stats}"
        );
    }
}

#[test]
fn stall_interrupt_works_across_interrupted_provider_rest_and_clean_end_kinds() {
    for kind in ["codex", "antigravity", "kimi"] {
        let (env, _) = interrupt_fixture(kind);
        let panes = write_live_pane_frame(&env, kind);
        let quiet_since = agent_row(&env, kind).last_activity;
        let request = stall_request(&env, kind, quiet_since, 900);
        let trace = env.project_root.join(format!("kind-{kind}.log"));

        let started = Instant::now();
        let mut child = helper_cmd(&env, &trace, &panes, &request, 10_000)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        while !trace_lines(&trace).iter().any(|line| is_escape_key(line)) {
            if let Some(status) = child.try_wait().unwrap() {
                let output = child.wait_with_output().unwrap();
                panic!(
                    "{kind}: helper exited ({status}) before pressing Escape: {:?}; trace={:?}",
                    output,
                    trace_lines(&trace)
                );
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{kind}: waiting for Escape: {:?}",
                trace_lines(&trace)
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        match kind {
            "codex" => {
                let stop = json!({
                    "hook_event_name": "Interrupt",
                    "session_id": "sess-interrupt",
                    "cwd": env.project_root,
                });
                let hook = env.run_hook("codex", &stop.to_string());
                assert!(hook.status.success(), "{hook:?}");
            }
            "antigravity" => {
                let idle = json!({
                    "conversation_id": "sess-interrupt",
                    "agent_state": "idle",
                    "cwd": env.project_root,
                });
                let feed = env.run_statusline_feed("antigravity", &idle.to_string());
                assert!(feed.status.success(), "{feed:?}");
            }
            "kimi" => {
                let stop = json!({
                    "hook_event_name": "Stop",
                    "session_id": "sess-interrupt",
                    "cwd": env.project_root,
                });
                let hook = env.run_hook("kimi", &stop.to_string());
                assert!(hook.status.success(), "{hook:?}");
            }
            _ => unreachable!(),
        }

        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{kind}: {output:?}");

        let lines = trace_lines(&trace);
        assert_eq!(
            lines.iter().filter(|line| is_escape_key(line)).count(),
            1,
            "{kind}: {lines:?}"
        );
        let escape = lines.iter().position(|line| is_escape_key(line)).unwrap();
        let paste = lines.iter().position(|line| is_paste_start(line));
        assert!(
            paste.is_some_and(|paste| escape < paste),
            "{kind}: paste must follow Escape: {lines:?}"
        );
        assert_eq!(
            keys_after(&lines, paste.unwrap()),
            send_now_keys(kind),
            "{kind}: {lines:?}"
        );

        let stats = assist_stats(&env);
        assert_eq!(stats["rollup"]["stall_interrupts"], 1, "{kind}: {stats}");
        let events: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["assist"] == "stall_interrupt")
            .collect();
        assert_eq!(events.len(), 1, "{kind}: {stats}");
        assert_eq!(
            events[0]["outcome"], "stop_confirmed",
            "{kind}: stop must confirm through rewrite or clean end: {stats}"
        );

        let row = agent_row(&env, kind);
        assert!(
            row.stall_interrupt
                .as_ref()
                .is_some_and(|m| m.typed_at.is_some()),
            "{kind}: typed mark kept: {row:?}"
        );
    }
}

#[test]
fn stall_interrupt_keeps_supervised_runs_open_across_stop_and_opens_next_turn() {
    for subagent in [false, true] {
        for kind in ["codex", "kimi"] {
            let (env, _) = interrupt_fixture(kind);
            let panes = write_live_pane_frame(&env, kind);
            let store = env.store();

            let mut run = RunRecord::new(
                env.workspace_id.clone(),
                AgentKind::new_unchecked(kind),
                rimz::agents::PermissionMode::Auto,
                "task".into(),
                env.project_root.clone(),
            );
            run.subagent = subagent;
            run.status = RunStatus::Running;
            run.agent_id = Some("sess-interrupt".into());
            rimz::harness::run::create(store.paths(), &run).unwrap();

            let quiet_since = agent_row(&env, kind).last_activity;
            let request = stall_request(&env, kind, quiet_since, 900);
            let trace = env
                .project_root
                .join(format!("run-survival-{kind}-{subagent}.log"));

            let started = Instant::now();
            let mut child = helper_cmd(&env, &trace, &panes, &request, 10_000)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            while !trace_lines(&trace).iter().any(|line| is_escape_key(line)) {
                if let Some(status) = child.try_wait().unwrap() {
                    let output = child.wait_with_output().unwrap();
                    panic!(
                        "{kind} subagent={subagent}: helper exited ({status}) before pressing Escape: {:?}; trace={:?}",
                        output,
                        trace_lines(&trace)
                    );
                }
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "{kind} subagent={subagent}: {:?}",
                    trace_lines(&trace)
                );
                std::thread::sleep(Duration::from_millis(10));
            }

            let stop_payload = match kind {
                "codex" => json!({
                    "hook_event_name": "Interrupt",
                    "session_id": "sess-interrupt",
                    "cwd": env.project_root,
                }),
                "kimi" => json!({
                    "hook_event_name": "Stop",
                    "session_id": "sess-interrupt",
                    "cwd": env.project_root,
                }),
                _ => unreachable!(),
            };
            let hook =
                run_hook_with_run(&env, kind, &stop_payload.to_string(), run.run_id.as_str());
            assert!(
                hook.status.success(),
                "{kind} subagent={subagent}: {hook:?}"
            );

            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{kind} subagent={subagent}: {output:?}"
            );

            let parked = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
            assert_eq!(
                (parked.status, parked.parked_on, parked.interrupted_at),
                (RunStatus::Running, Some(ParkCause::WakeInFlight), None),
                "{kind} subagent={subagent}: RimZ's stop must park on WakeInFlight with no cancel, complete, or interrupt hold: {parked:?}"
            );

            // The note was typed into the same pane and opens the next turn.
            let note = store
                .list_messages()
                .unwrap()
                .into_iter()
                .find(|m| {
                    m.sender
                        == MessageSender::Harness {
                            notice: HarnessNotice::StallInterrupt,
                        }
                })
                .expect("sent stall-interrupt note");
            assert_eq!(
                note.pane_id,
                Some(PaneId::from_parts(MuxName::Zellij, TRACE_PANE))
            );
            let turn2_payload = match kind {
                "codex" => json!({
                    "hook_event_name": "UserPromptSubmit",
                    "session_id": "sess-interrupt",
                    "prompt": stall_note_wire(&note.text),
                    "cwd": env.project_root,
                }),
                "kimi" => json!({
                    "hook_event_name": "UserPromptSubmit",
                    "session_id": "sess-interrupt",
                    "prompt": [{"type": "text", "text": stall_note_wire(&note.text)}],
                    "cwd": env.project_root,
                }),
                _ => unreachable!(),
            };
            let turn2 =
                run_hook_with_run(&env, kind, &turn2_payload.to_string(), run.run_id.as_str());
            assert!(
                turn2.status.success(),
                "{kind} subagent={subagent}: {turn2:?}"
            );

            let resumed = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
            assert_eq!(
                (resumed.status, resumed.parked_on, resumed.interrupted_at),
                (RunStatus::Running, None, None),
                "{kind} subagent={subagent}: note opens Turn 2 and unparks the run"
            );
            assert!(
                agent_row(&env, kind).stall_interrupt.is_some(),
                "{kind} subagent={subagent}: note-opened turn keeps the mark"
            );

            // Once Turn 2 has started, a later user Escape on codex is NOT RimZ's stop anymore.
            if kind == "codex" {
                let user_stop = json!({
                    "hook_event_name": "Interrupt",
                    "session_id": "sess-interrupt",
                    "cwd": env.project_root,
                });
                let hook =
                    run_hook_with_run(&env, "codex", &user_stop.to_string(), run.run_id.as_str());
                assert!(hook.status.success(), "{hook:?}");
                let after_user_stop = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
                if subagent {
                    assert_eq!(after_user_stop.status, RunStatus::Running);
                    assert!(
                        after_user_stop.interrupted_at.is_some(),
                        "user Escape on Turn 2 opens the subagent interrupt hold"
                    );
                } else {
                    assert_eq!(
                        after_user_stop.status,
                        RunStatus::Canceled,
                        "user Escape on Turn 2 cancels a non-subagent run"
                    );
                }
            }
        }
    }
}

#[test]
fn stall_interrupt_timed_out_note_does_not_rewrite_later_user_interrupt() {
    let (env, _) = interrupt_fixture("codex");
    let panes = write_live_pane_frame(&env, "codex");
    let store = env.store();

    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "workflow step".into(),
        env.project_root.clone(),
    );
    run.subagent = false;
    run.status = RunStatus::Running;
    run.agent_id = Some("sess-interrupt".into());
    rimz::harness::run::create(store.paths(), &run).unwrap();

    let quiet_since = agent_row(&env, "codex").last_activity;
    let request = stall_request(&env, "codex", quiet_since, 900);
    let trace = env.project_root.join("timeout-interrupt.log");

    // Escape does not confirm, so the note is typed while the stalled turn stays open.
    run_success(
        &mut helper_cmd(&env, &trace, &panes, &request, 100),
        "stall interrupt typed without stop confirmation",
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let far_future = jiff::Timestamp::now() + Duration::from_secs(600);
    let report = store
        .reconcile_stale_messages(&workspace.session_name, far_future, 3)
        .unwrap();
    assert_eq!(report.timed_out, 1);

    let mark = agent_row(&env, "codex")
        .stall_interrupt
        .expect("mark stays set to keep the once-per-turn cap");
    assert!(mark.typed_at.is_some(), "{mark:?}");
    assert!(
        mark.settled_at.is_some(),
        "terminal TimedOut must stamp settled_at: {mark:?}"
    );

    // Later in the same turn, a person's Escape must not rewrite to a clean TurnEnded.
    let user_stop = json!({
        "hook_event_name": "Interrupt",
        "session_id": "sess-interrupt",
        "cwd": env.project_root,
    });
    let hook = run_hook_with_run(&env, "codex", &user_stop.to_string(), run.run_id.as_str());
    assert!(hook.status.success(), "{hook:?}");

    let last_signal = store
        .read_events()
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentLifecycle(payload) => {
                Some(payload.observation.signal)
            }
            _ => None,
        });
    assert!(
        matches!(last_signal, Some(LifecycleSignal::TurnInterrupted { .. })),
        "user interrupt after TimedOut must record TurnInterrupted, not TurnEnded: {last_signal:?}"
    );
    assert_eq!(
        agent_row(&env, "codex").status,
        rimz::agents::AgentStatus::Idle,
        "card must settle interrupted (Idle), not clean Success"
    );
    let settled_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        settled_run.status,
        RunStatus::Canceled,
        "supervised run must cancel on a post-timeout interrupt, not complete: {settled_run:?}"
    );
}

#[test]
fn stopped_after_key_keeps_mark_across_expiry_and_records_stopped_not_typed() {
    let (env, _) = interrupt_fixture("codex");
    let panes = write_live_pane_frame(&env, "codex");
    let store = env.store();
    let workspace = env.resolve_workspace(&env.project_root);
    let quiet_since = agent_row(&env, "codex").last_activity;
    let request = stall_request(&env, "codex", quiet_since, 900);
    let trace = env.project_root.join("stopped-after-key.log");

    let hold = DeliveryRendezvous::new(&env, "after-interrupt-stop");
    let mut cmd = helper_cmd(&env, &trace, &panes, &request, 50);
    let child = cmd
        .env("RIMZ_TEST_MESSAGE_AFTER_INTERRUPT_STOP", &hold.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut held = hold.arrive();

    // Expire the claim (15 s TTL) while keeping the 30 s Lifespan open and leaving the turn
    // Running on the exact same quiet_since, so decide_now stops with ClaimLost -> StoppedAfterKey.
    let report = store
        .reconcile_stale_messages(
            &workspace.session_name,
            jiff::Timestamp::now() + Duration::from_secs(20),
            3,
        )
        .unwrap();
    assert_eq!(report.requeued, 1, "claim must expire during the stop wait");

    held.write_all(&[0]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");

    let lines = trace_lines(&trace);
    assert_eq!(
        lines.iter().filter(|line| is_escape_key(line)).count(),
        1,
        "one Escape pressed: {lines:?}"
    );
    assert!(
        !lines.iter().any(|line| is_paste_start(line)),
        "no note typed after StoppedAfterKey: {lines:?}"
    );

    let stats = assist_stats(&env);
    assert_eq!(
        stats["rollup"]["stall_interrupts"], 1,
        "pressed-untyped counts as effective: {stats}"
    );
    assert!(
        stats["rollup"]["held"].get("stall_interrupts").is_none(),
        "pressed-untyped must not count as held: {stats}"
    );
    let events: Vec<_> = stats["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["assist"] == "stall_interrupt")
        .collect();
    assert_eq!(events.len(), 1, "{stats}");
    assert!(
        events[0]["outcome"]["stopped_not_typed"]["reason"].is_string(),
        "assist must record stopped_not_typed with reason: {stats}"
    );

    // Let the note's 30 s Lifespan expire while the turn stays open.
    store
        .reconcile_stale_messages(
            &workspace.session_name,
            jiff::Timestamp::now() + Duration::from_secs(60),
            3,
        )
        .unwrap();
    assert!(store.list_messages().unwrap().is_empty());
    let history = store.list_message_history().unwrap();
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0].status, MessageStatus::Canceled);

    let mark = agent_row(&env, "codex")
        .stall_interrupt
        .expect("mark must survive untyped expiry once Escape was pressed");
    assert_eq!(mark.typed_at, None);
    assert!(
        mark.settled_at.is_some(),
        "settled_at must stamp on expiry so later user stops are not RimZ's: {mark:?}"
    );

    // A second pass on the same quiet_since must send nothing and press no second Escape.
    run_success(
        &mut helper_cmd(&env, &trace, &panes, &request, 50),
        "second pass after pressed-untyped expiry is a no-op",
    );
    assert_eq!(
        trace_lines(&trace)
            .iter()
            .filter(|line| is_escape_key(line))
            .count(),
        1,
        "never press a second Escape in the same turn"
    );
    assert_eq!(store.list_message_history().unwrap().len(), 1);
    assert_eq!(assist_stats(&env)["rollup"]["stall_interrupts"], 1);
}
