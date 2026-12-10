use super::*;

use rimz::agents::PermissionMode;
use rimz::harness::auto_approve::{AutoApproveReason, AutoApproveRequest, focus_restarts_clock};
use rimz::ids::AskId;
use rimz::store::auto_approve::read_strict;
use rimz::transcript::{EntryOrigin, HARNESS_FROM, TranscriptKind};

/// The fixed auto-approve delay.
const DELAY: Duration = Duration::from_secs(5 * 60);
/// An ask age past the fixed 5-minute auto-approve delay.
const DUE_AGE: Duration = Duration::from_secs(DELAY.as_secs() + 10);

struct AutoApproveFixture {
    env: Env,
    mux: MuxName,
    kind: String,
    session_id: String,
    pane_id: PaneId,
    bin: PathBuf,
    clients: PathBuf,
    trace: PathBuf,
    panes: PathBuf,
    fail_clients: PathBuf,
    fail_send: PathBuf,
    confirm_hook: PathBuf,
}

impl AutoApproveFixture {
    fn new(mux: MuxName, kind: &str, mode: Option<PermissionMode>) -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks(kind);
        let program = rimz::agents::spec_by_kind(kind).map_or(kind, |spec| spec.bin_names[0]);
        let session = env.resolve_workspace(&env.project_root).session_name;
        let bin = env.project_root.join("bin");
        let clients = env.project_root.join("clients.txt");
        let trace = env.project_root.join("mux.trace.log");
        let fail_clients = env.project_root.join("fail-clients");
        let fail_send = env.project_root.join("fail-send");
        let confirm_hook = env.project_root.join("confirm-hook.sh");

        let pane_id = match mux {
            MuxName::Tmux => {
                crate::common::write_path_shim(
                    &bin,
                    "tmux",
                    &format!(
                        r#"if [ "$1" = -S ]; then shift 3; fi
printf '%s\n' "$*" >> "$RIMZ_TEST_AA_TRACE"
case "$1" in
  -V) printf 'tmux 3.8\n' ;;
  list-sessions) printf '%s\n' "$RIMZ_TEST_AA_SESSION" ;;
  list-clients)
    [ -f "$RIMZ_TEST_AA_FAIL_CLIENTS" ] && exit 1
    if [ -n "${{RIMZ_TEST_AA_FOCUS_ON_SENT:-}}" ] && [ -f "$RIMZ_TEST_AA_FOCUS_ON_SENT" ] && grep -Eq '"keys_sent"[[:space:]]*:[[:space:]]*true' "$RIMZ_TEST_AA_FOCUS_ON_SENT"; then
      printf 'human|%%3|1|root||focused\n'
    else
      cat "$RIMZ_TEST_AA_CLIENTS"
    fi
    ;;
  list-panes) printf '%s,@1,%%3,{program}\n' "$RIMZ_TEST_AA_SESSION" ;;
  send-keys)
    if [ -f "$RIMZ_TEST_AA_FAIL_SEND" ]; then exit 1; fi
    if [ -x "$RIMZ_TEST_AA_CONFIRM_HOOK" ]; then "$RIMZ_TEST_AA_CONFIRM_HOOK"; fi
    ;;
  load-buffer) dd of=/dev/null status=none ;;
esac
exit 0"#
                    ),
                );
                // Default unfocused: client is viewing pane %9, not %3.
                std::fs::write(&clients, "human|%9|1|root||focused\n").unwrap();
                PaneId::from_parts(MuxName::Tmux, "%3")
            }
            MuxName::Zellij => {
                crate::common::write_path_shim(
                    &bin,
                    "zellij",
                    r#"printf '%s\n' "$*" >> "$RIMZ_TEST_AA_TRACE"
case "$*" in
  *"--version"*) printf 'zellij 0.44.2\n' ;;
  *"list-sessions"*) printf '%s\n' "$RIMZ_TEST_AA_SESSION" ;;
  *"action list-clients"*)
    [ -f "$RIMZ_TEST_AA_FAIL_CLIENTS" ] && exit 1
    cat "$RIMZ_TEST_AA_CLIENTS"
    ;;
  *"action write-chars"*|*"action write "*)
    if [ -f "$RIMZ_TEST_AA_FAIL_SEND" ]; then exit 1; fi
    if [ -x "$RIMZ_TEST_AA_CONFIRM_HOOK" ]; then "$RIMZ_TEST_AA_CONFIRM_HOOK"; fi
    ;;
