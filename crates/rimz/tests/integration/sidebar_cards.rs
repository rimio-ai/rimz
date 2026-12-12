use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixDatagram, UnixListener};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use rimz::SidebarInstanceId;
use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
use rimz::ids::{AgentKind, MuxName, PaneId};
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use rimz::wakeup::heartbeat::SidebarHeartbeat;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::{
    DeliveryRendezvous, Env, ScrubSessionEnvExt, path_with_front, trace_lines, write_path_shim,
    zellij_trace_shim,
};

fn closed_path(env: &Env) -> PathBuf {
    env.runtime_paths().lanes_dir.join("closed-cards.json")
}

fn session(env: &Env) -> String {
    env.resolve_workspace(&env.project_root).session_name
}

fn command(env: &Env, args: &[&str]) -> Command {
    let mut command = env.rimz();
    command
        .current_dir(&env.home_root)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .args(["--mux", "zellij", "sidebar"])
        .args(args)
        .args(["--session-name", &session(env)]);
    let panes = env.home_root.join("panes.json");
    if !panes.exists() {
        let rows = [7, 8, 9].map(|id| {
            json!({"id": id, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"})
        });
        std::fs::write(&panes, serde_json::to_vec(&rows).unwrap()).unwrap();
    }
    command.env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", panes);
    command
}

fn exchange(env: &Env, expected: Value, reply: Value, command: Command) -> Output {
    exchanges(env, &[(expected, reply)], command)
}

/// Answer each request the command sends the host, in order, with its paired reply.
fn exchanges(env: &Env, pairs: &[(Value, Value)], command: Command) -> Output {
    exchanges_watching(env, pairs, command, || {})
}

fn host_socket(env: &Env) -> PathBuf {
    let digest = Sha256::digest(format!("zellij\0{}", session(env)));
    env.runtime_paths()
        .sock_dir
        .join(format!("host.{}.sock", hex::encode(&digest[..6])))
}

/// `exchanges`, calling `on_request` as each request arrives, before its reply goes out.
fn exchanges_watching(
    env: &Env,
    pairs: &[(Value, Value)],
    mut command: Command,
    mut on_request: impl FnMut(),
) -> Output {
    let path = host_socket(env);
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for (expected, reply) in pairs {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut peer = loop {
            match listener.accept() {
                Ok((peer, _)) => break peer,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if child.try_wait().unwrap().is_some() {
                        std::fs::remove_file(&path).unwrap();
                        return child.wait_with_output().unwrap();
                    }
                    assert!(
                        Instant::now() < deadline,
                        "card request never reached the host"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept card request: {error}"),
            }
        };
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut line = String::new();
        BufReader::new(peer.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), *expected);
        on_request();
        writeln!(peer, "{reply}").unwrap();
    }
    // The host leaves once its scripted requests are answered, so a tab close's depart
    // finds none and closes at once instead of waiting out an unanswered connection.
    drop(listener);
    std::fs::remove_file(path).unwrap();
    child.wait_with_output().unwrap()
}

/// A renderer's wakeup socket for the test session, published through a live heartbeat.
fn renderer_wire(env: &Env) -> UnixDatagram {
    renderer_wire_for(env, MuxName::Zellij)
}

fn renderer_wire_for(env: &Env, mux: MuxName) -> UnixDatagram {
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().unwrap();
    let path = runtime.sock_dir.join("host.marks.wake.sock");
    let _ = std::fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).unwrap();
    let heartbeat = SidebarHeartbeat::new(
        env.workspace_id.clone(),
        SidebarInstanceId::new(),
        mux,
        session(env),
        path,
        None,
    );
    let published = runtime.heartbeat_dir.join("sidebar.marks.json");
    std::fs::write(&published, serde_json::to_vec(&heartbeat).unwrap()).unwrap();
    crate::common::room::date_heartbeat_as_live(&published);
    socket
}

/// The closing marks and clears the wire holds, in order, each as its kind and pane.
fn closing_marks(socket: &UnixDatagram) -> Vec<(String, PaneId)> {
    socket.set_nonblocking(true).unwrap();
    let mut buf = vec![0; 1 << 16];
    let mut marks = Vec::new();
    while let Ok(len) = socket.recv(&mut buf) {
        let envelope: Value = serde_json::from_slice(&buf[..len]).unwrap();
        let kind = envelope["event"]["kind"].as_str().unwrap().to_owned();
        if kind.starts_with("card_closing") {
            let pane = serde_json::from_value(envelope["event"]["pane_id"].clone()).unwrap();
            marks.push((kind, pane));
        }
    }
    marks
}

fn marked_and_cleared(pane: &str) -> Vec<(String, PaneId)> {
    let pane: PaneId = pane.parse().unwrap();
    vec![
        ("card_closing".to_owned(), pane.clone()),
        ("card_closing_cleared".to_owned(), pane),
    ]
}

fn assert_exit(output: &Output, code: i32) {
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(output.status.code(), Some(code), "{output:?}");
}

fn seed(env: &Env, id: &str, configure: impl FnOnce(&mut AgentLifecycleObservation)) {
    let transcript = env.project_root.join(format!("{id}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let mut observation =
        AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
    observation.agent_name = Some(format!("pet-{id}"));
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_7"));
    observation.transcript_path = Some(transcript.display().to_string());
    let process = Command::new("sleep")
        .scrub_session_env()
        .arg("30")
        .spawn()
        .unwrap();
    observation.runtime_owner = Some(rimz::store::runtime::process_owner(
        rimz::pane::RuntimeOwnerKind::Agent,
        id,
        process.id(),
    ));
    reap_later(process);
    configure(&mut observation);
    env.store()
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            session(env),
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
}

fn reap_later(mut child: std::process::Child) {
    std::thread::spawn(move || child.wait());
}

fn entry(id: &str) -> Value {
    json!({"kind": "claude", "agent_id": id, "closed_at": 1234})
}

fn write_closed(env: &Env, entries: &[Value]) {
    rimz::disk::atomic::write_temp_then_rename_cache(&closed_path(env), &entries).unwrap();
}

fn read_closed(env: &Env) -> Value {
    serde_json::from_slice(&std::fs::read(closed_path(env)).unwrap()).unwrap()
}

fn resume_shim(env: &Env, fail: bool) -> PathBuf {
    write_path_shim(
        &env.home_root.join("resume-bin"),
        "rimz",
        &format!(
            "printf '%s\\n' \"$@\" > \"$HOME/resume-args\"\n\
             test ! -t 0 || exit 99\n\
             echo resume-receipt\n\
             echo resume-diagnostic >&2\n\
             exit {}",
            if fail { 1 } else { 0 }
        ),
    )
}

#[test]
fn card_verbs_route_off_room_and_keep_success_and_refusals_off_stdout() {
    let env = Env::new();
    env.record(&env.project_root);
    for (args, request) in [
        (
            vec!["walk", "next"],
            json!({"command":"walk", "direction":"next", "worktree":false}),
        ),
        (
            vec!["walk", "prev", "--worktree"],
            json!({"command":"walk", "direction":"prev", "worktree":true}),
        ),
        (vec!["slot", "9"], json!({"command":"slot", "n":9})),
        (vec!["last"], json!({"command":"last"})),
        (
            vec!["filter", "needs-you"],
            json!({"command":"filter_needs_you", "toggle":false}),
        ),
        (
            vec!["filter", "needs-you", "--toggle"],
            json!({"command":"filter_needs_you", "toggle":true}),
        ),
        (vec!["close"], json!({"command":"close_target"})),
    ] {
        for refused in [false, true] {
            let reply = if refused {
                json!({"reply":"refused", "reason":"sidebar: no matching card"})
            } else {
                json!({"reply":"done"})
            };
            let output = exchange(&env, request.clone(), reply, command(&env, &args));
            assert_exit(&output, 0);
            assert_eq!(
                String::from_utf8_lossy(&output.stderr).trim(),
                if refused {
                    "sidebar: no matching card"
                } else {
                    ""
                }
            );
        }
    }
    for slot in ["0", "10", "bad"] {
        assert_exit(&command(&env, &["slot", slot]).output().unwrap(), 2);
    }
}

#[test]
fn card_commands_report_missing_room_and_host_as_faults() {
    let env = Env::new();
    for args in [
        vec!["walk", "next"],
        vec!["slot", "1"],
        vec!["last"],
        vec!["filter", "needs-you"],
        vec!["close"],
        vec!["reopen"],
    ] {
        let output = command(&env, &args).output().unwrap();
        assert_exit(&output, 1);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("room"),
            "{output:?}"
        );
    }
    env.record(&env.project_root);
    let output = command(&env, &["walk", "next"]).output().unwrap();
    assert_exit(&output, 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("rimz sidebar repair"));
}

#[test]
fn close_stops_children_before_the_highlighted_session_and_records_only_the_root() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "root", |_| {});
    seed(&env, "child", |observation| {
        observation.launch.parent_agent_id = Some("root".into());
        observation.launch.launch_depth = Some(1);
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    let trace = trace_lines(&env.home_root.join("mux.log"));
    let closes: Vec<_> = trace
        .iter()
        .filter(|line| line.contains("close-pane"))
        .collect();
    assert_eq!(closes.len(), 2, "{trace:?}");
    assert!(closes[0].ends_with("8"), "{closes:?}");
    assert!(closes[1].ends_with("7"), "{closes:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["agent_id"], "root");
    assert_eq!(entries[0]["kind"], "claude");
    assert!(entries[0]["closed_at"].as_i64().unwrap() > 1234);
}

#[test]
fn close_process_does_not_record_an_entry_and_a_stop_failure_records_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_9"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    assert!(!closed_path(&env).exists());
    assert!(
        trace_lines(&env.home_root.join("mux.log"))
            .iter()
            .any(|line| line.contains("close-pane") && line.ends_with("9"))
    );

    seed(&env, "root", |_| {});
    let mut failed = command(&env, &["close"]);
    failed.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1");
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        failed,
    );
    assert_exit(&output, 1);
    assert!(!closed_path(&env).exists());
}

/// Session `agent` of launch `launch-card` at `epoch`, bound in zellij `pane`.
fn launched(env: &Env, agent: &str, epoch: u32, pane: &str) {
    seed(env, agent, |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
    });
    launch_event(env, agent, epoch, AgentLaunchState::Bound, Some(pane));
}

/// The launch event of session `agent` of launch `launch-card` at `epoch`, in `state`, carrying
/// the owner its row has.
fn launch_event(env: &Env, agent: &str, epoch: u32, state: AgentLaunchState, pane: Option<&str>) {
    let owner = env
        .store()
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == agent)
        .and_then(|row| row.runtime_owner.clone());
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            session(env),
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                agent_id: agent.into(),
                launch_id: Some("launch-card".into()),
                system_prompt_digest: None,
                agent_name: "card".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    epoch: Some(epoch),
                    ..Default::default()
                },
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

fn closes(env: &Env) -> Vec<String> {
    trace_lines(&env.home_root.join("mux.log"))
        .into_iter()
        .filter(|line| line.contains("close-pane"))
        .collect()
}

/// Close the highlighted card, the host naming terminal_7 as the highlight's pane.
fn close_card(env: &Env, command: Command) -> Output {
    exchange(
        env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        command,
    )
}

/// A card that lags a swap names the replaced session: the close stops the launch's
/// holder in its own pane, records the holder, and leaves the card's pane alone.
#[test]
fn close_of_a_replaced_session_stops_and_records_the_holder() {
    let env = Env::new();
    env.record(&env.project_root);
    launched(&env, "sess-old", 0, "terminal_7");
    launched(&env, "sess-new", 1, "terminal_8");
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    let closes = closes(&env);
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(closes[0].ends_with("8"), "{closes:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "sess-new");
}

/// Close the card of `sess-old` while `bind` binds its swap's replacement after the card's
/// read and before the stop's swap cancel, with a reservation staged first when `reserved`.
fn close_racing_a_bind(env: &Env, reserved: bool, bind: impl Fn(&Env) + Sync) -> Output {
    env.record(&env.project_root);
    launched(env, "sess-old", 0, "terminal_7");
    if reserved {
        launch_event(env, "launch_swap", 1, AgentLaunchState::Starting, None);
    }
    let cancel = DeliveryRendezvous::new(env, "stop-swap-cancel");
    let mut command = command(env, &["close"]);
    command.env("RIMZ_TEST_STOP_BEFORE_SWAP_CANCEL", &cancel.path);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut held = cancel.arrive();
            bind(env);
            held.write_all(&[0]).unwrap();
        });
        close_card(env, command)
    })
}

