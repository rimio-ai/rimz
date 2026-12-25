use super::*;

struct Fixture {
    env: Env,
    kind: String,
    bin: PathBuf,
    clients: PathBuf,
    trace: PathBuf,
    panes: PathBuf,
    tty: PathBuf,
}

impl Fixture {
    fn new(running: bool) -> Self {
        Self::for_kind("claude", running)
    }

    fn for_kind(kind: &str, running: bool) -> Self {
        let fixture = Self::bare(kind);
        fixture.seed_lifecycle(
            running,
            jiff::Timestamp::now() - Duration::from_secs(3),
            None,
        );
        fixture
    }

    /// Build a fixture with workspace, hooks, tmux shim, pane frame, and typing state, without
    /// appending lifecycle events yet so callers with timed caches can finish setup before
    /// sampling `Timestamp::now()`.
    fn bare(kind: &str) -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks(kind);
        let program = rimz::agents::spec_by_kind(kind)
            .and_then(|spec| spec.launch.program)
            .unwrap_or(kind);
        let bin = env.project_root.join("bin");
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
        let clients = env.project_root.join("clients.txt");
        std::fs::write(&clients, "").unwrap();
        let trace = env.project_root.join("tmux.log");
        let pane_id = PaneId::from_parts(MuxName::Tmux, "%3");
        let mut pane = agent_pane(&env, program);
        pane.pane_id = pane_id;
        pane.session_name = env.resolve_workspace(&env.project_root).session_name;
        let panes = env.write_pane_fixture(std::slice::from_ref(&pane));
        let frame = rimz::sidebar::frame::assemble_frame(
            vec![pane],
            rimz::utils::time::unix_now_ms(),
            env.resolve_workspace(&env.project_root).session_name,
        );
        rimz::disk::atomic::write_temp_then_rename_cache(
            &env.runtime_paths().pane_frame_path(),
            &frame,
        )
        .unwrap();
        let tty = env.project_root.join("pane-tty");
        std::fs::write(&tty, b"").unwrap();
        rimz::disk::atomic::write_temp_then_rename_cache(
            &env.runtime_paths().lane_path("typing.json"),
            &serde_json::json!({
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
        let fixture = Self {
            env,
            kind: kind.to_owned(),
            bin,
            clients,
            trace,
            panes,
            tty,
        };
        // A future second leaves at least two seconds for assertions at whole-second resolution.
        fixture.input();
        fixture
    }

    /// Append the initial lifecycle events at `anchor`. Pass `agent_pid` when `anchor` predates
    /// `session_death::GHOST_SESSION_TTL_SECS` (3 hours), since
    /// `SidebarSnapshot::reap_stale_sessions` drops older ownerless rows as ghosts; leave it
    /// `None` otherwise so spawned `rimz` children do not match the test runner's pid as self.
    fn seed_lifecycle(&self, running: bool, anchor: jiff::Timestamp, agent_pid: Option<u32>) {
        let pane_id = PaneId::from_parts(MuxName::Tmux, "%3");
        for signal in [
            LifecycleSignal::Registered,
            LifecycleSignal::TurnStarted { turn_id: None },
        ]
        .into_iter()
        .chain((!running).then_some(LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        })) {
            let mut observation =
                AgentLifecycleObservation::new(Some("typing-session".into()), signal);
            observation.pane_id = Some(pane_id.clone());
            observation.worktree_path = Some(self.env.project_root.display().to_string());
            observation.agent_pid = agent_pid;
            let mut event = EventEnvelope::agent_lifecycle(
                self.env.workspace_id.clone(),
                "rimz-test",
                &self.kind,
                "typing-test",
                &observation,
            );
            event.timestamp = anchor;
            self.env.store().append_event(&event).unwrap();
        }
    }

    fn command(&self) -> std::process::Command {
        let mut cmd = self.env.rimz();
        cmd.env(
            "PATH",
            format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("RIMZ_TEST_TYPING_CLIENTS", &self.clients)
        .env("RIMZ_TEST_TYPING_TRACE", &self.trace)
        .env(
            "RIMZ_TEST_TYPING_SESSION",
            self.env
                .resolve_workspace(&self.env.project_root)
                .session_name,
        )
        .env("RIMZ_TEST_PANE_LIST", &self.panes)
        .args(["--mux", "tmux"]);
        cmd
    }

    fn input(&self) {
        let input_s = u64::try_from(jiff::Timestamp::now().as_second()).unwrap() + 1;
        let quiet_ms = self.typing_record()["panes"]["tmux:%3"]["quiet_until_ms"]
            .as_u64()
            .unwrap_or(0);
        self.tty_input_at(input_s.max(quiet_ms.div_ceil(1_000)));
        let client_input_s = if cfg!(target_os = "linux") {
            1
        } else {
            input_s
        };
        std::fs::write(
            &self.clients,
            format!("human|%3|{client_input_s}|root||focused\n"),
        )
        .unwrap();
    }

    fn tty_input_at(&self, input_s: u64) {
        std::fs::File::open(&self.tty)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(std::time::UNIX_EPOCH + Duration::from_secs(input_s)),
            )
            .unwrap();
    }

    fn typing_record(&self) -> serde_json::Value {
        serde_json::from_slice(
            &std::fs::read(self.env.runtime_paths().lane_path("typing.json")).unwrap(),
        )
        .unwrap()
    }

    fn clear_input(&self) {
        self.tty_input_at(1);
        std::fs::write(&self.clients, "human|%3|1|root||focused\n").unwrap();
    }

    /// A hold no host load outlasts between the input and the send it holds: `expire` ends it.
    fn long_hold(&self) {
        run_success(
            self.command()
                .args(["config", "set", "harness.typing_hold", "2m"]),
            "long hold",
        );
    }

    fn record(&self) -> MessageRecord {
        self.env
            .store()
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|r| r.body == MessageBody::Prompt)
            .unwrap()
    }

    fn reads(&self) -> usize {
        trace_lines(&self.trace)
            .iter()
            .filter(|line| line.starts_with("list-clients "))
            .count()
    }

    fn writes(&self) -> usize {
        trace_lines(&self.trace)
            .iter()
            .filter(|line| line.starts_with("load-buffer ") || line.starts_with("send-keys "))
            .count()
    }

    /// Ends `record`'s typing hold as its deadline passing would: the typing record holds no
    /// input, the terminal shows none newer, and the stored hold of a record still open is due.
    fn expire(&self, record: &MessageRecord) {
        let mut typing = self.typing_record();
        typing["panes"]["tmux:%3"]["input_ms"] = serde_json::Value::Null;
        rimz::disk::atomic::write_temp_then_rename_cache(
            &self.env.runtime_paths().lane_path("typing.json"),
            &typing,
        )
        .unwrap();
        self.clear_input();
        let store = self.env.store();
        let Some(mut open) = store
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|open| open.message_id == record.message_id)
        else {
            return;
        };
        let now = jiff::Timestamp::now();
        open.typing_hold.as_mut().expect("the record is held").until = now;
        open.retry_after = Some(now);
        store.queue_message(&open, "room").unwrap();
    }
}

#[test]
fn boundary_hold_keeps_the_claim_budget_and_is_explained_without_mux_reads() {
    let fixture = Fixture::new(false);
    fixture.long_hold();
    let output = run_success(
        fixture.command().args(["message", "@claude", "go"]),
        "held boundary",
    );
    let record = fixture.record();
    assert_eq!(record.status, MessageStatus::Queued);
    assert_eq!(record.attempts, 0);
    // A held record keeps no pane: the replay below writes to the pane the agent
    // holds when the hold expires.
    assert_eq!(record.pane_id, None);
    let value = serde_json::to_value(&record).unwrap();
    assert_eq!(value["retry_after"], value["typing_hold"]["until"]);
    assert!(value["typing_hold"]["until"].is_string(), "{value}");
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.contains("held")
            && receipt.contains("someone is using")
            && receipt.contains(&record.message_id.shown()),
        "{receipt}"
    );
    assert_eq!(fixture.writes(), 0);
    let reads = fixture.reads();
    run_success(
        fixture.command().args([
            "message",
            "deliver",
            "--message-id",
            record.message_id.as_str(),
        ]),
        "stored hold",
    );
    let shown = run_success(
        fixture
            .command()
            .args(["message", "show", record.message_id.as_str()]),
        "show hold",
    );
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("typing hold") && shown.contains("retry"),
        "{shown}"
    );
    let shown = run_success(
        fixture
            .command()
            .args(["message", "show", record.message_id.as_str(), "--json"]),
        "show hold json",
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        shown["delivery"]["check"]["typing_hold"]["until"],
        value["typing_hold"]["until"]
    );
    assert_eq!(fixture.reads(), reads);
    fixture.expire(&record);
    run_success(
        fixture.command().args(["message", "sweep"]),
        "expired hold sweep",
    );
    assert_eq!(fixture.record().status, MessageStatus::Sent);
    assert_eq!(fixture.record().attempts, 1);
    assert!(fixture.writes() > 0);
}