esac
exit 0"#,
                );
                // Default unfocused: client 1 is viewing terminal_9, not terminal_3.
                std::fs::write(
                    &clients,
                    "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_9 zsh\n",
                )
                .unwrap();
                PaneId::from_parts(MuxName::Zellij, "terminal_3")
            }
        };

        let mut pane = agent_pane(&env, program);
        pane.pane_id = pane_id.clone();
        pane.session_name = session.clone();
        let panes = env.write_pane_fixture(std::slice::from_ref(&pane));
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            session,
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &env.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();

        let session_id = "sess-aa".to_owned();
        let started_at = jiff::Timestamp::now() - Duration::from_secs(15 * 60);
        for signal in [
            LifecycleSignal::Registered,
            LifecycleSignal::TurnStarted { turn_id: None },
        ] {
            let mut obs = AgentLifecycleObservation::new(Some(session_id.clone().into()), signal);
            obs.pane_id = Some(pane_id.clone());
            obs.worktree_path = Some(env.project_root.display().to_string());
            obs.launch.mode = mode;
            let mut event = EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "rimz-test",
                kind,
                "aa-seed",
                &obs,
            );
            event.timestamp = started_at;
            env.store().append_event(&event).unwrap();
        }

        Self {
            env,
            mux,
            kind: kind.to_owned(),
            session_id,
            pane_id,
            bin,
            clients,
            trace,
            panes,
            fail_clients,
            fail_send,
            confirm_hook,
        }
    }

    fn open_ask(&self, kind: AskKind, ask_id: &AskId, age: Duration) -> jiff::Timestamp {
        self.open_ask_at(kind, ask_id, jiff::Timestamp::now() - age)
    }

    fn open_ask_at(
        &self,
        kind: AskKind,
        ask_id: &AskId,
        since: jiff::Timestamp,
    ) -> jiff::Timestamp {
        let mut obs = AgentLifecycleObservation::new(
            Some(self.session_id.clone().into()),
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                detail: Some("Bash: ls -la".to_owned()),
                ask_id: Some(ask_id.clone()),
                native_key: None,
                granted_mode: (kind == AskKind::Permission).then_some(PermissionMode::Auto),
            },
        );
        obs.pane_id = Some(self.pane_id.clone());
        obs.worktree_path = Some(self.env.project_root.display().to_string());
        let mut event = EventEnvelope::agent_lifecycle(
            self.env.workspace_id.clone(),
            "rimz-test",
            &self.kind,
            "PermissionRequest",
            &obs,
        );
        event.timestamp = since;
        self.env.store().append_event(&event).unwrap();
        since
    }

    fn open_raised_ask(&self, ask_id: &AskId, age: Duration) -> jiff::Timestamp {
        let since = jiff::Timestamp::now() - age;
        rimz::store::raised::raise(
            self.env.store().paths(),
            rimz::store::raised::Entry {
                kind: AgentKind::new_unchecked(&self.kind),
                agent_id: self.session_id.clone().into(),
                value: rimz::agents::state::RaisedAsk {
                    ask_id: ask_id.clone(),
                    state: rimz::agents::state::RaisedAskState::Open,
                    raised_at: since,
                    basis_at: since,
                    opened_at: Some(since),
                    raised_by: None,
                    text: Some("confirm deploy?".to_owned()),
                    brief: Some("confirm deploy?".to_owned()),
                },
            },
        )
        .unwrap();
        since
    }

    /// Stages a hook payload in hook ingress as if it fired at `at`; the
    /// drained lifecycle event carries that timestamp.
    fn stage_hook_at(&self, mut payload: serde_json::Value, at: jiff::Timestamp) {
        payload["session_id"] = json!(self.session_id);
        payload["cwd"] = json!(self.env.project_root);
        let event = payload["hook_event_name"].as_str().map(str::to_owned);
        self.stage_event_at(event.as_deref(), payload, at);
    }

    fn stage_event_at(&self, event: Option<&str>, payload: serde_json::Value, at: jiff::Timestamp) {
        let mut hook_cmd = self.env.hook_command(&self.kind);
        hook_cmd.envs([
            ("RIMZ_WORKSPACE_ID", self.env.workspace_id.to_string()),
            (
                "RIMZ_PROJECT_ROOT",
                self.env.project_root.display().to_string(),
            ),
        ]);
        let env_map: std::collections::BTreeMap<String, String> = hook_cmd
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();
        let frame = rimz::store::ingress::HookIngress {
            boot_id: None,
            schema_version: "1".to_owned(),
            event_id: rimz::ids::EventId::new(),
            ts: at,
            source: AgentKind::new_unchecked(&self.kind),
            event: event.map(str::to_owned),
            payload: payload.to_string(),
            cwd: self.env.project_root.clone(),
            hook_pid: std::process::id(),
            env: env_map,
            soft_compact_claim: None,
        };
        crate::common::append_frame(&self.env, frame);
    }

    fn feed_hook_at(&self, payload: serde_json::Value, at: jiff::Timestamp) {
        self.stage_hook_at(payload, at);
        self.env.drain_hooks();
    }

    fn open_permission_ask(&self) -> Option<rimz::agents::OpenAsk> {
        let snapshot = self.env.store().snapshot_cached().unwrap();
        snapshot
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == self.session_id)
            .expect("agent row")
            .open_ask
            .clone()
    }

    fn request(&self, ask_id: &AskId, ask_since: jiff::Timestamp) -> AutoApproveRequest {
        AutoApproveRequest {
            workspace_id: self.env.workspace_id.clone(),
            kind: AgentKind::new_unchecked(&self.kind),
            agent_id: self.session_id.clone().into(),
            pane_id: self.pane_id.clone(),
            label: format!("@{}", self.kind),
            ask_id: ask_id.clone(),
            ask_since,
            reason: AutoApproveReason::Due,
        }
    }

    fn backdate_restart(&self, ask_id: &AskId, at: jiff::Timestamp) {
        let path = self.env.store().paths().auto_approve_claims.clone();
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read auto-approve.json"))
                .expect("parse auto-approve.json");
        let restarts = doc["restarts"]
            .as_object_mut()
            .expect("restarts object must exist");
        assert!(
            restarts.contains_key(ask_id.as_str()),
            "expected restart floor for {ask_id} in {doc}"
        );
        restarts.insert(ask_id.as_str().to_owned(), json!(at));
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap())
            .expect("rewrite auto-approve.json");
    }

    /// The room host's fetch cycle over a Zellij room: the agent's tab
    /// (`tab_1`, holding `terminal_3` and `extra`) has no sidebar pane, and the
    /// room's one sidebar and its client's view sit in `tab_2` on `terminal_9`.
    fn host_cycle(&self, extra: &[&str]) -> rimz::sidebar_pane::app::IdleCycleFixture {
        let session = self
            .env
            .resolve_workspace(&self.env.project_root)
            .session_name;
        let pane = |raw: &str, tab: &str, command: &str| {
            let mut pane = agent_pane(&self.env, command);
            pane.pane_id = PaneId::from_parts(MuxName::Zellij, raw);
            pane.session_name = session.clone();
            pane.view_id = Some(tab.to_owned());
            pane
        };
        let mut panes = vec![pane("terminal_3", "tab_1", &self.kind)];
        panes.extend(extra.iter().map(|raw| pane(raw, "tab_1", &self.kind)));
        panes.push(pane("sidebar_0", "tab_2", rimz::pane::SIDEBAR_CHROME_TITLE));
        panes.push(pane("terminal_9", "tab_2", "zsh"));
        let mut frame = rimz::sidebar::frame::assemble_frame(
            panes,
            rimz::utils::time::unix_now_ms(),
            session.clone(),
        );
        frame.viewed_panes = vec![PaneId::from_parts(MuxName::Zellij, "terminal_9")];
        frame.client_views = vec![rimz::pane::ClientPaneView {
            client_id: rimz::ids::MuxClientId::Zellij(1),
            pane_id: frame.viewed_panes[0].clone(),
        }];
        rimz::sidebar_pane::app::IdleCycleFixture::new(
            self.env.store().paths().clone(),
            self.env.runtime_paths(),
            frame,
            1,
        )
    }

    fn install_confirm_hook(&self, with_native_answers: bool) {
        let payload = if with_native_answers {
            json!({
                "hook_event_name": "PostToolUse",
                "session_id": self.session_id,
                "tool_name": "AskUserQuestion",
                "tool_response": { "answers": { "Bash: ls -la": "allow" } },
                "cwd": self.env.project_root,
            })
        } else {
            json!({
                "hook_event_name": "PostToolUse",
                "session_id": self.session_id,
                "tool_name": "Bash",
                "cwd": self.env.project_root,
            })
        };
        let payload_file = self.env.project_root.join("confirm-payload.json");
        std::fs::write(&payload_file, payload.to_string()).unwrap();
        let rimz_bin = self.env.rimz_bin();
        // `keys_sent: true` is persisted under the pane write lock before the
        // first keystroke reaches the pane, so even a synchronous hook firing
        // inside `send-keys` observes `is_sent == true`.
        let script = format!(
            "#!/bin/sh\nset -eu\ncd \"{}\"\n\"{}\" hooks feed --source \"{}\" < \"{}\"\n\"{}\" hooks drain --project-root \"{}\" --once\n",
            self.env.project_root.display(),
            rimz_bin.display(),
            self.kind,
            payload_file.display(),
            rimz_bin.display(),
            self.env.project_root.display(),
        );
        std::fs::write(&self.confirm_hook, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&self.confirm_hook).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&self.confirm_hook, perms).unwrap();
        }
    }

    fn set_focused(&self, focused: bool) {
        match self.mux {
            MuxName::Tmux => {
                let pane = if focused { "%3" } else { "%9" };
                std::fs::write(&self.clients, format!("human|{pane}|1|root||focused\n")).unwrap();
            }
            MuxName::Zellij => {
                let pane = if focused { "terminal_3" } else { "terminal_9" };
                std::fs::write(
                    &self.clients,
                    format!("CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 {pane} claude\n"),
                )
                .unwrap();
            }
        }
    }

    fn rimz_with_mux(&self) -> std::process::Command {
        let mut cmd = self.env.rimz();
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let session = self
            .env
            .resolve_workspace(&self.env.project_root)
            .session_name;
        cmd.env("PATH", path)
            .env("RIMZ_TEST_PANE_LIST", &self.panes)
            .env("RIMZ_TEST_AA_CLIENTS", &self.clients)
            .env("RIMZ_TEST_AA_TRACE", &self.trace)
            .env("RIMZ_TEST_AA_SESSION", session)
            .env("RIMZ_TEST_AA_FAIL_CLIENTS", &self.fail_clients)
            .env("RIMZ_TEST_AA_FAIL_SEND", &self.fail_send)
            .env("RIMZ_TEST_AA_CONFIRM_HOOK", &self.confirm_hook);
        cmd
    }

    fn helper_cmd(&self, request: &AutoApproveRequest, confirm_ms: u64) -> std::process::Command {
        let mut cmd = self.rimz_with_mux();
        cmd.env("RIMZ_MESSAGE_INTERVAL_MS", "0")
            .env("RIMZ_TEST_AUTO_APPROVE_CONFIRM_MS", confirm_ms.to_string())
            .args(rimz::child_process::agent_helper_argv(
                "auto-approve",
                request,
            ));
        cmd
    }

    fn write_events(&self) -> Vec<String> {
        trace_lines(&self.trace)
            .into_iter()
            .filter(|line| {
                line.starts_with("send-keys ")
                    || line.contains("action write-chars")
                    || line.contains("action write ")
            })
            .collect()
    }

    fn assist_stats(&self) -> serde_json::Value {
        let out = run_success(
            self.env
                .rimz()
                .args(["stats", "--assists", "--all", "--json"]),
            "read assist stats",
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn auto_approve_presses_once_allow_records_assist_and_harness_transcript_and_never_repeats_on_tmux_and_zellij()
 {
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let fixture = AutoApproveFixture::new(mux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000a1").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 5_000),
            &format!("first auto-approve ({mux:?})"),
        );

        let writes = fixture.write_events();
        assert_eq!(
            writes.len(),
            1,
            "expected exactly one keystroke ({mux:?}): {writes:?}"
        );
        assert!(
            writes[0].contains('1'),
            "expected Claude once-allow key `1` ({mux:?}): {writes:?}"
        );

        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1);
        assert_eq!(state.claims[0].ask_id, ask_id);
        assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty());

        let stats = fixture.assist_stats();
        assert_eq!(stats["rollup"]["auto_approvals"], 1, "{stats}");
        let events: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["assist"] == "auto_approve")
            .collect();
        assert_eq!(events.len(), 1, "{stats}");
        assert_eq!(events[0]["outcome"], "confirmed", "{stats}");
        assert_eq!(events[0]["ask_id"], ask_id.as_str(), "{stats}");

        let answers: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
            .unwrap()
            .into_iter()
            .filter(|entry| entry.entry == TranscriptKind::Answer)
            .collect();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0].id.as_ref(), Some(&ask_id));
        assert_eq!(answers[0].from.as_deref(), Some(HARNESS_FROM));
        assert_eq!(answers[0].origin(), EntryOrigin::Harness);

        // Second helper run is a strict no-op: no second keystroke, no second assist, no
        // second transcript entry.
        run_success(
            &mut fixture.helper_cmd(&req, 5_000),
            &format!("second auto-approve no-op ({mux:?})"),
        );
        assert_eq!(fixture.write_events().len(), 1);
        assert_eq!(fixture.assist_stats()["rollup"]["auto_approvals"], 1);
        let answers_after: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
            .unwrap()
            .into_iter()
            .filter(|entry| entry.entry == TranscriptKind::Answer)
            .collect();
        assert_eq!(answers_after.len(), 1);
    }
}