/// A reservation that binds after the card's read holds the agent once its cancel is
/// refused: the stop reads again, closes the holder's pane, and records nothing, since a
/// provisional session offers no resume.
#[test]
fn close_of_a_card_whose_reservation_binds_mid_stop_closes_the_holder() {
    let env = Env::new();
    let output = close_racing_a_bind(&env, true, |env| {
        launched(env, "launch_swap", 1, "terminal_8");
    });
    assert_exit(&output, 0);
    let closes = closes(&env);
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(closes[0].ends_with("terminal_8"), "{closes:?}");
    assert!(!closed_path(&env).exists(), "{}", read_closed(&env));
}

/// A replacement that bound and took its session id after the card's read holds the agent:
/// the stop reads again, closes the holder's pane, and records the holder.
#[test]
fn close_of_a_card_whose_replacement_binds_mid_stop_closes_and_records_the_holder() {
    let env = Env::new();
    let output = close_racing_a_bind(&env, false, |env| {
        launched(env, "sess-new", 1, "terminal_8");
    });
    assert_exit(&output, 0);
    let closes = closes(&env);
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(closes[0].ends_with("terminal_8"), "{closes:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "sess-new");
}

/// Lines of the multiplexer trace before the first pane close that list panes: each hosting
/// read lists the session's panes once.
fn listings_before_close(env: &Env) -> usize {
    trace_lines(&env.home_root.join("mux.log"))
        .iter()
        .take_while(|line| !line.contains("close-pane"))
        .filter(|line| line.contains("list-panes"))
        .count()
}

/// A plain card close (no swap, no run, nothing hibernating) closes on the card's own read.
#[test]
fn close_of_a_plain_card_closes_on_the_card_read_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "plain", |_| {});
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    assert!(!closes(&env).is_empty());
    assert_eq!(
        listings_before_close(&env),
        1,
        "{:?}",
        trace_lines(&env.home_root.join("mux.log"))
    );
}

/// A stop that thawed the card's pane closes on the card's own read without reading again.
#[test]
fn close_of_a_thawed_card_closes_on_the_card_read_alone() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "frozen", |_| {});
    let uid = nix::unistd::Uid::current().as_raw();
    rimz::store::hibernate::record(
        env.store().paths(),
        rimz::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "frozen".into(),
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_7"),
            scope: PathBuf::from(format!(
                "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/\
                 rimz-agent-sidebar-cards-absent.scope"
            )),
            provider_pid: 1,
            frozen_at: jiff::Timestamp::now(),
            reclaimed_bytes: 0,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            stage: rimz::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    assert!(
        rimz::store::hibernate::read(env.store().paths()).is_empty(),
        "the pane was not thawed"
    );
    assert!(!closes(&env).is_empty());
    assert_eq!(
        listings_before_close(&env),
        1,
        "{:?}",
        trace_lines(&env.home_root.join("mux.log"))
    );
}

/// A stop that cancelled the card's live run (kept or non-kept) closes on the card's own read
/// without reading again.
#[test]
fn close_of_a_card_with_a_live_run_closes_on_the_card_read_alone() {
    for keep in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        seed(&env, "running", |_| {});
        let mut run = rimz::store::run::RunRecord::new(
            env.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            "task".into(),
            env.project_root.clone(),
        );
        run.agent_id = Some("running".into());
        run.status = rimz::store::run::RunStatus::Running;
        run.keep = keep;
        rimz::harness::run::create(env.store().paths(), &run).unwrap();
        let _ = close_card(&env, command(&env, &["close"]));
        assert!(
            rimz::harness::run::load(env.store().paths(), &run.run_id)
                .unwrap()
                .status
                .is_terminal(),
            "keep={keep}: the run was not cancelled"
        );
        assert!(!closes(&env).is_empty(), "keep={keep}");
        assert_eq!(
            listings_before_close(&env),
            1,
            "keep={keep}: {:?}",
            trace_lines(&env.home_root.join("mux.log"))
        );
    }
}

/// A listing the multiplexer cannot give closes nothing and says so.
#[test]
fn close_with_a_failed_listing_closes_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "unbound", |observation| observation.pane_id = None);
    let mut failed = command(&env, &["close"]);
    let garbage = env.home_root.join("garbage-panes.json");
    std::fs::write(&garbage, "not json").unwrap();
    failed.env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", garbage);
    let output = close_card(&env, failed);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the multiplexer could not be read")
            && stderr.contains("nothing was closed"),
        "{stderr}"
    );
    assert_eq!(closes(&env), Vec::<String>::new());
}

#[test]
fn close_promoted_child_does_not_record_an_unresumable_card() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "orphan", |observation| {
        observation.launch.parent_agent_id = Some("gone-parent".into());
        observation.launch.launch_depth = Some(1);
    });
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    assert!(!closed_path(&env).exists());
}

#[test]
fn close_session_without_saved_conversation_does_not_record_a_card() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "empty", |observation| {
        observation.transcript_path =
            Some(env.project_root.join("missing.jsonl").display().to_string());
    });
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    assert!(!closed_path(&env).exists());
}

#[test]
fn close_bounds_the_cache_and_saves_team_worktree_replay() {
    let env = Env::new();
    env.record(&env.project_root);
    let repo = env.project_root.file_name().unwrap().to_str().unwrap();
    let worktree = env.home_root.join(format!("{repo}-worktrees/feature"));
    std::fs::create_dir_all(&worktree).unwrap();
    seed(&env, "team", |observation| {
        observation.launch.team = Some("forge".to_owned());
        observation.launch.role = Some("coder".to_owned());
        observation.worktree_path = Some(worktree.display().to_string());
    });
    write_closed(
        &env,
        &(0..32).map(|n| entry(&n.to_string())).collect::<Vec<_>>(),
    );
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_7"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 32);
    assert_eq!(entries[0]["agent_id"], "1");
    assert_eq!(entries[31]["team"], "forge");
    assert_eq!(entries[31]["role"], "coder");
    assert_eq!(entries[31]["worktree"], "feature");

    seed(&env, "named-lane-team", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
        observation.launch.team = Some("forge".to_owned());
        observation.launch.role = Some("reviewer".to_owned());
        observation.launch.lane =
            Some(crate::common::wait::stamped_lane(&env, &worktree, "review"));
        observation.worktree_path = Some(worktree.display().to_string());
    });
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_8"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    let entries = read_closed(&env);
    assert_eq!(entries[31]["agent_id"], "named-lane-team");
    assert_eq!(entries[31]["team"], "forge");
    assert_eq!(entries[31]["role"], "reviewer");
    assert_eq!(entries[31]["worktree"], Value::Null);
}

/// Rows of one tab holding the sidebar and `panes`, beside a second tab holding terminal_9,
/// written as the listing every later command reads.
fn tab_rows(env: &Env, panes: &[Value]) {
    let mut rows = panes.to_vec();
    rows.push(
        json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
    );
    sole_tab_rows(env, &rows);
}

/// Rows of the session's only tab, holding the sidebar and `panes`.
fn sole_tab_rows(env: &Env, panes: &[Value]) {
    let mut rows = vec![
        json!({"id": 1, "is_plugin": false, "tab_id": 1, "tab_position": 0, "title": "rimz-sidebar"}),
    ];
    rows.extend(panes.iter().cloned());
    std::fs::write(
        env.home_root.join("panes.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
}

fn tab_closes(env: &Env) -> Vec<String> {
    trace_lines(&env.home_root.join("mux.log"))
        .into_iter()
        .filter(|line| line.contains("close-tab"))
        .collect()
}

/// Alt+x on the last working pane of a tab closes the tab, its floating pane with it, in
/// one command, and records the card as a pane close does.
#[test]
fn close_of_a_tabs_last_working_pane_closes_its_tab() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_rows(
        &env,
        &[
            json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
            json!({"id": 11, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh", "is_floating": true}),
        ],
    );
    seed(&env, "solo", |_| {});
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert_eq!(tab_closes(&env).len(), 1, "{log:?}");
    assert!(tab_closes(&env)[0].ends_with("--tab-id\t1"), "{log:?}");
    assert!(closes(&env).is_empty(), "{log:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "solo");
}

/// Alt+x on the last working pane of the session's only tab closes the pane alone, so the
/// session, and the agent's wrapper probing it, outlive the close until the sidebar's
/// self-close.
#[test]
fn close_of_a_sole_tabs_last_working_pane_closes_only_the_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    sole_tab_rows(
        &env,
        &[
            json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        ],
    );
    seed(&env, "solo", |_| {});
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "{log:?}");
    assert_eq!(closes(&env).len(), 1, "{log:?}");
    assert!(closes(&env)[0].ends_with("terminal_7"), "{log:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "solo");
}

/// Alt+x beside another working pane of the tab closes the pane alone.
#[test]
fn close_beside_another_working_pane_closes_only_the_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_rows(
        &env,
        &[
            json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
            json!({"id": 10, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
        ],
    );
    seed(&env, "paired", |_| {});
    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "{log:?}");
    assert_eq!(closes(&env).len(), 1, "{log:?}");
    assert!(closes(&env)[0].ends_with("terminal_7"), "{log:?}");
}

/// Alt+x on a raw pane that is the last working pane of its tab closes the tab.
#[test]
fn close_of_a_raw_last_working_pane_closes_its_tab() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_rows(
        &env,
        &[
            json!({"id": 10, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
        ],
    );
    let output = exchange(
        &env,
        json!({"command":"close_target"}),
        json!({"reply":"close_target", "pane":"zellij:terminal_10"}),
        command(&env, &["close"]),
    );
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert_eq!(tab_closes(&env).len(), 1, "{log:?}");
    assert!(closes(&env).is_empty(), "{log:?}");
}

/// `rimz agents stop` of a tab's last working pane closes the pane and leaves the tab to the
/// sidebar's self-close.
#[test]
fn agents_stop_of_a_tabs_last_working_pane_closes_only_the_pane() {
    let solo = [
        json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
    ];
    let env = Env::new();
    env.record(&env.project_root);
    tab_rows(&env, &solo);
    seed(&env, "solo", |_| {});
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES_FILE",
            env.home_root.join("panes.json"),
        )
        .args(["--mux", "zellij", "agents", "stop", "pet-solo"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "{log:?}");
    assert_eq!(closes(&env).len(), 1, "{log:?}");
}

/// A tab of two agents, a shell, and a floating pane beside its sidebar, next to another
/// agent's tab and the dashboard, with the one client focused on `focus`.
fn tab_command(env: &Env, focus: Option<&str>) -> Command {
    tab_command_in(env, focus, true)
}

/// [`tab_command`], with the other two tabs only when `other_tabs` holds.
fn tab_command_in(env: &Env, focus: Option<&str>, other_tabs: bool) -> Command {
    tab_room_rows(env, other_tabs);
    let mut command = command(env, &["close", "--tab"]);
    command.env(
        "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
        format!("{} [Created 1s ago]\n", session(env)),
    );
    let clients = focus.map_or(String::new(), |pane| format!("1 {pane} claude\n"));
    command.env(
        "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
        format!("CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n{clients}"),
    );
    command
}

/// The rows [`tab_command_in`] lists, written as the listing every later command reads.
/// Every tab carries a `tab_position` distinct from its stable `tab_id`.
fn tab_room_rows(env: &Env, other_tabs: bool) {
    let pane = |id: u64, tab: u64, extra: Value| {
        let mut row = json!({"id": id, "is_plugin": false, "tab_id": tab, "tab_position": tab - 1});
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        row
    };
    let rows = [
        pane(1, 1, json!({"title": "rimz-sidebar"})),
        pane(7, 1, json!({"pane_command": "claude"})),
        pane(8, 1, json!({"pane_command": "claude"})),
        pane(10, 1, json!({"pane_command": "sh"})),
        pane(11, 1, json!({"pane_command": "sh", "is_floating": true})),
        pane(9, 2, json!({"pane_command": "claude"})),
        pane(5, 3, json!({"pane_command": "sh", "tab_name": "rimzd"})),
    ];
    let rows = if other_tabs { &rows[..] } else { &rows[..5] };
    std::fs::write(
        env.home_root.join("panes.json"),
        serde_json::to_vec(rows).unwrap(),
    )
    .unwrap();
}

/// The tab close took the focused tab, by its stable id, in one command and no pane close.
fn assert_one_tab_close(env: &Env) {
    let log = trace_lines(&env.home_root.join("mux.log"));
    let tab_closes = tab_closes(env);
    assert_eq!(tab_closes.len(), 1, "{log:?}");
    assert!(tab_closes[0].ends_with("--tab-id\t1"), "{log:?}");
    assert!(closes(env).is_empty(), "{log:?}");
}

/// The tab close cancels an agent's live run and closes the tab on the initial card read without
/// re-listing panes after the cancel.
#[test]
fn close_tab_cancels_a_live_run_before_it_closes_the_tab() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "running", |_| {});
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("running".into());
    run.status = rimz::store::run::RunStatus::Running;
    run.keep = true;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    let mut command = tab_command(&env, Some("terminal_7"));
    command.env(
        "RIMZ_TEST_ZELLIJ_RUNS_AT_CLOSE_TAB",
        env.workspace_id.as_str(),
    );
    let output = command.output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(
        log.iter()
            .any(|line| line == "run-before-tab-close\tCanceled"),
        "the run was not cancelled before the tab close: {log:?}"
    );
    // Only the tab's focus check samples clients; the hosting read does not.
    let samples = log
        .iter()
        .take_while(|line| !line.contains("close-tab"))
        .filter(|line| line.contains("list-clients"))
        .count();
    assert_eq!(samples, 1, "{log:?}");
    // The focus check, the card read, and close-tab's lookup.
    let listings = log
        .iter()
        .take_while(|line| !line.contains("close-tab"))
        .filter(|line| line.contains("list-panes"))
        .count();
    assert_eq!(listings, 3, "{log:?}");
}

#[test]
fn close_tab_closes_every_tiled_pane_but_the_sidebar_and_records_each_root() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed(&env, "other", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    });
    let output = tab_command(&env, Some("terminal_8")).output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["first", "second"], "{entries}");
}