#[test]
fn typing_hold_deadline_survives_fifo_and_condition_sweep_deferrals() {
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for older_sent in [true, false] {
        let fixture = Fixture::new(false);
        run_success(
            fixture
                .command()
                .args(["config", "set", "harness.typing_hold", "2m"]),
            "long hold",
        );
        let store = fixture.env.store();
        let agent = store.snapshot().unwrap().agents[0].clone();
        if older_sent {
            let previous = MessageRecord::new(
                fixture.env.workspace_id.clone(),
                &agent,
                "previous".into(),
                DeliveryGate::Any,
            )
            .with_pane_id(PaneId::from_parts(MuxName::Tmux, "%3"));
            store.queue_message(&previous, "room").unwrap();
            store.record_sent_batch(&[previous], "room").unwrap();
        }
        run_success(
            fixture
                .command()
                .args(["message", "--steer", "@claude", "go"]),
            "held steer",
        );
        let mut held = store
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|r| r.text == "go")
            .unwrap();
        if !older_sent {
            held.after.push(rimz::store::message::AfterCondition {
                kind: agent.kind,
                agent_id: "missing-upstream".into(),
                agent_name: None,
                launch_id: None,
                address: "@upstream".into(),
                met_at: None,
            });
            store.queue_message(&held, "room").unwrap();
        }
        expected.push(held.typing_hold.map(|hold| hold.until));
        run_success(fixture.command().args(["message", "sweep"]), "held sweep");
        let held = store
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|r| r.message_id == held.message_id)
            .unwrap();
        observed.push(held.retry_after);
        assert_eq!(fixture.writes(), 0);
    }
    assert_eq!(observed, expected);
}

#[test]
fn held_live_sends_replay_as_themselves_while_the_receiver_is_running() {
    for flags in [
        vec!["--steer"],
        vec!["--steer", "--force"],
        vec!["--interrupt"],
    ] {
        let fixture = Fixture::new(true);
        fixture.long_hold();
        let output = run_success(
            fixture
                .command()
                .arg("message")
                .args(&flags)
                .args(["@claude", "go"]),
            "held live send",
        );
        let record = fixture.record();
        assert_eq!(record.status, MessageStatus::Queued, "{flags:?}");
        assert_eq!(record.attempts, 0);
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(
            receipt.contains("held") && receipt.contains("someone is using"),
            "{flags:?}: {receipt}"
        );
        let expected = if flags[0] == "--steer" {
            "steer"
        } else {
            "interrupt"
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["typing_hold"]["replay"], expected);
        assert_eq!(
            value["typing_hold"]["force"].as_bool().unwrap_or(false),
            flags.contains(&"--force"),
            "{flags:?}: {value}"
        );
        let output = run_success(
            fixture
                .command()
                .args(["message", "steer", record.message_id.as_str()]),
            "steer held record",
        );
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(receipt.contains("held"), "{receipt}");
        assert_eq!(fixture.writes(), 0);
        fixture.expire(&record);
        run_success(fixture.command().args(["message", "sweep"]), "replay sweep");
        assert_eq!(fixture.record().status, MessageStatus::Sent, "{flags:?}");
        assert!(fixture.writes() > 0);
    }
}

/// A hard compaction a person's typing holds types nothing, so it leaves what the same request
/// without `--hard` leaves: the command waits for the turn boundary with no live replay, no
/// continue is owed past a stop, and the receipt is the soft one.
#[test]
fn a_held_hard_compaction_types_nothing_and_leaves_what_the_soft_request_leaves() {
    let fixture = Fixture::new(true);
    fixture.long_hold();
    run_success(
        fixture
            .command()
            .args(["config", "set", "resume.auto_continue_text", "keep going"]),
        "continue text",
    );
    let output = run_success(
        fixture
            .command()
            .args(["agents", "compact", "--hard", "@claude"]),
        "held hard compaction",
    );
    assert_eq!(fixture.writes(), 0);
    let receipt = String::from_utf8_lossy(&output.stdout);
    assert!(
        receipt.starts_with("queued compaction for @claude (")
            && receipt
                .trim_end()
                .ends_with("delivers at its next turn boundary, with no continue after"),
        "{receipt}"
    );
    let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(
        (live[0].body, live[0].status),
        (MessageBody::Command, MessageStatus::Queued)
    );
    let hold = &serde_json::to_value(&live[0]).unwrap()["typing_hold"];
    assert!(
        hold["until"].is_string() && hold["replay"].is_null(),
        "{hold}"
    );
    assert_eq!(
        history
            .iter()
            .filter(|record| record.past_stop)
            .map(|record| record.status)
            .collect::<Vec<_>>(),
        [MessageStatus::Canceled]
    );
    let row = fixture.env.store().snapshot().unwrap().agents[0].clone();
    assert!(!row.ends_turn_for_rimz(jiff::Timestamp::now()));
    assert!(
        row.soft_compact
            .and_then(|mark| mark.continue_owed)
            .is_none()
    );
    run_success(fixture.command().args(["message", "sweep"]), "sweep");
    assert_eq!(fixture.writes(), 0);
}

/// A hard request that joins a queued self-compaction and whose attempt a typing hold refuses
/// leaves the continue the agent's own request owed, as the join without `--hard` does.
#[test]
fn a_held_hard_join_keeps_the_continue_owed_before_it() {
    let fixture = Fixture::new(true);
    fixture.long_hold();
    run_success(
        fixture
            .command()
            .args(["config", "set", "resume.auto_continue_text", "keep going"]),
        "continue text",
    );
    run_success(
        fixture
            .command()
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "typing-session")
            .args(["agents", "compact", "@claude"]),
        "own compaction",
    );
    let command = fixture
        .env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.body == MessageBody::Command)
        .unwrap();
    let output = run_success(
        fixture
            .command()
            .args(["agents", "compact", "--hard", "@claude"]),
        "held hard join",
    );
    assert_eq!(fixture.writes(), 0);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        format!(
            "compaction {} is already queued for {}; delivers at its next turn boundary, \
             then continues it if nothing else is waiting",
            command.message_id.shown(),
            rimz::address::handle_with_name("@claude", command.agent_name.as_deref())
        )
    );
    let live = fixture.env.store().list_messages().unwrap();
    let continues: Vec<_> = live
        .iter()
        .filter(|record| record.follows_command.as_ref() == Some(&command.message_id))
        .map(|record| (record.status, record.past_stop, record.text.as_str()))
        .collect();
    assert_eq!(
        continues,
        [(MessageStatus::Queued, false, "keep going")],
        "{live:?}"
    );
    let row = fixture.env.store().snapshot().unwrap().agents[0].clone();
    assert!(!row.ends_turn_for_rimz(jiff::Timestamp::now()));
    assert!(
        row.soft_compact
            .and_then(|mark| mark.continue_owed)
            .is_some_and(|owed| !owed.past_stop),
        "the self-request's continue is still owed"
    );
}