#[test]
fn auto_approve_hook_native_answer_race_keeps_rimz_origin() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000a2").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    // Hook carries native_answers and fires synchronously inside `send-keys`,
    // racing before the helper's post-confirmation transcript write.
    fixture.install_confirm_hook(true);
    let req = fixture.request(&ask_id, since);

    run_success(
        &mut fixture.helper_cmd(&req, 5_000),
        "auto-approve hook race",
    );

    let answers: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
        .unwrap()
        .into_iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .collect();
    assert_eq!(answers.len(), 1, "dedup must leave one answer: {answers:?}");
    assert_eq!(answers[0].id.as_ref(), Some(&ask_id));
    assert_eq!(
        answers[0].from.as_deref(),
        Some(HARNESS_FROM),
        "hook-side writer must never restamp claimed ask as human"
    );
    assert_eq!(answers[0].origin(), EntryOrigin::Harness);
}

#[test]
fn auto_approve_unconfirmed_and_failed_presses_keep_once_mark_and_never_double_press() {
    // Unconfirmed press keeps durable claim and records `unconfirmed`.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000b1").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let req = fixture.request(&ask_id, since);

        run_success(&mut fixture.helper_cmd(&req, 150), "unconfirmed press");
        assert_eq!(fixture.write_events().len(), 1);
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1);
        assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
        let stats = fixture.assist_stats();
        assert_eq!(stats["rollup"]["auto_approvals"], 1, "{stats}");
        assert_eq!(stats["events"][0]["outcome"], "unconfirmed", "{stats}");

        // Second run must NOT double-press.
        run_success(
            &mut fixture.helper_cmd(&req, 150),
            "second run after unconfirmed",
        );
        assert_eq!(fixture.write_events().len(), 1);
        assert_eq!(fixture.assist_stats()["rollup"]["auto_approvals"], 1);
    }

    // Failed pane write keeps durable claim, records `failed`, and never double-presses.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000b2").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        std::fs::write(&fixture.fail_send, b"1").unwrap();
        let req = fixture.request(&ask_id, since);

        let out = fixture.helper_cmd(&req, 150).output().unwrap();
        assert!(!out.status.success(), "failed pane write must exit nonzero");
        assert_eq!(fixture.write_events().len(), 1);
        let failed_claims = read_strict(fixture.env.store().paths()).unwrap().claims;
        assert_eq!(failed_claims.len(), 1);
        assert!(
            !failed_claims[0].keys_sent,
            "failed first-step press must not mark keys_sent"
        );
        let stats = fixture.assist_stats();
        assert_eq!(stats["rollup"]["auto_approvals"], 0, "{stats}");
        assert_eq!(stats["rollup"]["held"]["auto_approvals"], 1, "{stats}");

        // Even once pane send recovers, the failed ask stays claimed for the user.
        std::fs::remove_file(&fixture.fail_send).unwrap();
        run_success(
            &mut fixture.helper_cmd(&req, 150),
            "second run after failed",
        );
        assert_eq!(fixture.write_events().len(), 1);
        assert_eq!(
            fixture.assist_stats()["events"].as_array().unwrap().len(),
            1
        );
    }
}