/// The session's only tab is not closed: each agent's pane and the shell close on their own,
/// as before the tab close, so the session outlives them.
#[test]
fn close_tab_of_the_sessions_only_tab_closes_each_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let output = tab_command_in(&env, Some("terminal_8"), false)
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "{log:?}");
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(
        closed,
        ["terminal_10", "terminal_7", "terminal_8"],
        "{log:?}"
    );
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["first", "second"], "{entries}");
}

/// A tab close that fails with no agent's pane awaiting it fails the command, as a failed
/// pane close does.
#[test]
fn close_tab_fails_when_its_tab_close_fails() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "away", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    });
    let mut command = tab_command(&env, Some("terminal_7"));
    command.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB", "1");
    let output = command.output().unwrap();
    assert_exit(&output, 1);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert_eq!(tab_closes(&env).len(), 1, "{log:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("simulated zellij close-tab failure"),
        "{output:?}"
    );
}

/// An agent whose stop fails before its close keeps its pane, and so the tab: the other
/// agent's pane and the shell close on their own.
#[test]
fn close_tab_leaves_the_tab_when_an_agent_stop_fails_before_its_close() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "first", |_| {});
    seed(&env, "wedged", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    // A recorded scope outside the cgroup root fails the wake the stop runs before a close.
    rimz::store::hibernate::record(
        env.store().paths(),
        rimz::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "wedged".into(),
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_8"),
            scope: PathBuf::from("/tmp/rimz-not-a-cgroup.scope"),
            provider_pid: 1,
            frozen_at: jiff::Timestamp::now(),
            reclaimed_bytes: 0,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            stage: rimz::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let output = tab_command(&env, Some("terminal_7")).output().unwrap();
    assert_exit(&output, 1);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "{log:?}");
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(closed, ["terminal_10", "terminal_7"], "{log:?}");
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "first");
}

/// A card lagging a swap and the card of the session that replaced it name one holder:
/// the tab close stops it once and records it once.
#[test]
fn close_tab_records_a_holder_two_cards_name_once() {
    let env = Env::new();
    env.record(&env.project_root);
    launched(&env, "sess-old", 0, "terminal_7");
    launched(&env, "sess-new", 1, "terminal_8");
    let output = tab_command(&env, Some("terminal_7")).output().unwrap();
    assert_exit(&output, 0);
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "sess-new");
}

/// A parent and the launched child it split beside itself share the tab: both stop, and
/// only the parent enters the closed-card list.
#[test]
fn close_tab_stops_a_parent_and_its_launched_child_and_records_the_parent() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "first", |_| {});
    seed(&env, "kid", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
        observation.launch.parent_agent_id = Some("first".into());
        observation.launch.launch_depth = Some(1);
    });
    let output = tab_command(&env, Some("terminal_8")).output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "first");
}

#[test]
fn close_tab_on_the_sidebar_or_in_the_dashboard_closes_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    for focus in ["terminal_1", "terminal_5"] {
        let output = tab_command(&env, Some(focus)).output().unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "{focus}: {output:?}");
    }
    let output = tab_command(&env, None).output().unwrap();
    assert_exit(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("sidebar close --tab requires one attached client focused on one live pane"),
        "{output:?}"
    );
    let output = command(&env, &["close", "--tab", "--pane", "zellij:terminal_7"])
        .output()
        .unwrap();
    assert_exit(&output, 2);
    assert_eq!(closes(&env), Vec::<String>::new());
}

/// The key's close names the pane it was pressed in and asks no host: its one listing names
/// the pane's owner, whatever the highlight, and answers whether the pane is a sidebar.
#[test]
fn close_from_a_pressed_pane_closes_its_owner_by_its_own_read() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    seed(&env, "first", |_| {});
    let wire = renderer_wire(&env);
    let first = wire.try_clone().unwrap();
    let mux_log = env.home_root.join("mux.log");
    let first_mark = std::thread::spawn(move || {
        first
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut buf = vec![0; 1 << 16];
        let len = first.recv(&mut buf).unwrap();
        let envelope: Value = serde_json::from_slice(&buf[..len]).unwrap();
        envelope["event"]["kind"].as_str().unwrap().to_owned()
    });
    // No host is listening: the close asks none, its own read names the pane's owner.
    let output = command(&env, &["close", "--from-pane", "zellij:terminal_7"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    assert_eq!(first_mark.join().unwrap(), "card_closing");
    assert_eq!(
        closing_marks(&wire),
        Vec::new(),
        "a close that went ahead lifts no mark"
    );
    let log = trace_lines(&mux_log);
    assert_eq!(closes(&env).len(), 1, "{log:?}");
    assert!(closes(&env)[0].ends_with("terminal_7"), "{log:?}");
    let listings = log
        .iter()
        .take_while(|line| !line.contains("close-pane"))
        .filter(|line| line.contains("list-panes"))
        .count();
    assert_eq!(listings, 1, "{log:?}");
    let entries = read_closed(&env);
    assert_eq!(entries[0]["agent_id"], "first", "{entries}");
}

/// Publish a pane frame naming pane 1 as a sidebar and pane 5 as a dashboard pane.
fn publish_chrome_frame(env: &Env) {
    let pane = |id: &str, tab: &str, name: &str, command: &str| {
        serde_json::from_value::<rimz::pane::PaneRef>(json!({
            "pane_id": id,
            "session_name": session(env),
            "view_id": tab,
            "view_name": name,
            "is_floating": false,
            "command": command,
        }))
        .unwrap()
    };
    let panes = vec![
        pane("zellij:terminal_1", "1", "room", "rimz-sidebar"),
        pane(
            "zellij:terminal_5",
            "3",
            rimz::pane::DAEMONS_VIEW_NAME,
            "sh",
        ),
    ];
    let frame =
        rimz::sidebar::frame::assemble_frame(panes, rimz::utils::time::unix_now_ms(), session(env));
    let runtime = env.runtime_paths();
    rimz::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame).unwrap();
}

/// A press on the sidebar or in the dashboard closes nothing and says nothing; with no host at
/// all a press on a working pane still closes it, a pane the listing lacks is refused, and a
/// listing that fails closes nothing.
#[test]
fn close_from_the_sidebar_or_the_dashboard_closes_nothing() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    let wire = renderer_wire(&env);
    for pane in ["zellij:terminal_1", "zellij:terminal_5"] {
        let output = command(&env, &["close", "--from-pane", pane])
            .output()
            .unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "{pane}: {output:?}");
        assert_eq!(closing_marks(&wire), marked_and_cleared(pane));
    }
    publish_chrome_frame(&env);
    let host = UnixListener::bind(host_socket(&env)).unwrap();
    host.set_nonblocking(true).unwrap();
    let log = env.home_root.join("mux.log");
    let listings = || {
        trace_lines(&log)
            .iter()
            .filter(|line| line.contains("list-panes"))
            .count()
    };
    let listed = listings();
    for pane in ["zellij:terminal_1", "zellij:terminal_5"] {
        let output = command(&env, &["close", "--from-pane", pane])
            .output()
            .unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "{pane}: {output:?}");
        assert_eq!(closing_marks(&wire), marked_and_cleared(pane));
    }
    assert_eq!(
        host.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a pane the frame names as chrome must not reach the host"
    );
    assert_eq!(listings(), listed, "{:?}", trace_lines(&log));
    drop(host);
    std::fs::remove_file(host_socket(&env)).unwrap();
    let hostless = command(&env, &["close", "--from-pane", "zellij:terminal_7"])
        .output()
        .unwrap();
    assert_exit(&hostless, 0);
    assert!(hostless.stderr.is_empty(), "{hostless:?}");
    let closed = closes(&env);
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert!(closed[0].ends_with("terminal_7"), "{closed:?}");
    assert_eq!(
        closing_marks(&wire),
        marked_and_cleared("zellij:terminal_7")[..1],
        "a close that went ahead lifts no mark"
    );
    let refusal = format!(
        "sidebar close: pane zellij:terminal_99 is not in session {}; nothing was closed",
        session(&env)
    );
    for flag in ["--from-pane", "--pane"] {
        let output = command(&env, &["close", flag, "zellij:terminal_99"])
            .output()
            .unwrap();
        assert_exit(&output, 0);
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), refusal);
        assert_eq!(
            closing_marks(&wire),
            marked_and_cleared("zellij:terminal_99"),
            "{flag}"
        );
    }
    let output = command(
        &env,
        &[
            "close",
            "--from-pane",
            "zellij:terminal_7",
            "--pane",
            "zellij:terminal_8",
        ],
    )
    .output()
    .unwrap();
    assert_exit(&output, 2);
    let mut failed = command(&env, &["close", "--from-pane", "zellij:terminal_7"]);
    let garbage = env.home_root.join("garbage-panes.json");
    std::fs::write(&garbage, "not json").unwrap();
    failed.env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", garbage);
    let output = failed.output().unwrap();
    assert_exit(&output, 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("sidebar close: listing panes") && stderr.contains("nothing was closed"),
        "{stderr}"
    );
    assert_eq!(closes(&env), closed);
    assert_eq!(
        closing_marks(&wire),
        marked_and_cleared("zellij:terminal_7")
    );
}

#[test]
fn reopen_replays_the_newest_closed_session_and_prunes_newer_live_entries() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "live", |observation| {
        observation.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live",
            env.agent_owner_pid(),
        ));
    });
    write_closed(&env, &[entry("older"), entry("closed"), entry("live")]);
    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, false));
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        [
            "--root",
            env.project_root.to_str().unwrap(),
            "--mux",
            "zellij",
            "agents",
            "resume",
            "@closed",
        ]
    );
    assert_eq!(read_closed(&env), json!([entry("older")]));
}

#[test]
fn reopen_replays_team_seats_with_the_recorded_worktree() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut team = entry("team");
    team["team"] = json!("forge");
    team["role"] = json!("reviewer");
    team["worktree"] = json!("feature");
    write_closed(&env, &[team]);
    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, false));
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(
        args.lines().skip(4).collect::<Vec<_>>(),
        ["agents", "forge.reviewer", "--continue", "-w", "feature",]
    );
    assert_eq!(read_closed(&env), json!([]));
}

#[test]
fn reopen_replays_room_checkout_team_seats_by_exact_session() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut team = entry("team");
    team["team"] = json!("forge");
    team["role"] = json!("reviewer");
    write_closed(&env, &[team]);
    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, false));
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(
        args.lines().skip(4).collect::<Vec<_>>(),
        ["agents", "resume", "@team"]
    );
    assert_eq!(read_closed(&env), json!([]));
}