#[test]
fn pushing_a_held_boundary_message_replays_it_in_the_requested_live_mode() {
    for (verb, force) in [("steer", false), ("steer", true), ("interrupt", false)] {
        let fixture = Fixture::new(false);
        fixture.long_hold();
        run_success(
            fixture.command().args(["message", "@claude", "go"]),
            "held boundary",
        );
        let record = fixture.record();
        assert_eq!(record.status, MessageStatus::Queued);
        let mut push = fixture.command();
        push.args(["message", verb, record.message_id.as_str()]);
        if force {
            push.arg("--force");
        }
        let output = run_success(&mut push, "push held record");
        assert!(String::from_utf8_lossy(&output.stdout).contains("held"));
        let held = fixture.record();
        let encoded = serde_json::to_value(&held).unwrap();
        assert_eq!(encoded["typing_hold"]["replay"], verb);
        assert_eq!(
            encoded["typing_hold"]["force"].as_bool().unwrap_or(false),
            force
        );
        assert!(!held.force);
        let mut observation = AgentLifecycleObservation::new(
            Some("typing-session".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%3"));
        fixture
            .env
            .store()
            .append_event(&EventEnvelope::agent_lifecycle(
                fixture.env.workspace_id.clone(),
                "rimz-test",
                "claude",
                "typing-test",
                &observation,
            ))
            .unwrap();
        assert_eq!(
            fixture.env.store().snapshot().unwrap().agents[0].status,
            rimz::agents::AgentStatus::Running
        );
        fixture.expire(&held);
        run_success(fixture.command().args(["message", "sweep"]), "replay sweep");
        assert_eq!(fixture.record().status, MessageStatus::Sent, "{verb}");
    }
}

#[test]
fn cancellation_after_pacing_stops_before_any_pane_write() {
    let fixture = Fixture::new(false);
    fixture.clear_input();
    let before = DeliveryRendezvous::new(&fixture.env, "cancel-before-write");
    let child = fixture
        .command()
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "@claude", "go"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    let claimed = fixture.record();
    assert_eq!(claimed.status, MessageStatus::Claimed);
    fixture
        .env
        .store()
        .cancel_message(&claimed.message_id, "room", "withdrawn before write")
        .unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.writes(), 0);
    assert!(
        !fixture
            .env
            .read_events()
            .iter()
            .any(|event| event.method == "message.sent")
    );
}

#[test]
fn typing_hold_only_bypasses_for_forced_interrupt_forced_keepalive_disabled_setting_or_read_failure()
 {
    let mut observed = Vec::new();
    for case in [
        "boundary",
        "forced-steer",
        "polite-keepalive",
        "forced-interrupt",
        "forced-keepalive",
        "off",
        "read-error",
    ] {
        let fixture = Fixture::new(false);
        if let Some(forced) = case.strip_suffix("-keepalive").map(|kind| kind == "forced") {
            fixture.keepalive_config();
            run_success(
                &mut fixture.keepalive_command(&fixture.keepalive(forced)),
                case,
            );
            observed.push(fixture.pings()[0].status);
            continue;
        }
        if case == "off" {
            run_success(
                fixture
                    .command()
                    .args(["config", "set", "harness.typing_hold", "off"]),
                "disable hold",
            );
        }
        if case == "read-error" {
            std::fs::remove_file(&fixture.clients).unwrap();
        }
        let mut cmd = fixture.command();
        cmd.arg("message");
        if case == "forced-steer" {
            cmd.args(["--steer", "--force"]);
        }
        if case == "forced-interrupt" {
            cmd.args(["--interrupt", "--force"]);
        }
        run_success(cmd.args(["@claude", "go"]), case);
        observed.push(fixture.record().status);
    }
    assert_eq!(
        observed,
        [
            MessageStatus::Queued,
            MessageStatus::Queued,
            MessageStatus::Errored,
            MessageStatus::Sent,
            MessageStatus::Sent,
            MessageStatus::Sent,
            MessageStatus::Sent
        ]
    );
}

#[test]
fn input_after_the_pacer_is_seen_before_any_paste_or_sent_record() {
    let fixture = Fixture::new(false);
    fixture.clear_input();
    let before = DeliveryRendezvous::new(&fixture.env, "typing-before-write");
    let child = fixture
        .command()
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args(["message", "@claude", "go"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    fixture.input();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.record().status, MessageStatus::Queued);
    assert_eq!(fixture.record().attempts, 0);
    assert_eq!(fixture.writes(), 0);
    assert!(
        !fixture
            .env
            .read_events()
            .iter()
            .any(|e| e.method == "message.sent")
    );
}

#[test]
fn compact_first_prompt_hold_never_repeats_the_compact() {
    let fixture = Fixture::new(false);
    fixture.long_hold();
    seed_context_fill(&fixture.env, "typing-session", 80);
    fixture.clear_input();
    let before = DeliveryRendezvous::new(&fixture.env, "typing-compact-write");
    let child = fixture
        .command()
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args([
            "message",
            "--steer",
            "--smart-compact",
            "70%",
            "@claude",
            "go",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    before.arrive().write_all(&[1]).unwrap();
    let mut release = before.arrive();
    fixture.input();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(record.status, MessageStatus::Queued);
    assert_eq!(record.auto_compact, None);
    let commands = fixture
        .env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .filter(|r| r.body == MessageBody::Command)
        .count();
    assert_eq!(commands, 1);
    fixture.expire(&record);
    run_success(
        fixture.command().args(["message", "sweep"]),
        "compact replay",
    );
    assert_eq!(fixture.record().status, MessageStatus::Sent);
    assert_eq!(
        fixture
            .env
            .store()
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|r| r.body == MessageBody::Command)
            .count(),
        commands
    );
}

impl Fixture {
    fn keepalive_config(&self) {
        for (key, value) in [
            ("harness.keep_warm", "2h"),
            ("harness.keep_warm_min_ttl", "off"),
            ("harness.prompt_cache_ttl.claude", "61s"),
        ] {
            run_success(
                self.command().args(["config", "set", key, value]),
                "keepalive config",
            );
        }
    }

    fn keepalive(&self, forced: bool) -> rimz::harness::cache_keepalive::CacheKeepaliveRequest {
        let snapshot = self.env.store().snapshot().unwrap();
        let heartbeats = rimz::agent_activity::read_for_keys(
            &self.env.runtime_paths(),
            snapshot
                .agents
                .iter()
                .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
        );
        let snapshot = snapshot.with_agent_activity(&heartbeats);
        let agent = snapshot.agents[0].clone();
        rimz::harness::cache_keepalive::CacheKeepaliveRequest {
            workspace_id: self.env.workspace_id.clone(),
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: PaneId::from_parts(MuxName::Tmux, "%3"),
            anchor: agent.request_key().unwrap(),
            label: format!("@{}", agent.kind),
            forced,
        }
    }

    fn keepalive_command(
        &self,
        request: &rimz::harness::cache_keepalive::CacheKeepaliveRequest,
    ) -> std::process::Command {
        let mut cmd = self.command();
        cmd.args(rimz::child_process::agent_helper_argv(
            "cache-keepalive",
            request,
        ));
        cmd
    }

    fn pings(&self) -> Vec<MessageRecord> {
        let (mut messages, history) = self.env.store().list_messages_and_history().unwrap();
        messages.extend(history);
        messages.retain(|r| {
            matches!(
                r.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::CacheKeepalive
                }
            )
        });
        messages.sort_by(|a, b| a.message_id.cmp(&b.message_id));
        messages
    }

    fn keepalive_assists(&self) -> Vec<(bool, bool, Option<String>)> {
        rimz::harness::assist_log::recent(&self.env.rimz_home().join("logs"), None)
            .into_iter()
            .filter_map(|record| match record.assist {
                rimz::harness::assist_log::Assist::CacheKeepalive {
                    forced,
                    delivered,
                    error,
                    ..
                } => Some((forced, delivered, error)),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_held_record_ahead_retries_while_a_polite_ping_misses_and_a_forced_one_delivers_first() {
    for ahead in ["compaction", "message"] {
        let fixture = Fixture::new(false);
        fixture.keepalive_config();
        fixture.long_hold();
        run_success(
            &mut fixture.keepalive_command(&fixture.keepalive(false)),
            "held ping",
        );
        let pings = fixture.pings();
        assert_eq!(pings.len(), 1, "{ahead}: {pings:?}");
        assert_eq!(pings[0].status, MessageStatus::Errored);
        assert!(
            pings[0]
                .last_error
                .as_ref()
                .is_some_and(|r| r.contains("someone is using")),
            "{ahead}: {pings:?}"
        );
        let args: &[&str] = match ahead {
            "compaction" => &["agents", "compact", "@claude"],
            _ => &["message", "@claude", "go"],
        };
        run_success(fixture.command().args(args), ahead);
        let held = || {
            fixture
                .env
                .store()
                .list_messages()
                .unwrap()
                .into_iter()
                .find(|r| r.body == MessageBody::Command || r.text == "go")
                .unwrap()
        };
        let before = held();
        assert_eq!(before.status, MessageStatus::Queued, "{ahead}");
        assert_eq!(before.attempts, 0, "{ahead}");
        assert!(before.typing_hold.is_some(), "{ahead}: {before:?}");
        assert_eq!(fixture.writes(), 0, "{ahead}");

        // The forced ping passes the typing hold and the held record's place in the queue.
        fixture.input();
        run_success(
            &mut fixture.keepalive_command(&fixture.keepalive(true)),
            "forced ping past the held record",
        );
        let pings = fixture.pings();
        assert_eq!(pings.len(), 2, "{ahead}: {pings:?}");
        assert_eq!(pings[1].status, MessageStatus::Sent, "{ahead}: {pings:?}");
        assert_eq!(pings[1].batch_id, None, "{ahead}: the ping claims alone");
        assert_eq!(held(), before, "{ahead}: the held record is untouched");
        let writes = fixture.writes();
        assert!(writes > 0, "{ahead}");

        // Past its hold, the record still waits while the ping is unacknowledged, then delivers.
        fixture.expire(&before);
        run_success(
            fixture.command().args(["message", "sweep"]),
            "ping in flight",
        );
        assert_eq!(held().status, MessageStatus::Queued, "{ahead}");
        assert_eq!(fixture.writes(), writes, "{ahead}");
        let store = fixture.env.store();
        let agent = store.snapshot().unwrap().agents[0].clone();
        let acked = store
            .confirm_delivered_for_card(
                &agent.kind,
                &agent.agent_id,
                None,
                rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
                "room",
            )
            .unwrap();
        assert_eq!(
            acked.iter().map(|r| &r.message_id).collect::<Vec<_>>(),
            [&pings[1].message_id],
            "{ahead}"
        );
        run_success(fixture.command().args(["message", "sweep"]), "retry");
        assert_eq!(held().status, MessageStatus::Sent, "{ahead}");
        assert_eq!(held().attempts, 1, "{ahead}");
    }
}

#[test]
fn a_held_polite_ping_misses_and_the_forced_ping_delivers_past_the_hold() {
    let fixture = Fixture::new(false);
    fixture.keepalive_config();
    run_success(
        &mut fixture.keepalive_command(&fixture.keepalive(false)),
        "held ping",
    );
    assert_eq!(fixture.writes(), 0);

    // The hold is live before the pane lock and again under it, after the pacer.
    fixture.input();
    let before = DeliveryRendezvous::new(&fixture.env, "forced-ping-write");
    let child = fixture
        .keepalive_command(&fixture.keepalive(true))
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before
        .arrive_timeout(Duration::from_secs(10))
        .expect("the forced ping reaches the pane write past the typing hold");
    fixture.input();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let pings = fixture.pings();
    assert_eq!(pings.len(), 2, "{pings:?}");
    assert_eq!(pings[1].status, MessageStatus::Sent, "{pings:?}");
    assert!(pings[1].forced_keepalive, "{pings:?}");
    assert!(
        trace_lines(&fixture.trace)
            .iter()
            .any(|line| line.starts_with("load-buffer ")),
        "the forced ping reached the pane"
    );
    let assists = fixture.keepalive_assists();
    assert_eq!(assists.len(), 2, "{assists:?}");
    assert!(
        !assists[0].0
            && !assists[0].1
            && assists[0]
                .2
                .as_ref()
                .is_some_and(|error| error.contains("someone is using")),
        "the polite miss says the typing hold refused it: {assists:?}"
    );
    assert_eq!(
        assists[1],
        (true, true, None),
        "the forced send says forced"
    );
}

#[test]
fn a_ping_whose_cache_went_cold_under_the_pane_lock_is_never_pasted() {
    let fixture = Fixture::new(false);
    fixture.keepalive_config();
    // A 10 s lifetime with an 8 s margin: the 3 s old anchor is due and goes cold during the hold.
    for (key, value) in [
        ("harness.prompt_cache_margin", "8s"),
        ("harness.prompt_cache_ttl.claude", "10s"),
    ] {
        run_success(
            fixture.command().args(["config", "set", key, value]),
            "short lifetime",
        );
    }
    fixture.clear_input();
    let request = fixture.keepalive(true);
    let cold_at = fixture.env.store().snapshot().unwrap().agents[0]
        .last_request_at()
        .unwrap()
        + Duration::from_secs(10);
    let before = DeliveryRendezvous::new(&fixture.env, "cold-ping-write");
    let child = fixture
        .keepalive_command(&request)
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    let left = cold_at.duration_since(jiff::Timestamp::now());
    std::thread::sleep(Duration::try_from(left).unwrap_or_default() + Duration::from_millis(100));
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let pings = fixture.pings();
    assert_eq!(pings.len(), 1, "{pings:?}");
    assert_eq!(
        (pings[0].status, pings[0].last_error.as_deref()),
        (
            MessageStatus::Canceled,
            Some("lifespan ended before delivery")
        ),
        "{pings:?}"
    );
    assert_eq!(fixture.writes(), 0);
    assert!(
        !fixture
            .env
            .read_events()
            .iter()
            .any(|e| e.method == "message.sent")
    );
}

/// A cold stop on a polite ping at a batch's head settles the ping alone; the messages batched
/// behind it go back to the queue and deliver on the next attempt.
#[test]
fn a_cold_ping_at_a_batch_head_releases_the_messages_batched_behind_it() {
    let fixture = Fixture::new(false);
    fixture.keepalive_config();
    // A 2 s lifetime: the fixture's 3 s old turn is already cold at delivery.
    for (key, value) in [
        ("harness.prompt_cache_margin", "1s"),
        ("harness.prompt_cache_ttl.claude", "2s"),
    ] {
        run_success(
            fixture.command().args(["config", "set", key, value]),
            "short lifetime",
        );
    }
    fixture.clear_input();
    let agent = fixture.env.store().snapshot().unwrap().agents[0].clone();
    let message = |id: u64, text: &str, notice: Option<HarnessNotice>| {
        let mut record = MessageRecord::new(
            fixture.env.workspace_id.clone(),
            &agent,
            text.to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(notice.map_or(MessageSender::Human, |notice| {
            MessageSender::Harness { notice }
        }));
        record.message_id = fixed_message_id(id);
        record
    };
    let ping = message(1, "Keep warm.", Some(HarnessNotice::CacheKeepalive));
    let human = message(2, "behind the ping", None);
    let digest = message(
        3,
        "@child completed: done",
        Some(HarnessNotice::SubagentReport),
    );
    queue_messages(&fixture.env, &[&ping, &human, &digest]);
    let by_id = |record: &MessageRecord| {
        let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .find(|row| row.message_id == record.message_id)
            .unwrap()
    };

    run_success(
        fixture.command().args([
            "message",
            "deliver",
            "--message-id",
            ping.message_id.as_str(),
        ]),
        "deliver the batch behind a cold ping",
    );
    assert_eq!(fixture.writes(), 0, "nothing is pasted onto a cold cache");
    let cold = by_id(&ping);
    assert_eq!(cold.status, MessageStatus::Errored, "{cold:?}");
    assert_eq!(
        cold.last_error.as_deref(),
        Some("the receiver's prompt cache went cold before the ping was written"),
    );
    for record in [&human, &digest] {
        let released = by_id(record);
        assert_eq!(released.status, MessageStatus::Queued, "{released:?}");
        assert_eq!(released.attempts, 0, "{released:?}");
        assert_eq!(released.batch_id, None, "{released:?}");
        assert_eq!(released.last_sent_at, None, "{released:?}");
    }

    run_success(
        fixture.command().args([
            "message",
            "deliver",
            "--message-id",
            human.message_id.as_str(),
        ]),
        "deliver the released messages",
    );
    assert!(fixture.writes() > 0, "the released messages reach the pane");
    for record in [&human, &digest] {
        let sent = by_id(record);
        assert_eq!(sent.status, MessageStatus::Sent, "{sent:?}");
        assert_eq!(sent.batch_id, Some(human.message_id.clone()), "{sent:?}");
    }
}

impl Fixture {
    fn lifecycle_at(&self, signal: LifecycleSignal, prompt: Option<&str>, at: jiff::Timestamp) {
        let mut observation = AgentLifecycleObservation::new(Some("typing-session".into()), signal);
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%3"));
        observation.worktree_path = Some(self.env.project_root.display().to_string());
        observation.prompt = rimz::agents::SanitizedPrompt::new(prompt);
        let mut event = EventEnvelope::agent_lifecycle(
            self.env.workspace_id.clone(),
            "rimz-test",
            &self.kind,
            "typing-test",
            &observation,
        );
        event.timestamp = at;
        self.env.store().append_event(&event).unwrap();
    }

    fn record_request(&self, at: jiff::Timestamp) {
        let mut context = rimz::agents::AgentContext::new(&self.kind, jiff::Timestamp::now());
        context.recorded_request_at = Some(at);
        let record = rimz::agents::context::record::AgentContextRecord::new(
            &self.kind,
            "typing-session",
            context,
        );
        rimz::store::agent_context::write_record(&self.env.runtime_paths(), &record).unwrap();
    }

    fn touch_activity(&self, tool_used: bool, at: jiff::Timestamp) {
        rimz::agent_activity::touch(
            &self.env.runtime_paths(),
            &self.kind,
            "typing-session",
            rimz::agent_activity::ToolRun::Reset,
            tool_used,
            at,
        )
        .unwrap();
    }

    fn publish_default_account_metered(&self, metered: bool) {
        let mut logins = std::collections::BTreeMap::new();
        logins.insert(
            rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked(&self.kind)),
            rimz::agents::account::ProviderRecord {
                login: Some(rimz::agents::account::RecordedLogin::LoggedIn),
                probed_at_ms: rimz::utils::time::unix_now_ms(),
                ok: true,
                account: Some(rimz::agents::AgentAccount {
                    metered: Some(metered),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        self.env
            .publish_accounts(&rimz::agents::account::AccountsCache { logins });
    }

    fn deliver_bare_keepalive_ping(&self, label: &str) {
        let agent = self.env.store().snapshot().unwrap().agents[0].clone();
        let mut ping = MessageRecord::new(
            self.env.workspace_id.clone(),
            &agent,
            "Keep warm.".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::CacheKeepalive,
        });
        ping.message_id = fixed_message_id(1);
        queue_messages(&self.env, &[&ping]);
        run_success(
            self.command().args([
                "message",
                "deliver",
                "--message-id",
                ping.message_id.as_str(),
            ]),
            label,
        );
    }

    fn tool_clock_keepalive_case(
        kind: &str,
        warm: bool,
        stale_record_offset: Option<Duration>,
    ) -> (bool, MessageStatus, Option<String>, bool) {
        let fixture = Self::bare(kind);
        // Raise the firing margin inside the 3m50s gap between the unfixed clock
        // (turn_start + 10s + 1h for Claude) and the tool clock (turn_start + 4m + 1h),
        // well under the <30m ceiling `check_prompt_cache_margin` enforces against Codex's
        // default 30m non-subscription TTL.
        for (key, value) in [
            ("harness.keep_warm", "2h"),
            ("harness.keep_warm_min_ttl", "off"),
            ("harness.prompt_cache_margin", "3m"),
            ("harness.prompt_cache_ttl.antigravity", "1h"),
        ] {
            run_success(
                fixture.command().args(["config", "set", key, value]),
                "keepalive config",
            );
        }
        fixture.clear_input();

        let now = jiff::Timestamp::now();
        let turn_start = if warm {
            // `tool_at` sits at `now - 57m10s`: 10s past `fire_after` (57m) with 2m50s left
            // before `tool_at + 1h`, while `turn_start + 1h` (and Claude's stale +10s record)
            // are already at least 1m cold.
            now - Duration::from_secs(61 * 60 + 10)
        } else {
            now - Duration::from_secs(65 * 60)
        };
        let tool_at = turn_start + Duration::from_secs(4 * 60);
        let stop_at = turn_start + Duration::from_secs(4 * 60 + 10);
        fixture.seed_lifecycle(true, turn_start, None);
        if let Some(offset) = stale_record_offset {
            fixture.record_request(turn_start + offset);
        }
        fixture.touch_activity(true, tool_at);
        fixture.lifecycle_at(
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            None,
            stop_at,
        );
        fixture.touch_activity(false, stop_at);

        if warm {
            run_success(
                &mut fixture.keepalive_command(&fixture.keepalive(true)),
                &format!("warm {kind} keepalive"),
            );
        } else {
            fixture.deliver_bare_keepalive_ping(&format!("cold {kind} keepalive"));
        }
        let pings = fixture.pings();
        assert_eq!(pings.len(), 1, "kind={kind} warm={warm}: {pings:?}");
        (
            warm,
            pings[0].status,
            pings[0].last_error.clone(),
            fixture.writes() > 0,
        )
    }
}

/// The cold check under the pane write lock judges the clock the producer and the helper read:
/// the provider's recorded request, not the hook estimate, whichever way the two disagree.
#[test]
fn the_cold_check_under_the_pane_lock_reads_the_recorded_request() {
    for record_later in [false, true] {
        let fixture = Fixture::new(false);
        fixture.keepalive_config();
        let ttl = if record_later {
            // `keepalive_config`'s 61 s lifetime under the default 60 s margin: due one second
            // after the clock's stamp, and warm for a lifetime past it, so a stall of up to about
            // a minute before the cold check still finds the record warm.
            Duration::from_secs(61)
        } else {
            // A 10 s lifetime with a 9 s margin: due one second after the clock's stamp.
            for (key, value) in [
                ("harness.prompt_cache_margin", "9s"),
                ("harness.prompt_cache_ttl.claude", "10s"),
            ] {
                run_success(
                    fixture.command().args(["config", "set", key, value]),
                    "short lifetime",
                );
            }
            Duration::from_secs(10)
        };
        let now = jiff::Timestamp::now();
        let recorded = if record_later {
            // A retried request: the record lands after the hook estimate, a turn opening two
            // lifetimes ago and closing at `now`, so the estimate is cold before the ping starts
            // and the record is warm for a lifetime after it.
            let turn = now - 2 * ttl;
            fixture.lifecycle_at(LifecycleSignal::TurnStarted { turn_id: None }, None, turn);
            fixture.lifecycle_at(
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
                None,
                now,
            );
            fixture.record_request(now);
            now
        } else {
            // A ping's close lands after its own recorded request, so the record goes cold
            // first.
            let open = now - Duration::from_millis(2_500);
            fixture.lifecycle_at(
                LifecycleSignal::TurnStarted { turn_id: None },
                Some("Type: CACHE_KEEPALIVE\nFrom: @rimz\nContent:\nKeep warm."),
                open,
            );
            fixture.lifecycle_at(
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
                None,
                now,
            );
            fixture.record_request(open + Duration::from_millis(100));
            open + Duration::from_millis(100)
        };
        let estimate = fixture.env.store().snapshot().unwrap().agents[0]
            .request_key()
            .unwrap();
        let gap = if record_later {
            recorded.duration_since(estimate)
        } else {
            estimate.duration_since(recorded)
        };
        // The retried request's estimate is cold before the record lands.
        let floor = if record_later {
            ttl
        } else {
            Duration::from_secs(2)
        };
        assert!(
            Duration::try_from(gap).is_ok_and(|gap| gap >= floor),
            "record_later={record_later}: {recorded} vs {estimate}"
        );
        std::thread::sleep(Duration::from_millis(1_100));
        fixture.clear_input();
        let request = fixture.keepalive(true);
        let first_cold = recorded.min(estimate) + ttl;
        let before = DeliveryRendezvous::new(&fixture.env, "recorded-cold-check");
        let child = fixture
            .keepalive_command(&request)
            .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut release = before.arrive();
        let left = first_cold.duration_since(jiff::Timestamp::now());
        std::thread::sleep(
            Duration::try_from(left).unwrap_or_default() + Duration::from_millis(100),
        );
        release.write_all(&[1]).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let pings = fixture.pings();
        assert_eq!(pings.len(), 1, "record_later={record_later}: {pings:?}");
        if record_later {
            assert_eq!(pings[0].status, MessageStatus::Sent, "{pings:?}");
            assert!(
                fixture.writes() > 0,
                "the ping the record calls warm reached the pane"
            );
        } else {
            // The ping's lifespan ends where the record calls the cache cold, so the write
            // check withdraws it before the cold check under the pane lock can error it.
            assert_eq!(
                (pings[0].status, pings[0].last_error.as_deref()),
                (
                    MessageStatus::Canceled,
                    Some("lifespan ended before delivery")
                ),
                "{pings:?}"
            );
            assert_eq!(
                fixture.writes(),
                0,
                "no ping text onto the cache the record calls cold"
            );
        }
    }
}

/// An Antigravity keepalive ping on a tool-bearing turn (start T, tool T+4m, Stop T+4m10s,
/// 1h TTL) delivers while `now < T + 4m + 1h` (even past `T + 1h`) and is refused as cold
/// once `now >= T + 4m + 1h`.
#[test]
fn antigravity_keepalive_ping_uses_the_heartbeat_tool_clock() {
    let results =
        [true, false].map(|warm| Fixture::tool_clock_keepalive_case("antigravity", warm, None));
    assert_eq!(
        results,
        [
            (true, MessageStatus::Sent, None, true),
            (
                false,
                MessageStatus::Errored,
                Some("the receiver's prompt cache went cold before the ping was written".into()),
                false,
            ),
        ]
    );
}

/// A Codex receiver whose login reads `metered: true` in the published accounts cache (with
/// `prompt_cache_ttl.codex` unset and no observed split cache write) delivers a keepalive ping
/// resting past 30m and inside 12h, while an API-key login (`metered: false`) is refused cold.
#[test]
fn codex_subscription_keepalive_ping_uses_the_published_accounts_cache() {
    let deliver_direct = |metered: bool| {
        let fixture = Fixture::bare("codex");
        fixture.publish_default_account_metered(metered);
        fixture.clear_input();
        let rest_at = jiff::Timestamp::now() - Duration::from_secs(45 * 60);
        fixture.seed_lifecycle(false, rest_at, None);
        fixture.deliver_bare_keepalive_ping("deliver codex keepalive");
        let pings = fixture.pings();
        assert_eq!(pings.len(), 1, "metered={metered}: {pings:?}");
        (
            metered,
            pings[0].status,
            pings[0].last_error.clone(),
            fixture.writes() > 0,
        )
    };
    let helper_case = || {
        let fixture = Fixture::bare("codex");
        // 29m is the widest whole-minute margin `check_prompt_cache_margin` permits with
        // `prompt_cache_ttl.codex` unset (Codex's default non-subscription TTL is 30m).
        for (key, value) in [
            ("harness.keep_warm", "13h"),
            ("harness.cache_keepalive_max", "off"),
            ("harness.keep_warm_min_ttl", "off"),
            ("harness.prompt_cache_margin", "29m"),
        ] {
            run_success(
                fixture.command().args(["config", "set", key, value]),
                "codex keepalive config",
            );
        }
        fixture.publish_default_account_metered(true);
        fixture.clear_input();
        // 1m past `fire_after` (12h - 29m = 11h31m), leaving 28m before the 12h expiry; past
        // the 3-hour `GHOST_SESSION_TTL_SECS` threshold, so stamp a live pid to keep
        // `reap_stale_sessions` from dropping the row as an ownerless ghost.
        let rest_at = jiff::Timestamp::now() - Duration::from_secs(11 * 3600 + 32 * 60);
        fixture.seed_lifecycle(false, rest_at, Some(std::process::id()));
        run_success(
            &mut fixture.keepalive_command(&fixture.keepalive(true)),
            "helper codex subscription keepalive",
        );
        let pings = fixture.pings();
        assert_eq!(pings.len(), 1, "helper: {pings:?}");
        (
            true,
            pings[0].status,
            pings[0].last_error.clone(),
            fixture.writes() > 0,
        )
    };

    let results = vec![deliver_direct(true), helper_case(), deliver_direct(false)];
    assert_eq!(
        results,
        vec![
            (true, MessageStatus::Sent, None, true),
            (true, MessageStatus::Sent, None, true),
            (
                false,
                MessageStatus::Errored,
                Some("the receiver's prompt cache went cold before the ping was written".into()),
                false,
            ),
        ]
    );
}

/// A Claude row whose `recorded_request_at` is older than the heartbeat's `tool_at` ignores
/// the stale record at delivery and judges warmth from the tool clock.
#[test]
fn claude_keepalive_delivery_ignores_a_recorded_request_older_than_the_heartbeat_tool_clock() {
    let results = [true, false].map(|warm| {
        Fixture::tool_clock_keepalive_case("claude", warm, Some(Duration::from_secs(10)))
    });
    assert_eq!(
        results,
        [
            (true, MessageStatus::Sent, None, true),
            (
                false,
                MessageStatus::Errored,
                Some("the receiver's prompt cache went cold before the ping was written".into()),
                false,
            ),
        ]
    );
}

/// An interrupt's stop wait folds the heartbeat alongside `decide_now`: when a heartbeat
/// postdates a stale `TurnSettle::Complete` marker and no stop arrives, Escape is pressed and
/// the stop wait times out unconfirmed instead of confirming on the first poll.
#[test]
fn an_interrupt_does_not_confirm_a_stop_on_a_stale_settle_marker_cleared_by_a_heartbeat() {
    let fixture = Fixture::bare("claude");
    let anchor = jiff::Timestamp::now() - Duration::from_secs(3);
    fixture.seed_lifecycle(true, anchor, None);
    let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.settle = Some(rimz::agents::TurnSettle {
        outcome: rimz::agents::TurnSettleOutcome::Complete,
        at: anchor + Duration::from_secs(1),
    });
    let record =
        rimz::agents::context::record::AgentContextRecord::new("claude", "typing-session", context);
    rimz::store::agent_context::write_record(&fixture.env.runtime_paths(), &record).unwrap();
    fixture.touch_activity(true, anchor + Duration::from_secs(2));
    fixture.clear_input();

    let output = run_success(
        fixture
            .command()
            .env("RIMZ_MESSAGE_INTERRUPT_CONFIRM_MS", "100")
            .args(["message", "--interrupt", "@claude", "--", "stop now"]),
        "interrupt past stale settle marker",
    );
    let trace = trace_lines(&fixture.trace);
    let escaped = trace
        .iter()
        .any(|line| line.contains("send-keys ") && line.contains("Escape"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(escaped, "expected Escape before paste; trace={trace:#?}");
    assert!(
        stderr.contains("interrupt not confirmed within 100 ms"),
        "expected unconfirmed stop warning, not a poll-1 false confirmation; stderr={stderr:?}"
    );
}

#[test]
fn input_before_the_compact_command_keeps_the_prompts_compaction_intent() {
    let fixture = Fixture::new(false);
    fixture.long_hold();
    seed_context_fill(&fixture.env, "typing-session", 80);
    fixture.clear_input();
    let before = DeliveryRendezvous::new(&fixture.env, "typing-before-compact");
    let child = fixture
        .command()
        .env("RIMZ_TEST_MESSAGE_BEFORE_WRITE", &before.path)
        .args([
            "message",
            "--steer",
            "--smart-compact",
            "70%",
            "@claude",
            "go",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut release = before.arrive();
    fixture.input();
    release.write_all(&[1]).unwrap();
    // The unfixed path reaches the prompt write too. Release it so the assertion,
    // rather than a blocked child, shows the missing hold.
    if let Some(mut release) = before.arrive_timeout(Duration::from_secs(10)) {
        release.write_all(&[1]).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let record = fixture.record();
    assert_eq!(record.status, MessageStatus::Queued);
    assert_eq!(record.auto_compact, Some(AutoCompact::Percent(70)));
    assert_eq!(fixture.writes(), 0);
    fixture.expire(&record);
    run_success(
        fixture.command().args(["message", "sweep"]),
        "compact retry",
    );
    assert_eq!(fixture.record().status, MessageStatus::Sent);
    let commands = fixture
        .env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .filter(|r| r.body == MessageBody::Command && r.status == MessageStatus::Sent)
        .count();
    assert_eq!(commands, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn pane_writes_stamp_the_target_room_before_and_after_each_backend_result() {
    let mut actual = Vec::new();
    for kind in ["text", "key", "paste"] {
        for fail in [false, true] {
            let fixture = Fixture::new(false);
            run_success(
                fixture
                    .command()
                    .args(["config", "set", "harness.typing_hold", "off"]),
                "disable hold for explicit write",
            );
            crate::common::write_path_shim(
                &fixture.bin,
                "tmux",
                r#"if [ "$1" = -S ]; then shift 3; fi
case "$1" in
  -V) printf 'tmux 3.8\n' ;;
  list-panes) printf '%s,@1,%%3,claude\n' "$RIMZ_TEST_TYPING_SESSION" ;;
  list-clients) cat "$RIMZ_TEST_TYPING_CLIENTS" ;;
  send-keys|load-buffer)
    if [ "$1" = load-buffer ]; then dd of=/dev/null status=none; fi
    if [ -f "$RIMZ_TEST_TYPING_RECORD" ]; then
      cp "$RIMZ_TEST_TYPING_RECORD" "$RIMZ_TEST_TYPING_BEFORE.$1"
    fi
    printf '{"panes":{}}' > "$RIMZ_TEST_TYPING_RECORD"
    exit "$RIMZ_TEST_TYPING_WRITE_RC"
    ;;
esac"#,
            );
            let record = fixture.env.runtime_paths().lane_path("typing.json");
            let before = fixture.env.project_root.join("before-write");
            let mut command = fixture.command();
            command
                .env("RIMZ_TEST_TYPING_RECORD", &record)
                .env("RIMZ_TEST_TYPING_BEFORE", &before)
                .env("RIMZ_TEST_TYPING_WRITE_RC", if fail { "1" } else { "0" });
            match kind {
                "text" => command.args(["pane", "send", "tmux:%3", "hello"]),
                "key" => command.args(["pane", "send", "tmux:%3", "--key", "Enter"]),
                "paste" => command.args(["message", "--steer", "@claude", "hello"]),
                _ => unreachable!("the table names every write kind"),
            };
            let started_ms = rimz::utils::time::unix_now_ms();
            let output = command.output().unwrap();
            if !fail {
                assert!(output.status.success(), "{kind}: {output:?}");
            }
            let stamped = |path: &Path| {
                std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|value| value["panes"]["tmux:%3"]["quiet_until_ms"].as_u64())
                    .is_some_and(|until| until > started_ms)
            };
            let backend = if kind == "paste" {
                "load-buffer"
            } else {
                "send-keys"
            };
            let at_call = before.with_extension(backend);
            let after_paste =
                kind != "paste" || fail || stamped(&before.with_extension("send-keys"));
            actual.push((kind, fail, stamped(&at_call), stamped(&record), after_paste));
        }
    }
    let expected: Vec<_> = ["text", "key", "paste"]
        .into_iter()
        .flat_map(|kind| [false, true].map(|fail| (kind, fail, true, true, true)))
        .collect();
    assert_eq!(actual, expected);
}

#[cfg(target_os = "linux")]
#[test]
fn counted_terminal_input_keeps_holding_after_the_viewer_leaves() {
    let fixture = Fixture::new(false);
    run_success(
        fixture
            .command()
            .args(["message", "--steer", "@claude", "first"]),
        "count viewed input",
    );
    let first = fixture.record();
    assert_eq!(first.status, MessageStatus::Queued);
    std::fs::write(&fixture.clients, "human|%4|1|root||\n").unwrap();
    run_success(
        fixture
            .command()
            .args(["message", "--steer", "@claude", "second"]),
        "hold after departure",
    );
    let second = fixture
        .env
        .store()
        .list_messages()
        .unwrap()
        .into_iter()
        .find(|record| record.text == "second")
        .unwrap();
    assert_eq!(
        (
            second.status,
            second.typing_hold.map(|hold| hold.until),
            fixture.writes()
        ),
        (
            MessageStatus::Queued,
            first.typing_hold.map(|hold| hold.until),
            0
        )
    );
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_advance_with_an_unfocused_client_does_not_hold_delivery() {
    let fixture = Fixture::new(false);
    std::fs::write(&fixture.clients, "human|%3|1|root||attached\n").unwrap();
    run_success(
        fixture.command().args(["message", "@claude", "go"]),
        "unfocused terminal input",
    );
    assert_eq!(fixture.record().status, MessageStatus::Sent);
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_advance_seen_elsewhere_is_consumed_without_a_hold() {
    let fixture = Fixture::new(false);
    let input_s = u64::try_from(jiff::Timestamp::now().as_second()).unwrap();
    fixture.tty_input_at(input_s);
    std::fs::write(&fixture.clients, format!("human|%4|{input_s}|root||\n")).unwrap();
    run_success(
        fixture.command().args(["message", "@claude", "go"]),
        "unviewed input",
    );
    let typing = fixture.typing_record();
    assert_eq!(
        (
            fixture.record().status,
            typing["panes"]["tmux:%3"]["atime_s"].as_u64()
        ),
        (MessageStatus::Sent, Some(input_s))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_advance_after_pane_send_is_excluded() {
    let fixture = Fixture::new(false);
    run_success(
        fixture
            .command()
            .args(["pane", "send", "tmux:%3", "explicit input"]),
        "pane send exclusion",
    );
    let input_s = u64::try_from(jiff::Timestamp::now().as_second()).unwrap();
    fixture.tty_input_at(input_s);
    run_success(
        fixture.command().args(["message", "@claude", "go"]),
        "excluded input",
    );
    let typing = fixture.typing_record();
    assert_eq!(
        (
            fixture.record().status,
            typing["panes"]["tmux:%3"]["atime_s"].as_u64()
        ),
        (MessageStatus::Sent, Some(input_s))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_record_failures_send_without_falling_back_to_the_client_clock() {
    let mut actual = Vec::new();
    for case in ["missing", "stat", "lock"] {
        let fixture = Fixture::new(false);
        let lock = fixture.env.runtime_paths().locks_dir.join("typing.lock");
        let _guard =
            (case == "lock").then(|| rimz::disk::lock::WorkspaceLock::acquire(&lock).unwrap());
        if case == "missing" {
            std::fs::remove_file(fixture.env.runtime_paths().lane_path("typing.json")).unwrap();
        }
        if case == "stat" {
            std::fs::remove_file(&fixture.tty).unwrap();
        }
        std::fs::write(
            &fixture.clients,
            format!(
                "human|%3|{}|root||\n",
                jiff::Timestamp::now().as_second() + 1
            ),
        )
        .unwrap();
        run_success(fixture.command().args(["message", "@claude", "go"]), case);
        actual.push((case, fixture.record().status, fixture.reads()));
    }
    assert_eq!(
        actual,
        [
            ("missing", MessageStatus::Sent, 0),
            ("stat", MessageStatus::Sent, 0),
            ("lock", MessageStatus::Sent, 2),
        ]
    );
}

/// Runs the hidden timeout helper on `kind`'s overdue subagent run while the
/// child's pane is being typed in, and returns the run and the stop the typing
/// hold queued, which replays as an interrupt.
fn held_deadline_stop(kind: &str) -> (Fixture, rimz::store::run::RunRecord, MessageRecord) {
    let fixture = Fixture::for_kind(kind, true);
    fixture.long_hold();
    let env = &fixture.env;
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked(kind),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.status = rimz::store::run::RunStatus::Running;
    run.subagent = true;
    run.agent_id = Some(AgentSessionId::from("typing-session"));
    run.timeout = Some(Duration::from_secs(1800));
    run.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(11));
    run.grace = Some(Duration::from_secs(180));
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let request = rimz::harness::run_timeout::RunTimeoutRequest {
        workspace_id: env.workspace_id.clone(),
        run_id: run.run_id.clone(),
        interrupted_at: None,
        turn_started_at: None,
    };
    run_success(
        fixture
            .command()
            .args(rimz::child_process::agent_helper_argv(
                "run-timeout",
                &request,
            )),
        "deadline stop helper",
    );
    let loaded = rimz::harness::run::load(env.store().paths(), &run.run_id).unwrap();
    assert_eq!(loaded.deadline_notice_at, run.deadline_at, "{kind}");
    let stop = fixture.record();
    assert!(stop.text.starts_with("Time is up."), "{stop:?}");
    assert_eq!(stop.status, MessageStatus::Queued, "{kind}");
    let value = serde_json::to_value(&stop).unwrap();
    assert_eq!(value["typing_hold"]["replay"], "interrupt", "{kind}");
    assert_eq!(fixture.writes(), 0, "{kind}");
    (fixture, run, stop)
}

fn sweep_withdraws_the_stop(fixture: &Fixture, stop: &MessageRecord, reason: &str) {
    fixture.expire(stop);
    run_success(fixture.command().args(["message", "sweep"]), "replay sweep");
    assert_eq!(fixture.writes(), 0, "{reason}");
    let history = fixture.env.store().list_message_history().unwrap();
    let row = history
        .iter()
        .find(|row| row.message_id == stop.message_id)
        .expect("the stop is withdrawn");
    assert_eq!(row.status, MessageStatus::Canceled);
    assert_eq!(row.attempts, 0);
    let events = fixture.env.read_events();
    assert!(
        events.iter().any(|event| event.method == "message.canceled"
            && event.params_value()["message_id"] == stop.message_id.as_str()
            && event.params_value()["reason"] == reason),
        "{events:?}"
    );
}

#[test]
fn a_held_deadline_stop_is_withdrawn_once_its_run_ends() {
    for kind in ["claude", "kimi"] {
        let (fixture, run, stop) = held_deadline_stop(kind);
        let store = fixture.env.store();
        rimz::harness::run::cancel(store.paths(), store.runtime_paths(), &run.run_id).unwrap();
        sweep_withdraws_the_stop(&fixture, &stop, "child run canceled before delivery");
    }
}

#[test]
fn a_held_deadline_stop_is_withdrawn_once_its_run_reopens() {
    for kind in ["claude", "kimi"] {
        let (fixture, run, stop) = held_deadline_stop(kind);
        let store = fixture.env.store();
        let paths = store.paths().clone();
        // A raw cancel skips the terminal write's withdrawal, standing in for a run that
        // reopened before that withdrawal read it.
        cancel_run_past_its_owner(&fixture.env, &run.run_id);
        let observation = AgentLifecycleObservation::new(
            Some("typing-session".into()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        rimz::harness::run::record_lifecycle(&paths, &run.run_id, kind, &observation, None, || {
            None
        })
        .unwrap();
        let reopened = rimz::harness::run::load(&paths, &run.run_id).unwrap();
        assert_eq!(reopened.status, rimz::store::run::RunStatus::Running);
        assert_eq!(reopened.deadline_notice_at, None, "{kind}");
        sweep_withdraws_the_stop(&fixture, &stop, "deadline stop superseded before delivery");
    }
}

#[test]
fn a_held_deadline_stop_replays_once_while_its_run_holds_the_stop() {
    for kind in ["claude", "kimi"] {
        let (fixture, run, stop) = held_deadline_stop(kind);
        assert_eq!(stop.about_run.as_ref(), Some(&run.run_id), "{kind}");
        fixture.expire(&stop);
        run_success(fixture.command().args(["message", "sweep"]), "replay sweep");
        let sent = message_by_id(&fixture.env, &stop.message_id);
        assert_eq!(sent.status, MessageStatus::Sent, "{kind}");
        let pastes = trace_lines(&fixture.trace)
            .iter()
            .filter(|line| line.starts_with("load-buffer "))
            .count();
        assert_eq!(pastes, 1, "{kind}");
    }
}

#[test]
fn steered_command_with_tail_typing_hold_omits_steer_replay_on_tail() {
    let fixture = Fixture::for_kind("antigravity", true);
    let store = fixture.env.store();
    let row = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "typing-session")
        .cloned()
        .unwrap();
    let command = MessageRecord::new(
        fixture.env.workspace_id.clone(),
        &row,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_sender(MessageSender::System);
    let mut tail = MessageRecord::new(
        fixture.env.workspace_id.clone(),
        &row,
        "keep going".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System);
    tail.soft_compact = Some(rimz::store::message::SoftCompactStep::Continue);
    tail.follows_command = Some(command.message_id.clone());
    let tail = store
        .queue_message_with_tail(&command, &tail, "rimz-test")
        .unwrap();

    run_success(
        fixture
            .command()
            .args(["message", "steer", command.message_id.as_str()]),
        "steer held by typing",
    );
    let held_cmd = message_by_id(&fixture.env, &command.message_id);
    let held_tail = message_by_id(&fixture.env, &tail.message_id);
    assert_eq!(held_cmd.status, MessageStatus::Queued);
    assert_eq!(held_tail.status, MessageStatus::Queued);
    assert_eq!(
        held_cmd.typing_hold.and_then(|hold| hold.replay),
        Some(rimz::store::message::TypingHoldReplay::Steer),
        "command keeps steer replay across the typing hold"
    );
    assert!(
        held_tail.typing_hold.is_some(),
        "tail is claimed and held beside the steered command: {held_tail:?}"
    );
    assert_eq!(
        held_tail.typing_hold.and_then(|hold| hold.replay),
        None,
        "tail never gets a steer replay of its own: {held_tail:?}"
    );
}

#[test]
fn ceiling_compact_typing_hold_withdraws_its_pair_and_records_held_assist() {
    let fixture = Fixture::for_kind("antigravity", true);
    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%3");
    let owner = rimz::store::runtime::process_owner(
        rimz::pane::RuntimeOwnerKind::Agent,
        "typing-session",
        fixture.env.agent_owner_pid(),
    );
    fixture
        .env
        .store()
        .append_event(&EventEnvelope::agent_attached(
            workspace.workspace_id.clone(),
            workspace.session_name,
            &AgentKind::new_unchecked("antigravity"),
            rimz::store::event::AgentAttachPayload {
                record: Some(rimz::agents::LaunchRecord {
                    auto_compact: Some(100_000),
                    ..Default::default()
                }),
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                agent_id: "typing-session".into(),
                isolation: None,
                effective_isolation: None,
                launch_id: None,
                epoch: Some(0),
                login: None,
                pane_id: pane_id.clone(),
                pane_pid: None,
                runtime_owner: owner,
            },
        ))
        .unwrap();
    let mut context = rimz::agents::AgentContext::new("antigravity", jiff::Timestamp::now());
    context.tokens = Some(rimz::testkit::context_tokens_call(Some(200_000), 120_000));
    let record = rimz::agents::context::record::AgentContextRecord::new(
        "antigravity",
        "typing-session",
        context,
    );
    rimz::store::agent_context::write_record(&fixture.env.runtime_paths(), &record).unwrap();

    let request = rimz::harness::soft_compact::CeilingCompactRequest {
        workspace_id: workspace.workspace_id,
        kind: AgentKind::new_unchecked("antigravity"),
        agent_id: "typing-session".into(),
        pane_id,
        label: "@worker".into(),
    };
    run_success(
        fixture
            .command()
            .args(rimz::child_process::agent_helper_argv(
                "ceiling-compact",
                &request,
            )),
        "ceiling compact held by typing",
    );

    assert!(
        fixture.env.store().list_messages().unwrap().is_empty(),
        "a ceiling miss that pressed no key leaves nothing queued, so the next pass tries again"
    );
    let history = fixture.env.store().list_message_history().unwrap();
    assert_eq!(history.len(), 2, "{history:?}");
    assert!(
        history
            .iter()
            .all(|record| record.status == MessageStatus::Canceled),
        "{history:?}"
    );
    let out = run_success(
        fixture
            .env
            .rimz()
            .args(["stats", "--assists", "--all", "--json"]),
        "ceiling assist stats",
    );
    let stats: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stats["rollup"]["compacts"], 0, "{stats}");
    assert_eq!(stats["rollup"]["held"]["compacts"], 1, "{stats}");
    let events: Vec<_> = stats["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["assist"] == "ceiling_compact")
        .collect();
    assert_eq!(events.len(), 1, "{stats}");
    assert_eq!(events[0]["delivered"], false);
    assert!(events[0]["error"].is_string(), "{stats}");
}

#[test]
fn steer_withdraws_cold_hand_off_compaction_on_budget_parked_running_row() {
    let fixture = Fixture::bare("claude");
    let now = jiff::Timestamp::now();
    let turn_start = now - Duration::from_secs(70 * 60);
    let settle_at = turn_start + Duration::from_secs(60);
    let touch_at = settle_at + Duration::from_secs(1);
    let cold_reason = "agent's prompt cache went cold before the compaction was typed";

    fixture.seed_lifecycle(true, turn_start, None);
    let mut context = rimz::agents::AgentContext::new("claude", now);
    context.tokens = Some(rimz::testkit::context_tokens_call(Some(200_000), 150_000));
    context.settle = Some(rimz::agents::TurnSettle {
        outcome: rimz::agents::TurnSettleOutcome::Interrupted,
        at: settle_at,
    });
    context.recorded_request_at = Some(touch_at);
    let record =
        rimz::agents::context::record::AgentContextRecord::new("claude", "typing-session", context);
    rimz::store::agent_context::write_record(&fixture.env.runtime_paths(), &record).unwrap();
    fixture.touch_activity(true, touch_at);

    let mut ledger = rimz::harness::budget::BudgetLedger::new(rimz::harness::budget::BudgetSpec {
        cap_usd: 1.0,
        window: rimz::agents::BudgetWindow::Session,
    });
    ledger.parked = Some(rimz::harness::budget::BudgetParkStamp {
        at_cost: 2.0,
        at: settle_at,
    });
    ledger.last_interrupt_at = Some(settle_at);
    rimz::harness::budget::write_ledger(
        &fixture.env.runtime_paths(),
        &AgentKind::new_unchecked("claude"),
        &AgentSessionId::from("typing-session"),
        &ledger,
    )
    .unwrap();
    fixture.clear_input();

    let store = fixture.env.store();
    let row = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "typing-session")
        .cloned()
        .unwrap();
    let mut compact = MessageRecord::new(
        fixture.env.workspace_id.clone(),
        &row,
        "/compact".to_owned(),
        DeliveryGate::Done,
    )
    .with_body(MessageBody::Command)
    .with_sender(MessageSender::System);
    compact
        .premises
        .push(rimz::store::message::Premise::OverHandOffLimit { threshold: 100_000 });
    store.queue_message(&compact, "rimz-test").unwrap();

    let output = fixture
        .command()
        .args(["message", "steer", compact.message_id.as_str()])
        .output()
        .unwrap();
    assert_eq!(
        fixture.writes(),
        0,
        "steer must type no /compact onto a cold budget-parked receiver; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let history = store
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|record| record.message_id == compact.message_id);
    assert_eq!(
        history.as_ref().map(|record| record.status),
        Some(MessageStatus::Canceled),
        "cold hand-off compaction must end Canceled; live={:?} history={history:?}",
        store.list_messages().unwrap()
    );
    assert_eq!(
        history
            .as_ref()
            .and_then(|record| record.last_error.as_deref()),
        Some(cold_reason),
        "{history:?}"
    );
}

#[test]
fn fresh_pane_only_send_held_by_typing_or_deferred_ends_errored() {
    let mut ended = Vec::new();
    for case in ["typing_held", "deferred"] {
        let fixture = Fixture::bare("claude");
        if case == "typing_held" {
            fixture.long_hold();
            fixture.input();
        } else {
            fixture.clear_input();
            rimz::harness::hibernate::record_wake_pending(
                &fixture.env.runtime_paths(),
                &PaneId::from_parts(MuxName::Tmux, "%3"),
                &AgentKind::new_unchecked("claude"),
                &AgentSessionId::from("wake-only-sess"),
                Some(std::process::id()),
                rimz::proc::process_start_token(std::process::id()),
                false,
                None,
            );
        }
        let output = fixture
            .command()
            .args(["message", "@claude", "go"])
            .output()
            .unwrap();
        let names_cause = |text: &str| match case {
            "typing_held" => text
                .split_once("someone is using the receiver's pane; retry at ")
                .and_then(|(_, at)| at.split_whitespace().next())
                .is_some_and(|at| at.parse::<jiff::Timestamp>().is_ok()),
            _ => text.contains("not sent: the receiver's provider is still starting"),
        };
        let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
        ended.push((
            case,
            output.status.success(),
            names_cause(&String::from_utf8_lossy(&output.stderr)),
            fixture.writes(),
            live.len(),
            history
                .iter()
                .map(|record| {
                    (
                        record.status,
                        record.last_error.as_deref().is_some_and(names_cause),
                    )
                })
                .collect::<Vec<_>>(),
        ));
    }
    assert_eq!(
        ended,
        ["typing_held", "deferred"].map(|case| (
            case,
            false,
            true,
            0,
            0,
            vec![(MessageStatus::Errored, true)]
        ))
    );
}