#[test]
fn auto_approve_restarts_clock_on_focus_and_presses_after_unfocus_and_delay() {
    // 1. Unreadable focus releases the reservation with no restart floor; a
    // focused pane releases the reservation and restarts the 5-minute clock
    // instead of settling a claim, suppressing presses until 5 minutes after
    // the sighting and pressing once after the user leaves and the delay passes.
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let fixture = AutoApproveFixture::new(mux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000c1").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask_id, since);

        std::fs::write(&fixture.fail_clients, b"1").unwrap();
        run_success(
            &mut fixture.helper_cmd(&req, 2_000),
            "fail closed on unreadable focus",
        );
        assert!(
            fixture.write_events().is_empty(),
            "unreadable focus ({mux:?}) must fail closed"
        );
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert!(
            state.claims.is_empty() && state.restarts.is_empty(),
            "unreadable focus ({mux:?}) must release with no restart floor: {state:?}"
        );

        std::fs::remove_file(&fixture.fail_clients).unwrap();
        fixture.set_focused(true);
        let before_focus = jiff::Timestamp::now() - Duration::from_secs(1);
        let focused = run_success(&mut fixture.helper_cmd(&req, 2_000), "held while focused");
        // A transient decline (unreadable focus, a hook drain failure, pending ingress) leaves
        // the ask pressable; the helper's stderr names which one did.
        let focused_stderr = String::from_utf8_lossy(&focused.stderr);
        assert!(
            fixture.write_events().is_empty(),
            "focused ask ({mux:?}) must not press\n{focused_stderr}"
        );
        let state = read_strict(fixture.env.store().paths()).unwrap();
        if focus_restarts_clock() {
            assert!(
                state.claims.is_empty(),
                "focused ask ({mux:?}) must not settle a claim: {state:?}"
            );
            let restarted_at = *state
                .restarts
                .get(&ask_id)
                .expect("focus sighting must record a restart floor");
            assert!(
                restarted_at >= before_focus,
                "restart floor must reflect the live focus sighting: {restarted_at}"
            );

            // User unfocuses immediately: an immediate retry must wait out the
            // fresh 5-minute clock rather than pressing right away.
            fixture.set_focused(false);
            run_success(
                &mut fixture.helper_cmd(&req, 2_000),
                "held during fresh delay after unfocus",
            );
            assert!(
                fixture.write_events().is_empty(),
                "ask ({mux:?}) must not press before 5 minutes pass after focus sighting"
            );
            assert!(
                fixture.assist_stats()["events"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );

            // Once 5 minutes have elapsed since the sighting, the helper presses
            // once, confirms, settles the claim, and clears the restart floor.
            fixture.backdate_restart(&ask_id, jiff::Timestamp::now() - DUE_AGE);
            run_success(
                &mut fixture.helper_cmd(&req, 5_000),
                "presses after unfocus and delay",
            );
            assert_eq!(
                fixture.write_events().len(),
                1,
                "ask ({mux:?}) must press once after unfocus and delay"
            );
            let state = read_strict(fixture.env.store().paths()).unwrap();
            assert_eq!(state.claims.len(), 1, "{state:?}");
            assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
            assert!(
                state.restarts.is_empty(),
                "settling the ask must clear its restart floor: {state:?}"
            );
            assert_eq!(fixture.assist_stats()["rollup"]["auto_approvals"], 1);
        } else {
            let _ = before_focus;
            assert_eq!(
                state.claims.len(),
                1,
                "focused ask ({mux:?}) off Linux must settle unsent: {state:?}"
            );
            assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
            assert!(state.restarts.is_empty(), "{state:?}");

            fixture.set_focused(false);
            run_success(
                &mut fixture.helper_cmd(&req, 2_000),
                "still the user's after unfocus off Linux",
            );
            assert!(fixture.write_events().is_empty());
            assert!(
                fixture.assist_stats()["events"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
    }

    // 2. Pane input at or after open still hands the ask to the user for good,
    // including when the pane is focused at the same time.
    if cfg!(target_os = "linux") {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000c2").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let typing_path = fixture.env.runtime_paths().lane_path("typing.json");
        let write_typing = |input_ms: u64| {
            rimz::disk::atomic::write_temp_then_rename_cache(
                &typing_path,
                &json!({
                    "panes": {
                        fixture.pane_id.to_string(): {
                            "tty": null,
                            "atime_s": null,
                            "viewers": [],
                            "quiet_until_ms": 0,
                            "input_ms": input_ms
                        }
                    }
                }),
            )
            .unwrap();
        };
        write_typing(rimz::utils::time::unix_now_ms().saturating_sub(2_000));
        fixture.set_focused(true);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "input since ask while focused settles permanently",
        );
        fixture.set_focused(false);
        write_typing(rimz::utils::time::unix_now_ms().saturating_sub(10 * 60 * 1_000));
        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "still the user's after unfocus and old typing",
        );
        assert!(
            fixture.write_events().is_empty(),
            "input since ask must permanently hand over even when pane was focused"
        );
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1, "{state:?}");
        assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty(), "{state:?}");
        assert!(
            fixture.assist_stats()["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn auto_approve_restarts_clock_for_ask_focused_in_a_tab_without_a_sidebar_and_presses_after_delay()
{
    let fixture =
        AutoApproveFixture::new(MuxName::Zellij, "claude", Some(PermissionMode::AutoApprove));
    let agent_pane = fixture.pane_id.clone();
    let viewer = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    // Place the ask 12m in the past on wall clock (whole-second so ms focus
    // timestamps align cleanly) so after host-clock focus at +2m and delay
    // (+7m = 5m ago on wall clock), the real helper accepts it.
    let since = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 12 * 60).unwrap();
    let observed_start = since - Duration::from_secs(30);
    let mut host = fixture.host_cycle(&[]);
    host.set_clock(observed_start);
    host.run_cycle();

    let ask_id = AskId::parse("ask_00000000000000c3").unwrap();
    fixture.open_ask_at(AskKind::Permission, &ask_id, since);
    host.advance_clock(Duration::from_secs(90));
    host.run_cycle();
    assert!(
        host.take_auto_approve_requests().is_empty(),
        "a young unseen ask waits"
    );

    // User visits the agent pane in a sidebar-less tab at `since + 2m`, then leaves 1s later.
    let visit = since + Duration::from_secs(120);
    let visit_ms = visit.as_millisecond() as u64;
    host.note_focus(
        std::slice::from_ref(&agent_pane),
        std::slice::from_ref(&viewer),
        visit_ms,
    );
    host.note_focus(
        std::slice::from_ref(&viewer),
        std::slice::from_ref(&agent_pane),
        visit_ms + 1_000,
    );
    host.run_cycle();
    if focus_restarts_clock() {
        assert!(
            host.take_auto_approve_requests().is_empty(),
            "focus restarts the clock without spawning a Seen claim"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );

        // At `since + 5m30s` (past original open + 5m, before leave + 5m): still waits.
        host.advance_clock(Duration::from_secs(4 * 60 + 30));
        host.run_cycle();
        assert!(
            host.take_auto_approve_requests().is_empty(),
            "focus visit must push the due time past original open + 5m"
        );

        // At `visit + 5m` (1s before `leave + 5m`): still waits on the leave timestamp.
        host.advance_clock(Duration::from_secs(90));
        host.run_cycle();
        assert!(
            host.take_auto_approve_requests().is_empty(),
            "leaving the pane sets the restart clock floor"
        );

        // At `leave + 5m` (`since + 7m01s`, 1s later): host dispatches the helper.
        host.advance_clock(Duration::from_secs(1));
        host.run_cycle();
        let requests = host.take_auto_approve_requests();
        assert_eq!(
            requests
                .iter()
                .map(|request| (&request.ask_id, request.reason))
                .collect::<Vec<_>>(),
            [(&ask_id, AutoApproveReason::Due)],
            "host must dispatch 5 minutes after the user left the tab"
        );
        fixture.install_confirm_hook(false);
        run_success(
            &mut fixture.helper_cmd(&requests[0], 5_000),
            "press after focus and delay",
        );
        assert_eq!(
            fixture.write_events().len(),
            1,
            "helper must press once after focus and full 5-minute delay"
        );
        assert_eq!(fixture.assist_stats()["rollup"]["auto_approvals"], 1);
    } else {
        let requests = host.take_auto_approve_requests();
        assert_eq!(
            requests
                .iter()
                .map(|request| (&request.ask_id, request.reason))
                .collect::<Vec<_>>(),
            [(&ask_id, AutoApproveReason::Seen)],
            "focus in a sidebar-less tab off Linux must yield Seen immediately"
        );
        fixture.install_confirm_hook(false);
        run_success(
            &mut fixture.helper_cmd(&requests[0], 5_000),
            "settle seen claim off Linux",
        );
        assert!(fixture.write_events().is_empty());
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1, "{state:?}");
        assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(
            fixture.assist_stats()["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn auto_approve_restarts_parent_clock_only_from_its_own_pane_not_a_waiting_child() {
    let fixture =
        AutoApproveFixture::new(MuxName::Zellij, "claude", Some(PermissionMode::AutoApprove));
    let parent_pane = fixture.pane_id.clone();
    let child_pane = PaneId::from_parts(MuxName::Zellij, "terminal_5");
    let viewer = PaneId::from_parts(MuxName::Zellij, "terminal_9");
    let ask_id = AskId::parse("ask_00000000000000c4").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, Duration::from_secs(60));
    let child_since = since + Duration::from_secs(30);
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            detail: Some("which branch?".to_owned()),
            ask_id: Some(AskId::parse("ask_00000000000000c5").unwrap()),
            native_key: None,
            granted_mode: None,
        },
    ] {
        let mut obs = AgentLifecycleObservation::new(Some("sess-child".into()), signal);
        obs.pane_id = Some(child_pane.clone());
        obs.worktree_path = Some(fixture.env.project_root.display().to_string());
        obs.launch.parent_agent_id = Some(fixture.session_id.clone().into());
        obs.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        obs.launch.launch_depth = Some(1);
        let mut event = EventEnvelope::agent_lifecycle(
            fixture.env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "aa-child",
            &obs,
        );
        event.timestamp = child_since;
        fixture.env.store().append_event(&event).unwrap();
    }
    let mut host = fixture.host_cycle(&["terminal_5"]);
    host.set_clock(since - Duration::from_secs(10));
    host.advance_clock(Duration::from_secs(70));
    host.run_cycle();
    let snapshot = host.fold_snapshot().expect("published fold");
    let parent = snapshot
        .rows()
        .find(|row| row.id == fixture.session_id)
        .expect("parent row");
    assert_eq!(
        parent
            .sub_agents()
            .iter()
            .map(|child| (child.id.as_str(), child.pane.as_ref(), child.status))
            .collect::<Vec<_>>(),
        [(
            "sess-child",
            Some(&child_pane),
            rimz::agents::AgentStatus::Waiting
        )],
        "the parent's launched child waits on its own pane"
    );
    assert!(host.take_auto_approve_requests().is_empty());

    // Focusing the waiting child's pane at `since + 2m` must NOT restart the parent's clock.
    let child_visit_ms = (since + Duration::from_secs(120)).as_millisecond() as u64;
    host.note_focus(
        std::slice::from_ref(&child_pane),
        std::slice::from_ref(&viewer),
        child_visit_ms,
    );
    host.advance_clock(Duration::from_secs(4 * 60)); // now = since + 5m
    host.run_cycle();
    assert_eq!(
        host.take_auto_approve_requests()
            .iter()
            .map(|request| (&request.agent_id, &request.ask_id))
            .collect::<Vec<_>>(),
        [(&fixture.session_id.clone().into(), &ask_id)],
        "focus on the child's pane must not delay the parent's clock past open + 5m"
    );

    // Focusing the parent's OWN pane at `since + 5m + 10s` restarts its clock
    // on Linux or yields `Seen` immediately off Linux.
    let parent_visit = since + DELAY + Duration::from_secs(10);
    host.note_focus(
        std::slice::from_ref(&parent_pane),
        std::slice::from_ref(&child_pane),
        parent_visit.as_millisecond() as u64,
    );
    // Past the 5s throttle (`since + 5m + 20s`).
    host.advance_clock(Duration::from_secs(20));
    host.run_cycle();
    if focus_restarts_clock() {
        assert!(
            host.take_auto_approve_requests().is_empty(),
            "focus on the parent's own pane must restart its 5-minute clock"
        );
        host.advance_clock(DELAY - Duration::from_secs(10));
        host.run_cycle();
        assert_eq!(
            host.take_auto_approve_requests()
                .iter()
                .map(|request| (&request.agent_id, &request.ask_id, request.reason))
                .collect::<Vec<_>>(),
            [(
                &fixture.session_id.clone().into(),
                &ask_id,
                AutoApproveReason::Due
            )],
            "parent becomes due 5 minutes after its own pane was focused"
        );
    } else {
        assert_eq!(
            host.take_auto_approve_requests()
                .iter()
                .map(|request| (&request.agent_id, &request.ask_id, request.reason))
                .collect::<Vec<_>>(),
            [(
                &fixture.session_id.clone().into(),
                &ask_id,
                AutoApproveReason::Seen
            )],
            "focus on the parent's own pane off Linux must yield Seen"
        );
    }
}

#[test]
fn auto_approve_never_presses_an_ask_claude_auto_denied() {
    // Claude refuses an unattended safety-check prompt itself two minutes after
    // it opens and sends no PermissionDenied, PostToolUseFailure, or
    // Notification: the next hook is Stop or the next PreToolUse (observed on
    // Claude Code 2.1.339). Either must close the ask before the delay ends.
    for (label, closer) in [
        ("no closing hook (control)", None),
        (
            "Stop after the auto-deny",
            Some(json!({ "hook_event_name": "Stop", "stop_hook_active": false })),
        ),
        (
            "next PreToolUse after the auto-deny",
            Some(json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": "ls" },
                "tool_use_id": "toolu_next",
            })),
        ),
    ] {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let opened = jiff::Timestamp::now() - DUE_AGE;
        fixture.feed_hook_at(
            json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": "rm -rf build" },
                "tool_use_id": "toolu_denied",
            }),
            opened,
        );
        fixture.feed_hook_at(
            json!({
                "hook_event_name": "PermissionRequest",
                "tool_name": "Bash",
                "tool_input": { "command": "rm -rf build" },
                "permission_mode": "auto",
                "permission_suggestions": [],
            }),
            opened + Duration::from_millis(15),
        );
        fixture.feed_hook_at(
            json!({
                "hook_event_name": "Notification",
                "notification_type": "permission_prompt",
                "message": "Claude needs your permission to use Bash",
            }),
            opened + Duration::from_secs(6),
        );
        let ask = fixture
            .open_permission_ask()
            .expect("PermissionRequest opens a permission ask");
        let control = closer.is_none();
        if let Some(closer) = closer {
            fixture.feed_hook_at(closer, opened + Duration::from_secs(121));
        }
        let still_open = fixture.open_permission_ask();
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask.id, ask.since);

        run_success(&mut fixture.helper_cmd(&req, 5_000), label);
        if control {
            assert!(still_open.is_some(), "{label}: ask stays open");
            assert_eq!(fixture.write_events().len(), 1, "{label}: expected a press");
            continue;
        }
        assert_eq!(
            still_open, None,
            "{label}: the auto-deny must close the ask"
        );
        assert!(
            fixture.write_events().is_empty(),
            "{label}: no press may land after Claude refused"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty(),
            "{label}: must not claim"
        );
    }
}