fn reopen_skips_unknown_liveness(owner: Option<rimz::pane::RuntimeOwnerKind>) {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "live", |observation| {
        observation.runtime_owner = owner
            .map(|kind| rimz::store::runtime::process_owner(kind, "live", env.agent_owner_pid()));
    });
    write_closed(&env, &[entry("older"), entry("live")]);
    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, false));
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(args.lines().last(), Some("@older"));
    assert_eq!(read_closed(&env), json!([]));
}

#[test]
fn reopen_skips_alive_rows_without_an_owner() {
    reopen_skips_unknown_liveness(None);
}

#[test]
fn reopen_skips_alive_rows_with_a_daemon_owner() {
    reopen_skips_unknown_liveness(Some(rimz::pane::RuntimeOwnerKind::Daemon));
}

#[test]
fn reopen_empty_corrupt_and_all_live_caches_are_successful_noops() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "live", |observation| {
        observation.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live",
            env.agent_owner_pid(),
        ));
    });
    for contents in [
        None,
        Some("not-json".to_owned()),
        Some(json!([entry("live")]).to_string()),
    ] {
        if let Some(contents) = contents {
            std::fs::write(closed_path(&env), contents).unwrap();
        }
        let output = command(&env, &["reopen"]).output().unwrap();
        assert_exit(&output, 0);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "sidebar reopen: no closed card to reopen"
        );
    }
    assert_eq!(read_closed(&env), json!([entry("live")]));
}

#[test]
fn reopen_failure_drops_only_the_failed_entry_and_next_reopen_reaches_older() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "live", |observation| {
        observation.runtime_owner = Some(rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live",
            env.agent_owner_pid(),
        ));
    });
    write_closed(&env, &[entry("older"), entry("closed"), entry("live")]);
    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, true));
    let output = cmd.output().unwrap();
    assert_exit(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("resume-diagnostic"),
        "{output:?}"
    );
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(args.lines().last(), Some("@closed"));
    assert_eq!(read_closed(&env), json!([entry("older"), entry("live")]));

    let mut cmd = command(&env, &["reopen"]);
    cmd.env("RIMZ_BIN", resume_shim(&env, false));
    assert_exit(&cmd.output().unwrap(), 0);
    let args = std::fs::read_to_string(env.home_root.join("resume-args")).unwrap();
    assert_eq!(args.lines().last(), Some("@older"));
    assert_eq!(read_closed(&env), json!([]));
}

/// A fake `tmux` on PATH that logs each invocation to `tmux.log`, reads its rows from
/// `tmux-panes.txt`, and drops closed panes or windows from that file.
fn tmux_command(env: &Env, args: &[&str]) -> Command {
    let bin = env.home_root.join("tmux-bin");
    let log = env.home_root.join("tmux.log");
    let panes = env.home_root.join("tmux-panes.txt");
    let clients = env.home_root.join("tmux-clients.txt");
    let session_name = session(env);
    if !panes.exists() {
        let rows = format!(
            "{session_name},@1,%1,rimz-sidebar,,,,rimz-sidebar\n\
             {session_name},@1,%7,claude\n\
             {session_name},@1,%8,claude\n\
             {session_name},@1,%10,sh\n\
             {session_name},@2,%9,claude\n"
        );
        std::fs::write(&panes, rows).unwrap();
    }
    if !clients.exists() {
        std::fs::write(&clients, "").unwrap();
    }
    write_path_shim(
        &bin,
        "tmux",
        r#"while [ "$1" = -S ] || [ "$1" = -L ] || [ "$1" = -f ]; do shift 2; done
if [ "$1" = -u ]; then shift; fi
printf '%s\n' "$*" >> "$RIMZ_TEST_TMUX_LOG"
case "$1" in
  -V) printf 'tmux 3.8\n' ;;
  list-sessions) printf '%s\n' "$RIMZ_TEST_TMUX_SESSION" ;;
  list-clients) cat "$RIMZ_TEST_TMUX_CLIENTS" ;;
  list-panes) cat "$RIMZ_TEST_TMUX_PANES" ;;
  kill-pane)
    target="$3"
    grep -v ",$target," "$RIMZ_TEST_TMUX_PANES" > "$RIMZ_TEST_TMUX_PANES.tmp" || true
    mv "$RIMZ_TEST_TMUX_PANES.tmp" "$RIMZ_TEST_TMUX_PANES"
    ;;
  kill-window)
    if [ -n "$RIMZ_TEST_TMUX_FAIL_KILL_WINDOW" ]; then
      exit 1
    fi
    target="$3"
    win=$(awk -F, -v p="$target" '$3 == p { print $2; exit }' "$RIMZ_TEST_TMUX_PANES")
    if [ -n "$win" ]; then
      grep -v ",$win," "$RIMZ_TEST_TMUX_PANES" > "$RIMZ_TEST_TMUX_PANES.tmp" || true
      mv "$RIMZ_TEST_TMUX_PANES.tmp" "$RIMZ_TEST_TMUX_PANES"
    fi
    ;;
esac"#,
    );
    let mut cmd = env.rimz();
    cmd.current_dir(&env.home_root)
        .env("PATH", path_with_front(&bin))
        .env("RIMZ_TEST_TMUX_LOG", log)
        .env("RIMZ_TEST_TMUX_PANES", panes)
        .env("RIMZ_TEST_TMUX_CLIENTS", clients)
        .env("RIMZ_TEST_TMUX_SESSION", &session_name)
        .args(["--mux", "tmux", "sidebar"])
        .args(args)
        .args(["--session-name", &session_name]);
    cmd
}

/// Hosting reads take no client sample on either backend, while the host producer's frame
/// read still samples clients.
#[test]
fn hosting_reads_sample_no_clients_on_either_backend_while_the_producer_still_does() {
    // Zellij: hosting read (`close --from-pane`) samples no clients; producer (`snapshot`) does.
    let zellij = Env::new();
    zellij.record(&zellij.project_root);
    tab_room_rows(&zellij, true);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let topology_path = zellij.runtime_paths().lane_path("pane-topology.json");
    std::fs::create_dir_all(topology_path.parent().unwrap()).unwrap();
    std::fs::write(
        &topology_path,
        serde_json::to_vec(&json!({
            "session_name": session(&zellij),
            "produced_at_ms": now_ms,
            "panes": [
                {"id": 10, "is_plugin": false, "stable_tab_id": 1, "tab_position": 0, "pane_command": "claude"},
                {"id": 20, "is_plugin": false, "stable_tab_id": 2, "tab_position": 1, "pane_command": "claude"},
            ],
        }))
        .unwrap(),
    )
    .unwrap();
    let output = command(&zellij, &["close", "--from-pane", "zellij:terminal_10"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&zellij.home_root.join("mux.log"));
    let hosting_clients = log
        .iter()
        .filter(|line| line.contains("list-clients"))
        .count();
    assert_eq!(
        hosting_clients, 0,
        "zellij hosting read sampled clients: {log:?}"
    );
    let mut snap = command(&zellij, &["snapshot"]);
    snap.current_dir(&zellij.project_root);
    let output = snap.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = trace_lines(&zellij.home_root.join("mux.log"));
    let producer_clients = log
        .iter()
        .filter(|line| line.contains("list-clients"))
        .count();
    assert!(
        producer_clients >= 1,
        "zellij producer must still sample clients: {log:?}"
    );

    // tmux: hosting read (`close --from-pane`) samples no clients; producer (`snapshot`) does.
    let tmux = Env::new();
    tmux.record(&tmux.project_root);
    let output = tmux_command(&tmux, &["close", "--from-pane", "tmux:%10"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&tmux.home_root.join("tmux.log"));
    let hosting_clients = log
        .iter()
        .filter(|line| line.contains("list-clients"))
        .count();
    assert_eq!(
        hosting_clients, 0,
        "tmux hosting read sampled clients: {log:?}"
    );
    let output = tmux_command(&tmux, &["snapshot"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = trace_lines(&tmux.home_root.join("tmux.log"));
    let producer_clients = log
        .iter()
        .filter(|line| line.contains("list-clients"))
        .count();
    assert!(
        producer_clients >= 1,
        "tmux producer must still sample clients: {log:?}"
    );
}

fn seed_run(env: &Env, agent_id: &str, keep: bool) -> rimz::ids::RunId {
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some(agent_id.into());
    run.status = rimz::store::run::RunStatus::Running;
    run.keep = keep;
    let id = run.run_id.clone();
    rimz::harness::run::create(env.store().paths(), &run).unwrap();
    id
}

/// Two unrelated agents whose cancelled, non-kept runs never leave their panes both cancel
/// and close the tab without a pre-close departure wait.
#[test]
fn close_tab_cancels_unrelated_runs_without_waiting_for_departure() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed_run(&env, "first", false);
    seed_run(&env, "second", false);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    cmd.env(
        "RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES",
        env.workspace_id.as_str(),
    )
    .env(
        "RIMZ_TEST_ZELLIJ_RUNS_AT_CLOSE_TAB",
        env.workspace_id.as_str(),
    );
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let log = trace_lines(&env.home_root.join("mux.log"));
    let runs_at_close: Vec<&str> = log
        .iter()
        .filter_map(|line| line.strip_prefix("run-before-tab-close\t"))
        .collect();
    assert_eq!(
        runs_at_close,
        ["Canceled", "Canceled"],
        "both runs must be cancelled before the tab close: {log:?}"
    );
    let listings_before_close = log
        .iter()
        .take_while(|line| !line.contains("close-tab"))
        .filter(|line| line.contains("list-panes"))
        .count();
    // The focus check, the card read, and close-tab's lookup.
    assert_eq!(
        listings_before_close, 3,
        "expected no departure-wait or post-cancel polls before close-tab: {log:?}"
    );
}

/// With a parent and its launched child in another tab, the child's run is cancelled and its
/// pane is closed before the parent's run is cancelled.
#[test]
fn close_tab_cancels_and_closes_launched_child_before_cancelling_parent() {
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "parent", |_| {});
    seed(&env, "child", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
        observation.launch.parent_agent_id = Some("parent".into());
        observation.launch.launch_depth = Some(1);
    });
    seed_run(&env, "parent", false);
    seed_run(&env, "child", false);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    cmd.env(
        "RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES",
        env.workspace_id.as_str(),
    );
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert_eq!(tab_closes(&env).len(), 1, "{log:?}");
    assert!(tab_closes(&env)[0].ends_with("--tab-id\t1"), "{log:?}");
    let closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    assert_eq!(closed, ["terminal_9"], "{log:?}");
    let polls: Vec<&str> = log
        .iter()
        .filter_map(|line| line.strip_prefix("runs-at-pane-list\t"))
        .collect();
    assert!(
        polls
            .iter()
            .any(|line| line.starts_with("child=Canceled,parent=Running\t")),
        "expected child cancelled before parent: {polls:?}"
    );
    assert!(
        polls
            .iter()
            .all(|line| !line.starts_with("child=Running,parent=Canceled\t")),
        "parent cancelled before child: {polls:?}"
    );
    let parent_canceled_polls: Vec<_> = polls
        .iter()
        .copied()
        .filter(|line| line.contains("parent=Canceled"))
        .collect();
    assert!(
        !parent_canceled_polls.is_empty(),
        "no poll observed parent cancelled: {polls:?}"
    );
    for poll in parent_canceled_polls {
        let panes = poll.split("\tpanes=").nth(1).unwrap_or("");
        assert!(
            !panes.split(',').any(|id| id == "9"),
            "parent was cancelled while child pane 9 was still listed: {poll} ({polls:?})"
        );
    }
}

/// A kept non-subagent run that reads momentarily unhosted before its close is held in
/// `Stopper::await_kept_hold` until a read hosts it again: the tab closes and the command exits 0.
#[test]
fn close_tab_holds_kept_run_that_unbinds_before_close() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    let panes_path = env.home_root.join("panes.json");
    let rows = vec![
        json!({"id": 1, "is_plugin": false, "tab_id": 1, "tab_position": 0, "title": "rimz-sidebar"}),
        json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        json!({"id": 8, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
    ];
    std::fs::write(&panes_path, serde_json::to_vec(&rows).unwrap()).unwrap();
    launched(&env, "kept", 0, "terminal_7");
    launch_event(&env, "launch_swap", 1, AgentLaunchState::Starting, None);
    seed(&env, "peer", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed_run(&env, "kept", true);
    seed_run(&env, "peer", false);

    let mut kept_unhosted = rows.clone();
    kept_unhosted.retain(|row| row["id"].as_u64() != Some(7));

    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    // Call 1 = focus check (7, 8 listed).
    // Call 2 = initial hosting read (7, 8 listed).
    // Call 3 = swap refresh during `kept`'s prepare (kept 7 momentarily unhosted).
    // Call 4 = await_kept_hold refresh (kept 7 rebound).
    std::fs::write(
        script.join("3.json"),
        serde_json::to_vec(&kept_unhosted).unwrap(),
    )
    .unwrap();
    std::fs::write(script.join("4.json"), serde_json::to_vec(&rows).unwrap()).unwrap();

    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script).env(
        "RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES",
        env.workspace_id.as_str(),
    );
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_one_tab_close(&env);
    let log = trace_lines(&env.home_root.join("mux.log"));
    let polls: Vec<&str> = log
        .iter()
        .filter_map(|line| line.strip_prefix("runs-at-pane-list\t"))
        .collect();
    assert!(
        polls.len() >= 4
            && polls[2].contains("panes=1,8,9")
            && polls[3].starts_with("kept=Canceled,peer=Running\t")
            && polls[3].contains("panes=1,7,8,9"),
        "expected kept missing on swap read and back on hold read after cancel: {polls:?}"
    );
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["kept", "peer"], "{entries}");
}

/// Seed an unended child row of `grand` belonging to `launch-parent` at `epoch` in `pane`,
/// returning the live owner child process so callers can clean up replaced rows that stay open.
fn seed_parent_launch_row(
    env: &Env,
    agent_id: &str,
    epoch: u32,
    pane: &str,
) -> std::process::Child {
    let transcript = env.project_root.join(format!("{agent_id}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let process = Command::new("sleep")
        .scrub_session_env()
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let owner = rimz::store::runtime::process_owner(
        rimz::pane::RuntimeOwnerKind::Agent,
        agent_id,
        process.id(),
    );
    let mut observation =
        AgentLifecycleObservation::new(Some(agent_id.into()), LifecycleSignal::Registered);
    observation.agent_name = Some("parent".to_owned());
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, pane));
    observation.transcript_path = Some(transcript.display().to_string());
    observation.runtime_owner = Some(owner.clone());
    observation.launch.parent_agent_id = Some("grand".into());
    observation.launch.launch_depth = Some(1);
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            session(env),
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            env.workspace_id.clone(),
            session(env),
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                agent_id: agent_id.into(),
                launch_id: Some("launch-parent".into()),
                system_prompt_digest: None,
                agent_name: "parent".to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    parent_agent_id: Some("grand".into()),
                    launch_depth: Some(1),
                    epoch: Some(epoch),
                    ..Default::default()
                },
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
    process
}