#[test]
fn auto_approve_skips_answered_non_permission_non_matching_modes_and_young_asks() {
    // 1. Ask answered during the delay gets no press, no mark, no assist.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000d1").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let clear = json!({
            "hook_event_name": "PostToolUse",
            "session_id": fixture.session_id,
            "tool_name": "Bash",
            "cwd": fixture.env.project_root,
        });
        assert!(
            fixture
                .env
                .run_hook("claude", &clear.to_string())
                .status
                .success()
        );
        let req = fixture.request(&ask_id, since);

        run_success(&mut fixture.helper_cmd(&req, 500), "already answered");
        assert!(fixture.write_events().is_empty());
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );
        assert!(
            fixture.assist_stats()["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    // 2. Question, PlanApproval, and Raised asks are never pressed.
    for (idx, ask_kind) in [AskKind::Question, AskKind::PlanApproval]
        .into_iter()
        .enumerate()
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse(&format!("ask_00000000000000e{idx}")).unwrap();
        let since = fixture.open_ask(ask_kind, &ask_id, DUE_AGE);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "non-permission ask skipped",
        );
        assert!(
            fixture.write_events().is_empty(),
            "{ask_kind:?} must never be pressed"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );
    }
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000e9").unwrap();
        let since = fixture.open_raised_ask(&ask_id, DUE_AGE);
        let req = fixture.request(&ask_id, since);

        run_success(&mut fixture.helper_cmd(&req, 500), "raised ask skipped");
        assert!(
            fixture.write_events().is_empty(),
            "raised ask must never be pressed"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );
    }

    // 3. Auto, Yolo, unknown mode, and ineligible kind (Codex) are never pressed.
    for (idx, (kind, mode)) in [
        ("claude", Some(PermissionMode::Auto)),
        ("claude", Some(PermissionMode::Yolo)),
        ("claude", None),
        ("codex", Some(PermissionMode::AutoApprove)),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = AutoApproveFixture::new(MuxName::Tmux, kind, mode);
        let ask_id = AskId::parse(&format!("ask_00000000000000f{idx}")).unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let req = fixture.request(&ask_id, since);

        run_success(&mut fixture.helper_cmd(&req, 500), "ineligible row skipped");
        assert!(
            fixture.write_events().is_empty(),
            "({kind}, {mode:?}) must never be pressed"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );
    }

    // 4. An ask younger than the fixed 5-minute delay is never pressed.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000d9").unwrap();
        let since = fixture.open_ask(
            AskKind::Permission,
            &ask_id,
            Duration::from_secs(4 * 60 + 50),
        );
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "held before the 5-minute delay",
        );
        assert!(
            fixture.write_events().is_empty(),
            "an ask open 4m50s must hold"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty()
        );
    }
}

#[test]
fn auto_approve_only_presses_when_permission_request_reports_auto_mode() {
    // Claude Manual fallback (`default`), absent `permission_mode`, `plan`, and
    // `acceptEdits` must stay manual (no press, no claim); only `auto` is pressed.
    for (label, permission_mode, should_press) in [
        ("default (Manual fallback)", Some("default"), false),
        ("absent permission_mode", None, false),
        ("plan mode", Some("plan"), false),
        ("acceptEdits mode", Some("acceptEdits"), false),
        ("auto (granted Auto mode)", Some("auto"), true),
    ] {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let mut payload = json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": { "command": "ls -la" },
        });
        if let Some(mode) = permission_mode {
            payload["permission_mode"] = json!(mode);
        }
        fixture.feed_hook_at(payload, jiff::Timestamp::now() - DUE_AGE);
        let ask = fixture.open_permission_ask().expect("open permission ask");
        if should_press {
            fixture.install_confirm_hook(false);
        }
        let req = fixture.request(&ask.id, ask.since);
        run_success(&mut fixture.helper_cmd(&req, 5_000), label);
        if should_press {
            assert_eq!(
                fixture.write_events().len(),
                1,
                "{label}: expected once-allow press"
            );
            assert_eq!(
                read_strict(fixture.env.store().paths())
                    .unwrap()
                    .claims
                    .len(),
                1
            );
        } else {
            assert!(
                fixture.write_events().is_empty(),
                "{label}: must stay manual and never press"
            );
            assert!(
                read_strict(fixture.env.store().paths())
                    .unwrap()
                    .claims
                    .is_empty(),
                "{label}: must not claim"
            );
        }
    }
}

#[test]
fn auto_approve_drains_or_holds_on_pending_closing_hook_in_ingress() {
    // Both subcases stage a closing PostToolUse frame directly in hook-ingress.log.jsonl
    // without running the drainer, forcing the race where snapshot_cached still shows the ask open.
    for hold_drainer in [false, true] {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000ab").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let req = fixture.request(&ask_id, since);

        fixture.stage_hook_at(
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash" }),
            jiff::Timestamp::now(),
        );

        let _drainer_hold = hold_drainer.then(|| {
            rimz::disk::lock::WorkspaceLock::acquire(
                &fixture.env.runtime_paths().hook_drainer_lock(),
            )
            .expect("hold hook drainer lock")
        });

        let mut cmd = fixture.helper_cmd(&req, 500);
        cmd.env("RIMZ_TEST_AUTO_APPROVE_DRAIN_MS", "200");
        run_success(
            &mut cmd,
            if hold_drainer {
                "drainer held off fails closed"
            } else {
                "un-drained closing hook drained before recheck"
            },
        );
        assert!(
            fixture.write_events().is_empty(),
            "hold_drainer={hold_drainer}: closing hook in ingress must prevent keystroke"
        );
        assert!(
            read_strict(fixture.env.store().paths())
                .unwrap()
                .claims
                .is_empty(),
            "hold_drainer={hold_drainer}: closing hook in ingress must leave no claim"
        );
    }
}

#[test]
fn auto_approve_failed_send_leaves_later_user_answer_as_human() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000ac").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    std::fs::write(&fixture.fail_send, b"1").unwrap();
    let req = fixture.request(&ask_id, since);

    let out = fixture.helper_cmd(&req, 150).output().unwrap();
    assert!(!out.status.success(), "failed pane write must exit nonzero");
    let claims = read_strict(fixture.env.store().paths()).unwrap().claims;
    assert_eq!(claims.len(), 1);
    assert!(
        !claims[0].keys_sent,
        "unsent press clears keys_sent to false"
    );

    // User answers the prompt later; hook writer must stamp HUMAN_FROM.
    let answer_payload = json!({
        "hook_event_name": "PostToolUse",
        "session_id": fixture.session_id,
        "tool_name": "AskUserQuestion",
        "tool_response": { "answers": { "Bash: ls -la": "allow" } },
        "cwd": fixture.env.project_root,
    });
    assert!(
        fixture
            .env
            .run_hook("claude", &answer_payload.to_string())
            .status
            .success()
    );
    let answers: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
        .unwrap()
        .into_iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .collect();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].id.as_ref(), Some(&ask_id));
    assert_eq!(
        answers[0].from.as_deref(),
        Some(rimz::transcript::HUMAN_FROM),
        "failed press that sent nothing must leave user's later answer as human"
    );
    assert_eq!(answers[0].origin(), EntryOrigin::Human);
}

#[test]
fn auto_approve_resamples_focus_after_claim_lock_wait_and_restarts_clock() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000ad").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    fixture.install_confirm_hook(false);
    let req = fixture.request(&ask_id, since);

    // Hold WorkspaceLock while the helper starts unfocused, flip the pane to
    // focused during the claim lock wait, then release WorkspaceLock. Because
    // the helper takes the claim before sampling focus, it must see the new
    // focus, press nothing, release the claim, and record a restart floor.
    let lock =
        rimz::disk::lock::WorkspaceLock::acquire(&fixture.env.store().paths().workspace_lock)
            .expect("hold workspace lock");
    let child = fixture
        .helper_cmd(&req, 2_000)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn helper");
    std::thread::sleep(Duration::from_millis(150));
    fixture.set_focused(true);
    drop(lock);

    let out = child.wait_with_output().expect("wait helper");
    assert!(out.status.success(), "{out:?}");
    assert!(
        fixture.write_events().is_empty(),
        "focus gained during claim wait must hold"
    );
    let state = read_strict(fixture.env.store().paths()).unwrap();
    if focus_restarts_clock() {
        assert!(
            state.claims.is_empty(),
            "focus must not settle a claim: {state:?}"
        );
        assert!(
            state.restarts.contains_key(&ask_id),
            "focus gained during claim wait must record a restart floor: {state:?}"
        );

        // Unfocusing immediately still respects the restarted 5-minute clock.
        fixture.set_focused(false);
        run_success(
            &mut fixture.helper_cmd(&req, 2_000),
            "held during fresh delay after lock-wait focus",
        );
        assert!(fixture.write_events().is_empty());

        // Once the restarted delay passes, the helper presses once and confirms.
        fixture.backdate_restart(&ask_id, jiff::Timestamp::now() - DUE_AGE);
        run_success(
            &mut fixture.helper_cmd(&req, 5_000),
            "presses once after lock-wait focus delay elapses",
        );
        assert_eq!(fixture.write_events().len(), 1);
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1);
        assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty());
    } else {
        assert_eq!(state.claims.len(), 1, "{state:?}");
        assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty(), "{state:?}");

        fixture.set_focused(false);
        run_success(
            &mut fixture.helper_cmd(&req, 2_000),
            "still settled unsent after unfocus off Linux",
        );
        assert!(fixture.write_events().is_empty());
    }
}

#[test]
fn auto_approve_marks_keys_sent_before_first_keystroke_reaches_pane() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000ae").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    let req = fixture.request(&ask_id, since);

    // Capture `records/auto-approve.json` synchronously at the exact instant
    // `send-keys` receives the first keystroke, and immediately feed+drain a
    // closing PostToolUse with native answers before `send-keys` returns.
    let claims_path = fixture.env.store().paths().auto_approve_claims.clone();
    let captured_claims = fixture.env.project_root.join("claims-at-send.json");
    let payload_file = fixture.env.project_root.join("sync-confirm-payload.json");
    let payload = json!({
        "hook_event_name": "PostToolUse",
        "session_id": fixture.session_id,
        "tool_name": "AskUserQuestion",
        "tool_response": { "answers": { "Bash: ls -la": "allow" } },
        "cwd": fixture.env.project_root,
    });
    std::fs::write(&payload_file, payload.to_string()).unwrap();
    let rimz_bin = fixture.env.rimz_bin();
    let script = format!(
        "#!/bin/sh\nset -eu\ncp \"{}\" \"{}\"\ncd \"{}\"\n\"{}\" hooks feed --source \"{}\" < \"{}\"\n\"{}\" hooks drain --project-root \"{}\" --once\n",
        claims_path.display(),
        captured_claims.display(),
        fixture.env.project_root.display(),
        rimz_bin.display(),
        fixture.kind,
        payload_file.display(),
        rimz_bin.display(),
        fixture.env.project_root.display(),
    );
    std::fs::write(&fixture.confirm_hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&fixture.confirm_hook)
            .unwrap()
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fixture.confirm_hook, perms).unwrap();
    }

    run_success(
        &mut fixture.helper_cmd(&req, 5_000),
        "auto-approve marks keys_sent before first keystroke",
    );

    let captured_raw =
        std::fs::read_to_string(&captured_claims).expect("claims captured during send-keys");
    let captured: serde_json::Value = serde_json::from_str(&captured_raw).unwrap();
    assert_eq!(
        captured["claims"][0]["keys_sent"],
        json!(true),
        "keys_sent must already be durable when the first keystroke reaches the pane: {captured_raw}"
    );
    let answers: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
        .unwrap()
        .into_iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .collect();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(
        answers[0].from.as_deref(),
        Some(HARNESS_FROM),
        "synchronous hook racing the first keystroke must see keys_sent=true and stamp RimZ origin"
    );
    assert_eq!(answers[0].origin(), EntryOrigin::Harness);
}