/// With both rows of one launch unended and a live launched child, stopping the grandparent
/// cancels the child's run before either row's and stops the launch's holder with exactly one
/// ending and one receipt, in either row registration order.
#[test]
fn stop_two_unended_rows_of_one_launch_cancels_child_first_and_stops_holder_once() {
    for old_first in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let panes_path = env.home_root.join("panes.json");
        let initial_rows = vec![
            json!({"id": 1, "is_plugin": false, "tab_id": 1, "tab_position": 0, "title": "rimz-sidebar"}),
            json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
            json!({"id": 8, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
            json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
            json!({"id": 10, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
        ];
        std::fs::write(&panes_path, serde_json::to_vec(&initial_rows).unwrap()).unwrap();

        seed(&env, "grand", |_| {});
        let (old_id, holder_id, mut old_proc, holder_proc) = if old_first {
            let old_proc = seed_parent_launch_row(&env, "parent-a", 0, "terminal_8");
            let holder_proc = seed_parent_launch_row(&env, "parent-b", 1, "terminal_9");
            ("parent-a", "parent-b", old_proc, holder_proc)
        } else {
            let holder_proc = seed_parent_launch_row(&env, "parent-a", 1, "terminal_9");
            let old_proc = seed_parent_launch_row(&env, "parent-b", 0, "terminal_8");
            ("parent-b", "parent-a", old_proc, holder_proc)
        };
        reap_later(holder_proc);
        seed(&env, "kid", |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_10"));
            observation.launch.parent_agent_id = Some(old_id.into());
            observation.launch.launch_depth = Some(2);
        });
        seed_run(&env, "kid", false);
        seed_run(&env, holder_id, false);

        let output = env
            .rimz()
            .current_dir(&env.project_root)
            .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_path)
            .env(
                "RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES",
                env.workspace_id.as_str(),
            )
            .args(["--mux", "zellij", "agents", "stop", "pet-grand"])
            .output()
            .unwrap();
        let _ = old_proc.kill();
        let _ = old_proc.wait();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let log = trace_lines(&env.home_root.join("mux.log"));
        let polls: Vec<&str> = log
            .iter()
            .filter_map(|line| line.strip_prefix("runs-at-pane-list\t"))
            .collect();
        assert!(
            output.status.success(),
            "old_first={old_first}: stop failed: stdout={stdout:?} stderr={stderr:?} polls={polls:?}"
        );
        let expected_child_first = format!("kid=Canceled,{holder_id}=Running\t");
        assert!(
            polls
                .iter()
                .any(|line| line.starts_with(&expected_child_first)),
            "old_first={old_first}: child must cancel while holder is still running: {polls:?}"
        );
        let wrong_order = format!("kid=Running,{holder_id}=Canceled\t");
        assert!(
            polls.iter().all(|line| !line.starts_with(&wrong_order)),
            "old_first={old_first}: holder cancelled before child: {polls:?}"
        );
        let holder_canceled = format!("{holder_id}=Canceled");
        for poll in polls.iter().filter(|line| line.contains(&holder_canceled)) {
            let panes = poll.split("\tpanes=").nth(1).unwrap_or("");
            assert!(
                !panes.split(',').any(|id| id == "10"),
                "old_first={old_first}: holder cancelled while child pane 10 was still listed: {poll} ({polls:?})"
            );
        }
        let receipts: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            receipts.len(),
            3,
            "old_first={old_first}: expected exactly 1 receipt each for kid, holder, and grand: {receipts:?}"
        );
        let parent_receipts = receipts
            .iter()
            .filter(|line| line.contains("(subagent of ") && line.contains("pet-grand"))
            .count();
        assert_eq!(
            parent_receipts, 1,
            "old_first={old_first}: holder must get exactly one receipt: {receipts:?}"
        );
    }
}

/// A tiled non-sidebar pane that enters the tab after an unbound-swap refresh keeps the tab open,
/// closes only the original targets individually, and leaves the new pane open.
#[test]
fn close_tab_new_pane_entering_tab_after_first_work_keeps_tab_and_spares_new_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    launched(&env, "first", 0, "terminal_7");
    launch_event(&env, "launch_swap", 1, AgentLaunchState::Starting, None);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    let panes_path = env.home_root.join("panes.json");
    let mut with_new_pane: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    with_new_pane.push(json!({
        "id": 12,
        "is_plugin": false,
        "tab_id": 1,
        "tab_position": 0,
        "pane_command": "sh",
    }));
    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    // Call 1 = focus check, Call 2 = hosting read, Call 3 = swap refresh during `first`'s prepare.
    std::fs::write(
        script.join("3.json"),
        serde_json::to_vec(&with_new_pane).unwrap(),
    )
    .unwrap();
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script);
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "tab must stay open: {log:?}");
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(
        closed,
        ["terminal_10", "terminal_7", "terminal_8"],
        "{log:?}"
    );
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining.iter().any(|row| row["id"].as_u64() == Some(12)),
        "new pane terminal_12 must remain open: {remaining:?}"
    );
}

/// Seed tab 1 (`rimz-sidebar` 1, `claude` 7 holding a running non-kept run, loose `sh` 10)
/// beside tab 2 (`claude` 9) so tab 1 is closable and `tab_anchor` picks `terminal_7` first.
fn seed_running_agent_and_shell_tab(env: &Env) -> (PathBuf, Vec<Value>, rimz::ids::RunId) {
    let panes_path = env.home_root.join("panes.json");
    let rows = vec![
        json!({"id": 1, "is_plugin": false, "tab_id": 1, "tab_position": 0, "title": "rimz-sidebar"}),
        json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        json!({"id": 10, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
        json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
    ];
    std::fs::write(&panes_path, serde_json::to_vec(&rows).unwrap()).unwrap();
    seed(env, "running", |_| {});
    let run_id = seed_run(env, "running", false);
    (panes_path, rows, run_id)
}

/// When the tab-close anchor pane leaves after its non-kept run is cancelled and before
/// `close_tab_of_pane` looks it up, `Stopper::close_tab_of` retries at once on the remaining
/// listed pane of `panes` and closes the tab.
#[test]
fn close_tab_retries_on_remaining_anchor_when_cancelled_agent_pane_leaves_before_close_tab() {
    let env = Env::new();
    env.record(&env.project_root);
    let (panes_path, rows, run_id) = seed_running_agent_and_shell_tab(&env);
    let mut after_exit = rows;
    after_exit.retain(|row| row["id"].as_u64() != Some(7));

    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    // Call 1 = initial hosting read (`terminal_7` and `terminal_10` listed).
    // Call 2 = `close_tab_of_pane`'s lookup for anchor `terminal_7` (`terminal_7` already gone).
    std::fs::write(
        script.join("2.json"),
        serde_json::to_vec(&after_exit).unwrap(),
    )
    .unwrap();

    let mut cmd = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_10"],
    );
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script)
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000");
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_one_tab_close(&env);
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining
            .iter()
            .all(|row| row["tab_id"].as_u64() != Some(1)),
        "tab 1 must be closed: {remaining:?}"
    );
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &run_id)
            .unwrap()
            .status,
        rimz::store::run::RunStatus::Canceled
    );
}

/// When the anchor pane leaves before `close_tab_of_pane` and a new tiled pane has entered the
/// tab by the retry read, `tab_anchor` returns none, the tab stays open, the remaining loose
/// target closes individually, the new pane survives, and the stopped root is recorded.
#[test]
fn close_tab_spares_new_pane_when_anchor_leaves_before_close_tab() {
    let env = Env::new();
    env.record(&env.project_root);
    let (panes_path, rows, _run_id) = seed_running_agent_and_shell_tab(&env);
    let mut with_new_pane = rows;
    with_new_pane.retain(|row| row["id"].as_u64() != Some(7));
    with_new_pane.push(json!({
        "id": 12,
        "is_plugin": false,
        "tab_id": 1,
        "tab_position": 0,
        "pane_command": "sh",
    }));

    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    std::fs::write(
        script.join("2.json"),
        serde_json::to_vec(&with_new_pane).unwrap(),
    )
    .unwrap();

    let mut cmd = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_10"],
    );
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script)
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000");
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(
        tab_closes(&env).is_empty(),
        "tab with new pane must stay open: {log:?}"
    );
    let closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        closed,
        ["terminal_10"],
        "remaining loose target must close individually: {log:?}"
    );
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining.iter().all(|row| row["id"].as_u64() != Some(10)),
        "loose target terminal_10 must be closed: {remaining:?}"
    );
    assert!(
        remaining.iter().any(|row| row["id"].as_u64() == Some(12)),
        "new pane terminal_12 must remain open: {remaining:?}"
    );
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["running"], "{entries}");
}