#[cfg(target_os = "linux")]
#[test]
fn auto_approve_holds_for_good_on_pane_input_after_ask_even_when_typing_hold_expired_or_off() {
    // 1. Input landed after `ask.since`, and the default 30s typing_hold has
    // long expired: the helper must still treat it as user presence, keep the
    // claim, and never press.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        let ask_id = AskId::parse("ask_00000000000000b4").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let input_ms = (since + Duration::from_secs(10)).as_millisecond() as u64;
        let typing_path = fixture.env.runtime_paths().lane_path("typing.json");
        rimz::disk::atomic::write_temp_then_rename_cache(
            &typing_path,
            &json!({
                "panes": {
                    fixture.pane_id.to_string(): {
                        "tty": null,
                        "atime_s": null,
                        "viewers": [],
                        "quiet_until_ms": 0,
                        "input_ms": input_ms
                    }
                }
            }),
        )
        .unwrap();
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "input after ask with expired typing hold",
        );
        assert!(
            fixture.write_events().is_empty(),
            "input after ask.since must hold even after typing_hold expires"
        );
        let claims = read_strict(fixture.env.store().paths()).unwrap().claims;
        assert_eq!(
            claims.len(),
            1,
            "claim must be kept permanently: {claims:?}"
        );
        assert!(!claims[0].keys_sent, "{claims:?}");
    }

    // 2. With `typing-hold = "off"` and a real tty whose atime advanced after
    // `ask.since` while no client is currently viewing the pane, the helper
    // samples the tty under the pane lock, keeps the claim, and never presses.
    {
        let fixture =
            AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
        run_success(
            fixture
                .env
                .rimz()
                .args(["config", "set", "harness.typing_hold", "off"]),
            "disable typing hold",
        );
        let ask_id = AskId::parse("ask_00000000000000b5").unwrap();
        let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
        let tty = fixture.env.project_root.join("fake-pts-3");
        std::fs::write(&tty, b"").unwrap();
        let baseline_s = (since - Duration::from_secs(60)).as_second() as u64;
        let input_s = (since + Duration::from_secs(20)).as_second() as u64;
        std::fs::File::open(&tty)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(std::time::UNIX_EPOCH + Duration::from_secs(input_s)),
            )
            .unwrap();
        let typing_path = fixture.env.runtime_paths().lane_path("typing.json");
        rimz::disk::atomic::write_temp_then_rename_cache(
            &typing_path,
            &json!({
                "panes": {
                    fixture.pane_id.to_string(): {
                        "tty": tty,
                        "atime_s": baseline_s,
                        "viewers": [],
                        "quiet_until_ms": 0,
                        "input_ms": null
                    }
                }
            }),
        )
        .unwrap();
        fixture.install_confirm_hook(false);
        let req = fixture.request(&ask_id, since);

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "unviewed tty atime advance with typing-hold off",
        );
        assert!(
            fixture.write_events().is_empty(),
            "tty atime advance after ask.since must hold even with typing-hold = off and no viewer"
        );
        let claims = read_strict(fixture.env.store().paths()).unwrap().claims;
        assert_eq!(
            claims.len(),
            1,
            "claim must be kept permanently: {claims:?}"
        );
        assert!(!claims[0].keys_sent, "{claims:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn auto_approve_releases_claim_on_typing_hold_from_input_before_ask() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    run_success(
        fixture
            .env
            .rimz()
            .args(["config", "set", "harness.typing_hold", "10m"]),
        "set typing hold to 10m",
    );
    let ask_id = AskId::parse("ask_00000000000000b6").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    let typing_path = fixture.env.runtime_paths().lane_path("typing.json");
    let write_typing = |input_ms: u64| {
        rimz::disk::atomic::write_temp_then_rename_cache(
            &typing_path,
            &json!({
                "panes": {
                    fixture.pane_id.to_string(): {
                        "tty": null,
                        "atime_s": null,
                        "viewers": [],
                        "quiet_until_ms": 0,
                        "input_ms": input_ms
                    }
                }
            }),
        )
        .unwrap();
    };
    // Input landed 30s before `ask.since` (well outside Linux's 8s atime
    // granularity window), so it is NOT input since the ask, yet it is still
    // inside the 10m typing hold.
    write_typing((since - Duration::from_secs(30)).as_millisecond() as u64);
    fixture.install_confirm_hook(false);
    let req = fixture.request(&ask_id, since);

    run_success(
        &mut fixture.helper_cmd(&req, 500),
        "held transiently by 10m typing hold from before ask",
    );
    assert!(
        fixture.write_events().is_empty(),
        "active typing hold must not press"
    );
    assert!(
        read_strict(fixture.env.store().paths())
            .unwrap()
            .claims
            .is_empty(),
        "input before ask.since inside typing_hold must release the claim for retry"
    );

    // Once the typing hold clears, a retry presses once and confirms.
    write_typing((since - Duration::from_secs(15 * 60)).as_millisecond() as u64);
    run_success(
        &mut fixture.helper_cmd(&req, 5_000),
        "retries and approves once pre-ask typing hold expires",
    );
    assert_eq!(fixture.write_events().len(), 1);
    let claims = read_strict(fixture.env.store().paths()).unwrap().claims;
    assert_eq!(claims.len(), 1);
    assert!(claims[0].keys_sent);
}

#[test]
fn auto_approve_resamples_focus_after_mark_sent_and_restarts_clock_without_pressing_or_stranding() {
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000b7").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    fixture.install_confirm_hook(false);
    let req = fixture.request(&ask_id, since);

    let mut cmd = fixture.helper_cmd(&req, 500);
    cmd.env(
        "RIMZ_TEST_AA_FOCUS_ON_SENT",
        &fixture.env.store().paths().auto_approve_claims,
    );
    run_success(
        &mut cmd,
        "late visit after mark_sent must abort before sending keys",
    );
    assert!(
        fixture.write_events().is_empty(),
        "a focus visit sampled after mark_sent must send nothing"
    );
    let state = read_strict(fixture.env.store().paths()).unwrap();
    assert!(
        state.claims.iter().all(|claim| !claim.keys_sent),
        "aborted post-mark_sent visit must leave no keys_sent: true claim on disk: {state:?}"
    );
    assert!(
        !rimz::store::auto_approve::is_sent(fixture.env.store().paths(), &ask_id),
        "aborted post-mark_sent visit must not leave is_sent true"
    );
    assert!(
        fixture.assist_stats()["events"]
            .as_array()
            .unwrap()
            .is_empty(),
        "aborted post-mark_sent visit must not record an assist"
    );
    if focus_restarts_clock() {
        assert!(
            state.claims.is_empty(),
            "post-mark_sent focus hold must drop the reservation instead of settling: {state:?}"
        );
        assert!(
            state.restarts.contains_key(&ask_id),
            "aborted post-mark_sent focus visit must record a restart floor: {state:?}"
        );

        // Immediate retry respects the restart floor and presses nothing.
        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "immediate retry waits for restarted delay",
        );
        assert!(fixture.write_events().is_empty());

        // Once the restarted delay passes, the helper presses once and settles.
        fixture.backdate_restart(&ask_id, jiff::Timestamp::now() - DUE_AGE);
        run_success(
            &mut fixture.helper_cmd(&req, 5_000),
            "presses once after post-mark_sent focus delay passes",
        );
        assert_eq!(fixture.write_events().len(), 1);
        let state = read_strict(fixture.env.store().paths()).unwrap();
        assert_eq!(state.claims.len(), 1);
        assert!(state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty());
    } else {
        assert_eq!(state.claims.len(), 1, "{state:?}");
        assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
        assert!(state.restarts.is_empty(), "{state:?}");

        run_success(
            &mut fixture.helper_cmd(&req, 500),
            "retry respects settled unsent claim off Linux",
        );
        assert!(fixture.write_events().is_empty());
    }
}