/// When the anchor pane leaves alongside a loose pane before `close_tab_of_pane` and a new pane
/// enters the tab, falling back to `close_each` closes any still-hosted agent and still-listed
/// loose pane individually, skips the already-gone loose pane, spares the new pane, and records
/// every stopped root.
#[test]
fn close_tab_falls_back_to_close_each_with_live_agent_and_skips_gone_loose_pane() {
    let env = Env::new();
    env.record(&env.project_root);
    let panes_path = env.home_root.join("panes.json");
    let rows = vec![
        json!({"id": 1, "is_plugin": false, "tab_id": 1, "tab_position": 0, "title": "rimz-sidebar"}),
        json!({"id": 7, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        json!({"id": 8, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "claude"}),
        json!({"id": 10, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
        json!({"id": 13, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
        json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
    ];
    std::fs::write(&panes_path, serde_json::to_vec(&rows).unwrap()).unwrap();
    seed(&env, "running", |_| {});
    seed_run(&env, "running", false);
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });

    let mut with_new_pane = rows;
    with_new_pane.retain(|row| !matches!(row["id"].as_u64(), Some(7 | 13)));
    with_new_pane.push(json!({
        "id": 12,
        "is_plugin": false,
        "tab_id": 1,
        "tab_position": 0,
        "pane_command": "sh",
    }));

    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    std::fs::write(
        script.join("2.json"),
        serde_json::to_vec(&with_new_pane).unwrap(),
    )
    .unwrap();

    let mut cmd = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_10"],
    );
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script)
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000");
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(
        tab_closes(&env).is_empty(),
        "tab with new pane must stay open: {log:?}"
    );
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(
        closed,
        ["terminal_10", "terminal_8"],
        "only still-listed remaining targets should close individually: {log:?}"
    );
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining
            .iter()
            .all(|row| !matches!(row["id"].as_u64(), Some(8 | 10))),
        "remaining targets must be closed: {remaining:?}"
    );
    assert!(
        remaining.iter().any(|row| row["id"].as_u64() == Some(12)),
        "new pane terminal_12 must remain open: {remaining:?}"
    );
    let entries = read_closed(&env);
    let mut ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, ["running", "second"], "{entries}");
}

/// When the anchor pane leaves before `close_tab_of_pane` and retrying on the remaining loose
/// pane keeps failing until the owner-exit bound passes, the stop falls back to closing the
/// remaining targets individually, records the stopped root, and exits 0.
#[test]
fn close_tab_falls_back_to_close_each_when_anchor_leaves_and_retry_close_tab_keeps_failing() {
    let env = Env::new();
    env.record(&env.project_root);
    let (panes_path, rows, _run_id) = seed_running_agent_and_shell_tab(&env);
    let mut after_exit = rows;
    after_exit.retain(|row| row["id"].as_u64() != Some(7));

    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    std::fs::write(
        script.join("2.json"),
        serde_json::to_vec(&after_exit).unwrap(),
    )
    .unwrap();

    let mut cmd = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_10"],
    );
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script)
        .env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB", "1")
        .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "2000");
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(
        !tab_closes(&env).is_empty(),
        "expected retry close-tab on remaining anchor: {log:?}"
    );
    let closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        closed,
        ["terminal_10"],
        "remaining loose target must close individually after the bound: {log:?}"
    );
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining.iter().all(|row| row["id"].as_u64() != Some(10)),
        "loose shell pane must be closed by fallback: {remaining:?}"
    );
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["running"], "{entries}");
}

/// An agent whose prepare fails fails alone, while its peer still completes and closes its own
/// pane and the tab stays open.
#[test]
fn close_tab_prepare_failure_fails_alone_while_peer_completes() {
    let env = Env::new();
    env.record(&env.project_root);
    launched(&env, "first", 0, "terminal_7");
    launch_event(&env, "launch_swap", 1, AgentLaunchState::Starting, None);
    let first_run = seed_run(&env, "first", false);
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed_run(&env, "second", false);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    let panes_path = env.home_root.join("panes.json");
    let initial_rows: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    // Call 1 = focus check, Call 2 = initial hosting read, Call 3 = swap refresh during
    // `first`'s prepare (valid JSON array with wrong field type fails attempt 0 without
    // transient retry, so only `first` fails), Call 4 = refresh during `second`'s close.
    std::fs::write(script.join("3.json"), r#"[{"id":"bad"}]"#).unwrap();
    std::fs::write(
        script.join("4.json"),
        serde_json::to_vec(&initial_rows).unwrap(),
    )
    .unwrap();
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script);
    let output = cmd.output().unwrap();
    assert_exit(&output, 1);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(tab_closes(&env).is_empty(), "tab must stay open: {log:?}");
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(
        closed,
        ["terminal_10", "terminal_8"],
        "second and the loose pane close individually; first stays: {log:?}"
    );
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &first_run)
            .unwrap()
            .status,
        rimz::store::run::RunStatus::Running,
        "first failed in prepare before cancelling its run"
    );
    let entries = read_closed(&env);
    assert_eq!(entries.as_array().unwrap().len(), 1, "{entries}");
    assert_eq!(entries[0]["agent_id"], "second");
}

fn frame_pane(
    env: &Env,
    id: &str,
    tab: &str,
    name: &str,
    command: &str,
    is_floating: bool,
) -> rimz::pane::PaneRef {
    serde_json::from_value::<rimz::pane::PaneRef>(json!({
        "pane_id": id,
        "session_name": session(env),
        "view_id": tab,
        "view_name": name,
        "is_floating": is_floating,
        "command": command,
    }))
    .unwrap()
}

fn publish_frame(env: &Env, panes: Vec<rimz::pane::PaneRef>) {
    let frame =
        rimz::sidebar::frame::assemble_frame(panes, rimz::utils::time::unix_now_ms(), session(env));
    let runtime = env.runtime_paths();
    rimz::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame).unwrap();
}

/// Published pane frame mirroring `tab_room_rows` (`tab_0`..`tab_2`).
fn publish_tab_room_frame(env: &Env) {
    publish_frame(
        env,
        vec![
            frame_pane(
                env,
                "zellij:terminal_1",
                "tab_0",
                "room",
                "rimz-sidebar",
                false,
            ),
            frame_pane(env, "zellij:terminal_7", "tab_0", "room", "claude", false),
            frame_pane(env, "zellij:terminal_8", "tab_0", "room", "claude", false),
            frame_pane(env, "zellij:terminal_10", "tab_0", "room", "sh", false),
            frame_pane(env, "zellij:terminal_11", "tab_0", "room", "sh", true),
            frame_pane(env, "zellij:terminal_9", "tab_1", "other", "claude", false),
            frame_pane(
                env,
                "zellij:terminal_5",
                "tab_2",
                rimz::pane::DAEMONS_VIEW_NAME,
                "sh",
                false,
            ),
        ],
    );
}

/// A `zellij` wrapper around `zellij-trace` that creates `mux-started` and waits for
/// `mux-release` before execing the first mux invocation, so a test can observe wire events
/// emitted before any mux command runs. The shim releases itself after 30 s, past
/// `wait_for_file`'s deadline, so a test that panics before its release leaves no child waiting.
fn gated_zellij_shim(gate_dir: &std::path::Path) -> PathBuf {
    std::fs::create_dir_all(gate_dir).unwrap();
    let started = gate_dir.join("mux-started");
    let release = gate_dir.join("mux-release");
    write_path_shim(
        gate_dir,
        "zellij-gated",
        &format!(
            "if [ ! -f {started} ]; then\n\
             \t: > {started}\n\
             \ti=0\n\
             \twhile [ ! -f {release} ] && [ $i -lt 3000 ]; do\n\
             \t\tsleep 0.01\n\
             \t\ti=$((i + 1))\n\
             \tdone\n\
             fi\n\
             exec {real} \"$@\"",
            started = shlex::try_quote(started.to_str().unwrap()).unwrap(),
            release = shlex::try_quote(release.to_str().unwrap()).unwrap(),
            real = shlex::try_quote(zellij_trace_shim().to_str().unwrap()).unwrap(),
        ),
    )
}

fn wait_for_file(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn mark(kind: &str, pane: &str) -> (String, PaneId) {
    (kind.to_owned(), pane.parse().unwrap())
}

/// With two attached clients focused on different panes, `--tab --from-pane P` closes P's tab
/// without sampling clients, while manual `--tab` alone still refuses with exit 1.
#[test]
fn close_tab_from_pane_closes_pressed_tab_with_multiple_clients_and_no_client_sample() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed(&env, "other", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    });
    let two_clients =
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_7 claude\n2 terminal_9 claude\n";

    let mut manual = command(&env, &["close", "--tab"]);
    manual
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", session(&env)),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_CLIENTS", two_clients);
    let output = manual.output().unwrap();
    assert_exit(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("sidebar close --tab requires one attached client focused on one live pane"),
        "{output:?}"
    );

    let _ = std::fs::remove_file(env.home_root.join("mux.log"));
    let mut pressed = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    );
    pressed
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", session(&env)),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_CLIENTS", two_clients);
    let output = pressed.output().unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_one_tab_close(&env);
    let log = trace_lines(&env.home_root.join("mux.log"));
    let client_samples = log
        .iter()
        .filter(|line| line.contains("list-clients"))
        .count();
    assert_eq!(
        client_samples, 0,
        "--tab --from-pane must not sample clients: {log:?}"
    );
    let entries = read_closed(&env);
    let ids: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["first", "second"], "{entries}");
}

/// Pressed-pane tab close of a tab whose agents have no run to cancel runs 1 pane listing
/// before `kill-window` on tmux and 2 before `close-tab` on Zellij (1 hosting read + 1 inside
/// `close_tab_of_pane`), with 0 client samples on either backend.
#[test]
fn close_tab_from_pane_round_trips_on_tmux_and_zellij() {
    // tmux
    let tmux = Env::new();
    tmux.record(&tmux.project_root);
    seed(&tmux, "first", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%7"));
    });
    seed(&tmux, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Tmux, "%8"));
    });
    let output = tmux_command(&tmux, &["close", "--tab", "--from-pane", "tmux:%7"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    let tmux_log = trace_lines(&tmux.home_root.join("tmux.log"));
    assert_eq!(
        tmux_log
            .iter()
            .filter(|line| line.starts_with("kill-window"))
            .count(),
        1,
        "expected one kill-window: {tmux_log:?}"
    );
    assert_eq!(
        tmux_log
            .iter()
            .filter(|line| line.starts_with("kill-pane"))
            .count(),
        0,
        "expected no individual kill-pane: {tmux_log:?}"
    );
    let tmux_listings_before = tmux_log
        .iter()
        .take_while(|line| !line.starts_with("kill-window"))
        .filter(|line| line.starts_with("list-panes"))
        .count();
    assert_eq!(
        tmux_listings_before, 1,
        "tmux --tab --from-pane must run 1 list-panes before kill-window: {tmux_log:?}"
    );
    assert_eq!(
        tmux_log
            .iter()
            .filter(|line| line.starts_with("list-clients"))
            .count(),
        0,
        "tmux --tab --from-pane must sample 0 clients: {tmux_log:?}"
    );

    // Zellij
    let zellij = Env::new();
    zellij.record(&zellij.project_root);
    tab_room_rows(&zellij, true);
    seed(&zellij, "first", |_| {});
    seed(&zellij, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let output = command(
        &zellij,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    )
    .output()
    .unwrap();
    assert_exit(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_one_tab_close(&zellij);
    let zellij_log = trace_lines(&zellij.home_root.join("mux.log"));
    let zellij_listings_before = zellij_log
        .iter()
        .take_while(|line| !line.contains("close-tab"))
        .filter(|line| line.contains("list-panes"))
        .count();
    assert_eq!(
        zellij_listings_before, 2,
        "zellij --tab --from-pane must run 2 list-panes before close-tab: {zellij_log:?}"
    );
    assert_eq!(
        zellij_log
            .iter()
            .filter(|line| line.contains("list-clients"))
            .count(),
        0,
        "zellij --tab --from-pane must sample 0 clients: {zellij_log:?}"
    );
}

/// Serve the host socket at `path` until `command` exits: a highlight close is answered with
/// `target`, and each depart with done, recorded as its panes and whether `tab_close` had
/// already reached the multiplexer log `log` when it arrived.
fn serving_departs(
    path: PathBuf,
    target: Option<Value>,
    log: PathBuf,
    tab_close: &str,
    mut command: Command,
) -> (Output, Vec<(Value, bool)>) {
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut departs = Vec::new();
    loop {
        let mut peer = match listener.accept() {
            Ok((peer, _)) => peer,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                assert!(Instant::now() < deadline, "the close never ended");
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(error) => panic!("accept host request: {error}"),
        };
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut line = String::new();
        BufReader::new(peer.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let reply = if request == json!({"command": "close_target"}) {
            target
                .clone()
                .expect("a close asks for the highlight's pane only when it has one")
        } else {
            let closed = std::fs::read_to_string(&log).is_ok_and(|log| log.contains(tab_close));
            departs.push((request["depart"].clone(), closed));
            json!({"reply": "done"})
        };
        writeln!(peer, "{reply}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    std::fs::remove_file(path).unwrap();
    (output, departs)
}

/// One close: the panes listed beside the sidebar of tab 1 (`(id, tab, command)`), the panes
/// agents hold, the close's arguments, the highlight's pane, and the panes its depart names.
struct DepartCase {
    what: &'static str,
    panes: &'static [(u32, u32, &'static str)],
    agents: &'static [u32],
    args: &'static [&'static str],
    target: Option<u32>,
    departs: Option<&'static [u32]>,
}

const DEPART_CASES: [DepartCase; 5] = [
    DepartCase {
        what: "Alt+X on a tab of raw panes",
        panes: &[(10, 1, "sh"), (12, 1, "sh"), (9, 2, "claude")],
        agents: &[],
        args: &["close", "--tab", "--from-pane", "@10"],
        target: None,
        departs: Some(&[10, 12]),
    },
    DepartCase {
        what: "Alt+x on a raw last working pane",
        panes: &[(10, 1, "sh"), (9, 2, "claude")],
        agents: &[],
        args: &["close"],
        target: Some(10),
        departs: Some(&[10]),
    },
    DepartCase {
        what: "Alt+x on an agent's last working pane",
        panes: &[(7, 1, "claude"), (9, 2, "claude")],
        agents: &[7],
        args: &["close"],
        target: Some(7),
        departs: Some(&[7]),
    },
    DepartCase {
        what: "Alt+X on a tab of agents",
        panes: &[
            (7, 1, "claude"),
            (8, 1, "claude"),
            (10, 1, "sh"),
            (9, 2, "claude"),
        ],
        agents: &[7, 8],
        args: &["close", "--tab", "--from-pane", "@7"],
        target: None,
        departs: Some(&[7, 8, 10]),
    },
    DepartCase {
        what: "Alt+x beside another working pane",
        panes: &[(7, 1, "claude"), (10, 1, "sh"), (9, 2, "claude")],
        agents: &[7],
        args: &["close"],
        target: Some(7),
        departs: None,
    },
];

/// Each close that takes its tab sends the host one depart, naming the tab's tiled panes,
/// before the tab close reaches the multiplexer; a close that keeps its tab sends none.
fn tab_closes_depart_first(mux: MuxName) {
    let raw = |id: u32| match mux {
        MuxName::Tmux => format!("%{id}"),
        _ => format!("terminal_{id}"),
    };
    let pane = |id: u32| PaneId::from_parts(mux, raw(id)).to_string();
    for case in DEPART_CASES {
        let env = Env::new();
        env.record(&env.project_root);
        let session_name = session(&env);
        for id in case.agents {
            seed(&env, &format!("agent{id}"), |observation| {
                observation.pane_id = Some(PaneId::from_parts(mux, raw(*id)));
            });
        }
        let args = case
            .args
            .iter()
            .map(|arg| {
                arg.strip_prefix('@')
                    .map_or((*arg).to_owned(), |id| pane(id.parse().unwrap()))
            })
            .collect::<Vec<_>>();
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let (log, tab_close, command) = if mux == MuxName::Tmux {
            let rows = case.panes.iter().fold(
                format!("{session_name},@1,%1,rimz-sidebar,,,,rimz-sidebar\n"),
                |rows, (id, tab, command)| {
                    rows + &format!("{session_name},@{tab},%{id},{command}\n")
                },
            );
            std::fs::write(env.home_root.join("tmux-panes.txt"), rows).unwrap();
            (
                env.home_root.join("tmux.log"),
                "kill-window",
                tmux_command(&env, &args),
            )
        } else {
            let rows = case
                .panes
                .iter()
                .map(|(id, tab, command)| {
                    json!({"id": id, "is_plugin": false, "tab_id": tab, "tab_position": tab - 1, "pane_command": command})
                })
                .collect::<Vec<_>>();
            sole_tab_rows(&env, &rows);
            (
                env.home_root.join("mux.log"),
                "close-tab",
                command(&env, &args),
            )
        };
        let digest = Sha256::digest(format!("{mux}\0{session_name}"));
        let path = env
            .runtime_paths()
            .sock_dir
            .join(format!("host.{}.sock", hex::encode(&digest[..6])));
        let target = case
            .target
            .map(|id| json!({"reply": "close_target", "pane": pane(id)}));
        let (output, departs) = serving_departs(path, target, log.clone(), tab_close, command);
        let what = case.what;
        assert_exit(&output, 0);
        let log = trace_lines(&log);
        let tab_closes = log.iter().filter(|line| line.contains(tab_close)).count();
        match case.departs {
            Some(panes) => {
                let panes = panes.iter().map(|id| pane(*id)).collect::<Vec<_>>();
                assert_eq!(departs, [(json!(panes), false)], "{what}: {log:?}");
                assert_eq!(tab_closes, 1, "{what}: {log:?}");
            }
            None => {
                assert_eq!(departs, [], "{what}: {log:?}");
                assert_eq!(tab_closes, 0, "{what}: {log:?}");
            }
        }
    }
}

#[test]
fn tab_closes_depart_their_cards_before_the_tab_close_on_zellij() {
    tab_closes_depart_first(MuxName::Zellij);
}

#[test]
fn tab_closes_depart_their_cards_before_the_tab_close_on_tmux() {
    tab_closes_depart_first(MuxName::Tmux);
}

/// When a bare `rimz sidebar close` departs a tab's last working pane and the multiplexer's
/// tab close then fails, settling its closing mark broadcasts `CardClosingCleared` so the host
/// returns the hidden card immediately.
#[test]
fn bare_close_clears_its_closing_mark_when_its_tab_close_fails() {
    for mux in [MuxName::Zellij, MuxName::Tmux] {
        let env = Env::new();
        env.record(&env.project_root);
        let session_name = session(&env);
        let raw = match mux {
            MuxName::Tmux => "%10",
            _ => "terminal_10",
        };
        let target_pane = PaneId::from_parts(mux, raw).to_string();
        let wire = renderer_wire_for(&env, mux);
        let (log, tab_close, cmd) = if mux == MuxName::Tmux {
            let rows = format!(
                "{session_name},@1,%1,rimz-sidebar,,,,rimz-sidebar\n\
                 {session_name},@1,%10,sh\n\
                 {session_name},@2,%9,claude\n"
            );
            std::fs::write(env.home_root.join("tmux-panes.txt"), rows).unwrap();
            let mut cmd = tmux_command(&env, &["close"]);
            cmd.env("RIMZ_TEST_TMUX_FAIL_KILL_WINDOW", "1");
            (env.home_root.join("tmux.log"), "kill-window", cmd)
        } else {
            let rows = [
                json!({"id": 10, "is_plugin": false, "tab_id": 1, "tab_position": 0, "pane_command": "sh"}),
                json!({"id": 9, "is_plugin": false, "tab_id": 2, "tab_position": 1, "pane_command": "claude"}),
            ];
            sole_tab_rows(&env, &rows);
            let mut cmd = command(&env, &["close"]);
            cmd.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB", "1");
            (env.home_root.join("mux.log"), "close-tab", cmd)
        };
        let digest = Sha256::digest(format!("{mux}\0{session_name}"));
        let path = env
            .runtime_paths()
            .sock_dir
            .join(format!("host.{}.sock", hex::encode(&digest[..6])));
        let target = Some(json!({"reply": "close_target", "pane": target_pane}));
        let (output, departs) = serving_departs(path, target, log.clone(), tab_close, cmd);
        assert_exit(&output, 1);
        let log = trace_lines(&log);
        assert_eq!(departs, [(json!([target_pane]), false)], "{mux:?}: {log:?}");
        assert_eq!(
            closing_marks(&wire),
            marked_and_cleared(&target_pane),
            "{mux:?}: failed bare close must clear its closing mark so the departed card returns"
        );
    }
}

/// For a pressed pane in a multi-pane tab (agent pane or raw pane), the closing mark names
/// every tiled non-sidebar pane of that tab before any mux command runs, excludes the sidebar
/// and floating panes, and sends no clear on success.
#[test]
fn close_tab_marks_every_tiled_non_sidebar_pane_before_mux_on_agent_and_raw_press() {
    for pressed in ["zellij:terminal_7", "zellij:terminal_10"] {
        let env = Env::new();
        env.record(&env.project_root);
        tab_room_rows(&env, true);
        publish_tab_room_frame(&env);
        seed(&env, "first", |_| {});
        seed(&env, "second", |observation| {
            observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
        });
        let wire = renderer_wire(&env);
        let gate_dir = env.home_root.join("mux-gate");
        let shim = gated_zellij_shim(&gate_dir);
        let mut cmd = command(&env, &["close", "--tab", "--from-pane", pressed]);
        cmd.env("RIMZ_ZELLIJ_BIN", shim)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().unwrap();
        wait_for_file(&gate_dir.join("mux-started"));
        let before_mux = closing_marks(&wire);
        assert_eq!(
            before_mux,
            vec![
                mark("card_closing", "zellij:terminal_7"),
                mark("card_closing", "zellij:terminal_8"),
                mark("card_closing", "zellij:terminal_10"),
            ],
            "pressed={pressed}: every tiled non-sidebar pane must be marked before any mux command"
        );
        assert!(
            !env.home_root.join("mux.log").exists(),
            "pressed={pressed}: mux.log should still be unwritten before gate release"
        );
        std::fs::write(gate_dir.join("mux-release"), b"").unwrap();
        let output = child.wait_with_output().unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "pressed={pressed}: {output:?}");
        assert_one_tab_close(&env);
        let after = closing_marks(&wire);
        assert_eq!(
            after,
            Vec::new(),
            "pressed={pressed}: successful close must send no clear or extra mark: {after:?}"
        );
    }
}

/// Without a published pane frame, `--tab --from-pane` marks the pressed pane alone before
/// the mux read, then marks the remaining tab targets once the hosting read names them, and
/// sends no clear on success.
#[test]
fn close_tab_without_published_frame_marks_pressed_pane_first_then_reconciles() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let wire = renderer_wire(&env);
    let gate_dir = env.home_root.join("mux-gate");
    let shim = gated_zellij_shim(&gate_dir);
    let mut cmd = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    );
    cmd.env("RIMZ_ZELLIJ_BIN", shim)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    wait_for_file(&gate_dir.join("mux-started"));
    let before_mux = closing_marks(&wire);
    assert_eq!(
        before_mux,
        vec![mark("card_closing", "zellij:terminal_7")],
        "missing published frame must mark pressed pane alone before mux read: {before_mux:?}"
    );
    std::fs::write(gate_dir.join("mux-release"), b"").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let after = closing_marks(&wire);
    assert_eq!(
        after,
        vec![
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
        ],
        "reconcile must mark the remaining tab targets with no clear on success: {after:?}"
    );
}

/// A sidebar or dashboard press on the tab path with a published frame emits no closing-mark
/// event, runs no mux command, and exits 0 silently; without a published frame the hosting
/// read remains authoritative and clears the initial mark.
#[test]
fn close_tab_from_sidebar_or_dashboard_with_published_frame_sends_no_mark_and_no_mux() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_tab_room_frame(&env);
    let wire = renderer_wire(&env);
    for pane in ["zellij:terminal_1", "zellij:terminal_5"] {
        let output = command(&env, &["close", "--tab", "--from-pane", pane])
            .output()
            .unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "{pane}: {output:?}");
        let marks = closing_marks(&wire);
        assert_eq!(
            marks,
            Vec::new(),
            "{pane}: expected 0 mark events: {marks:?}"
        );
        assert!(
            !env.home_root.join("mux.log").exists(),
            "{pane}: expected 0 mux commands"
        );
    }

    // Without a published frame, hosting read is authoritative and clears the initial mark.
    std::fs::remove_file(env.runtime_paths().pane_frame_path()).unwrap();
    for pane in ["zellij:terminal_1", "zellij:terminal_5"] {
        let output = command(&env, &["close", "--tab", "--from-pane", pane])
            .output()
            .unwrap();
        assert_exit(&output, 0);
        assert!(output.stderr.is_empty(), "{pane}: {output:?}");
        let marks = closing_marks(&wire);
        assert_eq!(marks, marked_and_cleared(pane), "{pane}: {marks:?}");
    }
    assert!(tab_closes(&env).is_empty());
    assert!(closes(&env).is_empty());
}