#[test]
fn auto_approve_honours_trunk_seen_request_without_pressing() {
    // Trunk wire shape sent by an older sidebar host (or a non-Linux host on
    // focus): `"reason":"seen"` for a due ask with nobody focused must settle
    // the claim unsent and send no keystrokes.
    let fixture =
        AutoApproveFixture::new(MuxName::Tmux, "claude", Some(PermissionMode::AutoApprove));
    let ask_id = AskId::parse("ask_00000000000000b8").unwrap();
    let since = fixture.open_ask(AskKind::Permission, &ask_id, DUE_AGE);
    fixture.install_confirm_hook(false);

    let trunk_seen_json = json!({
        "workspace_id": fixture.env.workspace_id,
        "kind": fixture.kind,
        "agent_id": fixture.session_id,
        "pane_id": fixture.pane_id,
        "label": format!("@{}", fixture.kind),
        "ask_id": ask_id,
        "ask_since": since,
        "reason": "seen",
    })
    .to_string();
    let mut cmd = fixture.rimz_with_mux();
    cmd.env("RIMZ_MESSAGE_INTERVAL_MS", "0")
        .env("RIMZ_TEST_AUTO_APPROVE_CONFIRM_MS", "500")
        .args(["agents", "auto-approve", "--request", &trunk_seen_json]);
    run_success(&mut cmd, "trunk seen request must settle unsent");

    assert!(
        fixture.write_events().is_empty(),
        "trunk seen request must never press keys even past delay with nobody focused"
    );
    let state = read_strict(fixture.env.store().paths()).unwrap();
    assert_eq!(
        state.claims.len(),
        1,
        "trunk seen request must record a settled claim: {state:?}"
    );
    assert!(!state.claims[0].keys_sent && !state.claims[0].provisional);
    assert!(state.restarts.is_empty());
    assert!(
        fixture.assist_stats()["events"]
            .as_array()
            .unwrap()
            .is_empty(),
        "trunk seen request must record no assist"
    );

    // A later Due request for the same ask still presses nothing.
    let due_req = fixture.request(&ask_id, since);
    run_success(
        &mut fixture.helper_cmd(&due_req, 500),
        "later due request respects settled seen claim",
    );
    assert!(fixture.write_events().is_empty());
}

#[test]
fn antigravity_auto_approve_presses_one_without_enter_and_ignores_non_auto_cycle_mode() {
    use rimz::agents::PROVIDER_PERMISSION_ASK_EVENT;

    // 1. Eligible Auto-mode statusline ask presses bare `1` (no Enter), confirms on statusline
    // clear (flag omitted, agent_state working), and records assist + harness transcript.
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let fixture =
            AutoApproveFixture::new(mux, "antigravity", Some(PermissionMode::AutoApprove));
        let since = jiff::Timestamp::now() - DUE_AGE;
        // Stage the open ask via the real synthetic permission-ask frame at DUE_AGE ago.
        let open_payload = json!({
            "conversation_id": fixture.session_id,
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        });
        fixture.stage_event_at(Some(PROVIDER_PERMISSION_ASK_EVENT), open_payload, since);
        fixture.env.drain_hooks();

        let ask = fixture
            .open_permission_ask()
            .expect("antigravity permission ask opened");
        assert_eq!(ask.kind, AskKind::Permission);
        assert_eq!(ask.granted_mode, Some(PermissionMode::Auto));
        assert_eq!(ask.native_key, None);
        assert_eq!(ask.since, since);

        // Seed the sidecar as the live statusline open would have written, then configure
        // the confirm hook to feed the clearing statusline payload + drain.
        let mut pending_ctx = rimz::agents::AgentContext::new("antigravity", since);
        pending_ctx.settle = Some(rimz::agents::TurnSettle::new(
            since,
            rimz::agents::TurnSettleOutcome::NativeWait,
        ));
        let pending_obs = rimz::agents::context::ContextObservation {
            agent_id: fixture.session_id.as_str().into(),
            context: pending_ctx,
            provider_at_rest: false,
            provider_permission_pending: Some(true),
            turn_error_observed: false,
        };
        rimz::store::agent_context::write_observation(
            &fixture.env.runtime_paths(),
            "antigravity",
            &pending_obs,
            None,
            |_| true,
        )
        .unwrap();

        let close_payload = json!({
            "conversation_id": fixture.session_id,
            "agent_state": "working",
            "cycle_mode": "auto",
        });
        let close_file = fixture.env.project_root.join("agy-close-statusline.json");
        std::fs::write(&close_file, close_payload.to_string()).unwrap();
        let rimz_bin = fixture.env.rimz_bin();
        let script = format!(
            "#!/bin/sh\nset -eu\ncd \"{}\"\n\"{}\" statusline feed --source antigravity < \"{}\"\n\"{}\" hooks drain --project-root \"{}\" --once\n",
            fixture.env.project_root.display(),
            rimz_bin.display(),
            close_file.display(),
            rimz_bin.display(),
            fixture.env.project_root.display(),
        );
        std::fs::write(&fixture.confirm_hook, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fixture.confirm_hook)
                .unwrap()
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fixture.confirm_hook, perms).unwrap();
        }

        let req = fixture.request(&ask.id, ask.since);
        run_success(
            &mut fixture.helper_cmd(&req, 5_000),
            &format!("antigravity auto-approve ({mux:?})"),
        );

        let writes = fixture.write_events();
        assert_eq!(
            writes.len(),
            1,
            "expected exactly one keystroke ({mux:?}): {writes:?}"
        );
        assert!(
            writes[0].contains('1'),
            "expected Antigravity once-allow key `1` ({mux:?}): {writes:?}"
        );
        assert!(
            !writes[0].contains("Enter"),
            "Antigravity once-allow must not send Enter ({mux:?}): {writes:?}"
        );
        assert_eq!(
            fixture.open_permission_ask(),
            None,
            "clearing statusline must close the ask ({mux:?})"
        );
        let stats = fixture.assist_stats();
        assert_eq!(stats["rollup"]["auto_approvals"], 1, "{stats}");
        let events: Vec<_> = stats["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["assist"] == "auto_approve")
            .collect();
        assert_eq!(events.len(), 1, "{stats}");
        assert_eq!(events[0]["outcome"], "confirmed", "{stats}");
        let answers: Vec<_> = rimz::transcript::read_all(fixture.env.store().paths())
            .unwrap()
            .into_iter()
            .filter(|entry| entry.entry == TranscriptKind::Answer)
            .collect();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0].id.as_ref(), Some(&ask.id));
        assert_eq!(answers[0].from.as_deref(), Some(HARNESS_FROM));
        assert_eq!(answers[0].origin(), EntryOrigin::Harness);
    }

    // 2. Non-auto cycle_mode stays manual and is never pressed.
    let fixture = AutoApproveFixture::new(
        MuxName::Tmux,
        "antigravity",
        Some(PermissionMode::AutoApprove),
    );
    let since = jiff::Timestamp::now() - DUE_AGE;
    let non_auto_payload = json!({
        "conversation_id": fixture.session_id,
        "agent_state": "tool_use",
        "cycle_mode": "accept-edits",
        "tool_confirmation_pending": true,
    });
    fixture.stage_event_at(Some(PROVIDER_PERMISSION_ASK_EVENT), non_auto_payload, since);
    fixture.env.drain_hooks();

    let ask = fixture
        .open_permission_ask()
        .expect("non-auto ask still opens");
    assert_eq!(ask.granted_mode, None);
    let req = fixture.request(&ask.id, ask.since);
    run_success(&mut fixture.helper_cmd(&req, 500), "non-auto stays manual");
    assert!(
        fixture.write_events().is_empty(),
        "non-auto cycle_mode must send no keys"
    );
}