/// A tab close that does not go ahead (unlisted pane, failed hosting read, failed tab close)
/// clears every pane it marked.
#[test]
fn close_tab_clears_every_marked_pane_when_close_does_not_go_ahead() {
    // 1. Unlisted pane -> exit 0 with refusal, clears pressed pane.
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_tab_room_frame(&env);
    let wire = renderer_wire(&env);
    let output = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_99"],
    )
    .output()
    .unwrap();
    assert_exit(&output, 0);
    let refusal = format!(
        "sidebar close: pane zellij:terminal_99 is not in session {}; nothing was closed",
        session(&env)
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), refusal);
    assert_eq!(
        closing_marks(&wire),
        marked_and_cleared("zellij:terminal_99")
    );

    // 2. Failed hosting read -> exit 1, clears every pane marked from the published frame.
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_tab_room_frame(&env);
    let wire = renderer_wire(&env);
    let garbage = env.home_root.join("garbage-panes.json");
    std::fs::write(&garbage, r#"[{"id":"bad"}]"#).unwrap();
    let mut failed = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    );
    failed.env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", garbage);
    let output = failed.output().unwrap();
    assert_exit(&output, 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("sidebar close: listing panes") && stderr.contains("nothing was closed"),
        "{stderr}"
    );
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
            mark("card_closing_cleared", "zellij:terminal_7"),
            mark("card_closing_cleared", "zellij:terminal_8"),
            mark("card_closing_cleared", "zellij:terminal_10"),
        ]
    );

    // 3. Failed close-tab -> exit 1, clears every marked pane.
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_tab_room_frame(&env);
    let wire = renderer_wire(&env);
    let mut failed = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    );
    failed.env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB", "1");
    let output = failed.output().unwrap();
    assert_exit(&output, 1);
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
            mark("card_closing_cleared", "zellij:terminal_7"),
            mark("card_closing_cleared", "zellij:terminal_8"),
            mark("card_closing_cleared", "zellij:terminal_10"),
        ]
    );
}

/// A stale published frame that places an extra pane (actually in another tab) into the
/// pressed tab and omits a real target clears the moved pane without closing it and marks the
/// missed target once the hosting read runs.
#[test]
fn close_tab_stale_published_frame_clears_moved_pane_and_marks_missed_target() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    // Stale frame: puts terminal_9 (really in tab 2) in tab_0, omits terminal_10 (really in tab 1).
    publish_frame(
        &env,
        vec![
            frame_pane(
                &env,
                "zellij:terminal_1",
                "tab_0",
                "room",
                "rimz-sidebar",
                false,
            ),
            frame_pane(&env, "zellij:terminal_7", "tab_0", "room", "claude", false),
            frame_pane(&env, "zellij:terminal_8", "tab_0", "room", "claude", false),
            frame_pane(&env, "zellij:terminal_9", "tab_0", "room", "claude", false),
        ],
    );
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    seed(&env, "other", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
    });
    let wire = renderer_wire(&env);
    let output = command(
        &env,
        &["close", "--tab", "--from-pane", "zellij:terminal_7"],
    )
    .output()
    .unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(env.home_root.join("panes.json")).unwrap()).unwrap();
    assert!(
        remaining.iter().any(|row| row["id"].as_u64() == Some(9)),
        "stale-frame pane terminal_9 in tab 2 must not be closed: {remaining:?}"
    );
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_9"),
            mark("card_closing_cleared", "zellij:terminal_9"),
            mark("card_closing", "zellij:terminal_10"),
        ]
    );
}

/// Manual `sidebar close --tab` (without `--from-pane`) runs the same mark path once client
/// focus identifies the tab's pane.
#[test]
fn close_tab_manual_without_from_pane_shares_mark_path() {
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_tab_room_frame(&env);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let wire = renderer_wire(&env);
    let output = tab_command(&env, Some("terminal_7")).output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
        ]
    );
}

/// Manual `sidebar close --tab` fixes its targets and initial marks from the focus listing:
/// a tiled pane added before the hosting read keeps the tab open and stays open while the
/// focus listing's panes close individually, and a stale published frame placing the focused
/// pane in the dashboard does not block the close.
#[test]
fn close_tab_manual_caps_targets_at_focus_listing_and_skips_published_frame() {
    // 1. Extra tiled pane appears in the hosting read (Call 2): tab stays open, original panes
    //    close one by one, new pane stays open, and only focus-listing panes are marked.
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let panes_path = env.home_root.join("panes.json");
    let mut with_extra: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    with_extra.push(json!({
        "id": 12,
        "is_plugin": false,
        "tab_id": 1,
        "tab_position": 0,
        "pane_command": "sh",
    }));
    let script = env.home_root.join("panes-script");
    std::fs::create_dir_all(&script).unwrap();
    // Call 1 = focus listing (7, 8, 10), Call 2 = hosting read (7, 8, 10, 12).
    std::fs::write(
        script.join("2.json"),
        serde_json::to_vec(&with_extra).unwrap(),
    )
    .unwrap();
    let wire = renderer_wire(&env);
    let mut cmd = tab_command(&env, Some("terminal_7"));
    cmd.env("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT", &script);
    let output = cmd.output().unwrap();
    assert_exit(&output, 0);
    let log = trace_lines(&env.home_root.join("mux.log"));
    assert!(
        tab_closes(&env).is_empty(),
        "tab must stay open when a new tiled pane entered before hosting read: {log:?}"
    );
    let mut closed: Vec<_> = closes(&env)
        .iter()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    closed.sort();
    assert_eq!(
        closed,
        ["terminal_10", "terminal_7", "terminal_8"],
        "original focus-listing panes must close one by one: {log:?}"
    );
    let remaining: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&panes_path).unwrap()).unwrap();
    assert!(
        remaining.iter().any(|row| row["id"].as_u64() == Some(12)),
        "new pane terminal_12 must stay open: {remaining:?}"
    );
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
        ],
        "manual --tab must mark only the focus listing's panes"
    );

    // 2. Stale published frame still puts focused pane in a managed background view (`rimzd`),
    //    while the live focus listing places it in tab 1: manual --tab skips the published check
    //    and closes.
    let env = Env::new();
    env.record(&env.project_root);
    tab_room_rows(&env, true);
    publish_frame(
        &env,
        vec![frame_pane(
            &env,
            "zellij:terminal_7",
            "tab_2",
            rimz::pane::DAEMONS_VIEW_NAME,
            "claude",
            false,
        )],
    );
    seed(&env, "first", |_| {});
    seed(&env, "second", |observation| {
        observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_8"));
    });
    let wire = renderer_wire(&env);
    let output = tab_command(&env, Some("terminal_7")).output().unwrap();
    assert_exit(&output, 0);
    assert_one_tab_close(&env);
    assert_eq!(
        closing_marks(&wire),
        vec![
            mark("card_closing", "zellij:terminal_7"),
            mark("card_closing", "zellij:terminal_8"),
            mark("card_closing", "zellij:terminal_10"),
        ],
        "manual --tab must mark from its focus listing even when the published frame lags"
    );
}

/// Stopping a card cancels an older open non-peer run even when a newer terminal run or a newer
/// peer run matches the same agent, leaving the terminal or peer run untouched.
#[test]
fn close_of_a_card_cancels_older_open_run_under_newer_terminal_or_peer_run() {
    use rimz::store::run::{PeerRun, RunRecord, RunStatus};

    // 1. Newer terminal run over an older open non-peer run.
    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "sess", |_| {});
    let mut older_open = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "older".into(),
        env.project_root.clone(),
    );
    older_open.agent_id = Some("sess".into());
    older_open.status = RunStatus::Running;
    older_open.started_at = jiff::Timestamp::from_second(1_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &older_open).unwrap();

    let mut newer_done = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "newer".into(),
        env.project_root.clone(),
    );
    newer_done.agent_id = Some("sess".into());
    newer_done.status = RunStatus::Completed;
    newer_done.started_at = jiff::Timestamp::from_second(2_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &newer_done).unwrap();

    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &older_open.run_id)
            .unwrap()
            .status,
        RunStatus::Canceled,
        "older open run under newer terminal run must be cancelled"
    );
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &newer_done.run_id)
            .unwrap()
            .status,
        RunStatus::Completed,
        "newer terminal run must remain untouched"
    );

    // 2. Newer peer run over an older open non-peer run.
    let env = Env::new();
    env.record(&env.project_root);
    launched(&env, "sess", 0, "terminal_7");
    let mut older_open = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "older".into(),
        env.project_root.clone(),
    );
    older_open.agent_id = Some("sess".into());
    older_open.launch_id = Some("launch_agent".into());
    older_open.status = RunStatus::Running;
    older_open.started_at = jiff::Timestamp::from_second(1_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &older_open).unwrap();

    let mut newer_peer = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "peer".into(),
        env.project_root.clone(),
    );
    newer_peer.agent_id = Some("sess".into());
    newer_peer.peer = Some(PeerRun {
        launch_id: "launch_agent".into(),
        opened_by: Vec::new(),
    });
    newer_peer.status = RunStatus::Running;
    newer_peer.started_at = jiff::Timestamp::from_second(2_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &newer_peer).unwrap();

    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &older_open.run_id)
            .unwrap()
            .status,
        RunStatus::Canceled,
        "older open run under newer peer run must be cancelled"
    );
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &newer_peer.run_id).unwrap(),
        newer_peer,
        "newer peer run must remain untouched"
    );
}

/// Stopping a launched subagent whose run was already terminal still records
/// `rimz.subagent-stopped` after the close.
#[test]
fn close_of_a_subagent_whose_run_was_already_terminal_still_stamps_end() {
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "child", |observation| {
        observation.launch.parent_agent_id = Some("parent".into());
        observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        observation.launch.launch_depth = Some(1);
    });
    let mut run = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("child".into());
    run.status = RunStatus::Completed;
    run.subagent = true;
    run.keep = true;
    rimz::harness::run::create(env.store().paths(), &run).unwrap();

    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    let audit = env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let child = audit
        .agents
        .iter()
        .find(|agent| agent.agent_id == "child")
        .unwrap();
    assert!(
        child.ended_at.is_some(),
        "stopped subagent must have ended_at recorded: {child:?}"
    );
    let events = env.read_events();
    let ends: Vec<_> = events
        .iter()
        .filter_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentLifecycle(payload)
                if payload.observation.agent_id.as_deref() == Some("child")
                    && payload.observation.signal == LifecycleSignal::Ended =>
            {
                Some(payload.event_name.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [Some("rimz.subagent-stopped".to_owned())],
        "{events:?}"
    );
}

/// Stopping a launched subagent whose picked open run is not a subagent run still stamps
/// `rimz.subagent-stopped` from its newest subagent run.
#[test]
fn close_of_a_subagent_with_open_non_subagent_run_still_stamps_end() {
    use rimz::store::run::{RunRecord, RunStatus};

    let env = Env::new();
    env.record(&env.project_root);
    seed(&env, "child", |observation| {
        observation.launch.parent_agent_id = Some("parent".into());
        observation.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        observation.launch.launch_depth = Some(1);
    });
    let mut older_open = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "non-subagent task".into(),
        env.project_root.clone(),
    );
    older_open.agent_id = Some("child".into());
    older_open.status = RunStatus::Running;
    older_open.subagent = false;
    older_open.started_at = jiff::Timestamp::from_second(1_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &older_open).unwrap();

    let mut newer_subagent = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "subagent task".into(),
        env.project_root.clone(),
    );
    newer_subagent.agent_id = Some("child".into());
    newer_subagent.status = RunStatus::Completed;
    newer_subagent.subagent = true;
    newer_subagent.keep = true;
    newer_subagent.started_at = jiff::Timestamp::from_second(2_000).unwrap();
    rimz::harness::run::create(env.store().paths(), &newer_subagent).unwrap();

    let output = close_card(&env, command(&env, &["close"]));
    assert_exit(&output, 0);
    assert_eq!(
        rimz::harness::run::load(env.store().paths(), &older_open.run_id)
            .unwrap()
            .status,
        RunStatus::Canceled,
        "older open non-subagent run is still cancelled"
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
    assert!(
        child.ended_at.is_some(),
        "stopped subagent must have ended_at recorded: {child:?}"
    );
    let events = env.read_events();
    let ends: Vec<_> = events
        .iter()
        .filter_map(|event| match event.kind() {
            rimz::store::event::EventKind::AgentLifecycle(payload)
                if payload.observation.agent_id.as_deref() == Some("child")
                    && payload.observation.signal == LifecycleSignal::Ended =>
            {
                Some(payload.event_name.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [Some("rimz.subagent-stopped".to_owned())],
        "{events:?}"
    );
}
