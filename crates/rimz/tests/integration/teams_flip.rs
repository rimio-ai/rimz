//! Board commands through the CLI, durable store, and native hook delivery boundary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
use rimz::store::event::{
    AgentLaunchPayload, AgentLaunchState, EventEnvelope, EventKind, SignalEventPayload,
    SignalSource,
};
use rimz::store::message::{
    DeliveryGate, HarnessNotice, MessageBody, MessageSender, MessageStatus,
};
use serde_json::json;

use crate::common::{Env, ScrubSessionEnvExt, wait_for_text_then_enter, wait_for_text_then_key};

const BOARD: &str = "# Work\nStage: Build (@coder)\n\n## Progress log\n- existing entry\n\n## Evidence\nKeep this section.\n";
const CONFIG: &str = r#"leader: coder
stages: [Build, Review]
roles:
  - role: coder
    profile: worker
    owns: [Build]
    flip-compact: 100k
  - role: reviewer
    profile: worker
    owns: [Review]
"#;

#[test]
fn unlinked_board_commands_refuse_instead_of_creating_a_run() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    let link = fixture.env.project_root.join(".rimz/team");
    if link.is_symlink() {
        std::fs::remove_file(&link).unwrap();
    }
    for output in [
        fixture.flip("Build", None, Some("start")),
        fixture
            .command()
            .args(["teams", "record", "Goal", "goal"])
            .output()
            .unwrap(),
    ] {
        assert!(
            !output.status.success(),
            "unlinked board command succeeded: {output:?}"
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(link.to_str().unwrap()) && error.contains("resume"),
            "{error}"
        );
    }
    assert!(!fixture.board().exists());
    assert!(fixture.signals().is_empty());
}

#[test]
fn foreign_or_unowned_board_commands_refuse_without_writing() {
    for owner in [Some("mill"), None] {
        let fixture = Fixture::new();
        fixture.running("coder", None);
        let board = fixture.board();
        std::fs::write(&board, BOARD).unwrap();
        let manifest = board.parent().unwrap().join("run.json");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&json!({"team": owner})).unwrap(),
        )
        .unwrap();
        let before = std::fs::read(&board).unwrap();
        let saved_manifest = std::fs::read(&manifest).unwrap();
        for output in [
            fixture.flip("Review", Some("coder"), Some("handoff")),
            fixture
                .command()
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(rimz::harness::launch::ENV_AGENT_ID, "launch_coder")
                .args(["teams", "record", "Goal", "goal"])
                .output()
                .unwrap(),
        ] {
            assert!(
                !output.status.success(),
                "a foreign or unowned run must refuse: {output:?}"
            );
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains(".rimz/team")
                    && error.contains(owner.unwrap_or("none"))
                    && error.contains("rimz teams stop forge")
                    && error.contains("rimz teams resume forge"),
                "{error}"
            );
        }
        if owner.is_none() {
            let output = fixture
                .command()
                .args(["teams", "record", "Goal", "goal"])
                .output()
                .unwrap();
            assert!(!output.status.success(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!error.contains("<team>"), "{error}");
            assert!(
                error.contains(
                    "relaunch or resume the team that should own this checkout to link its own run"
                ),
                "{error}"
            );
        }
        assert_eq!(std::fs::read(&board).unwrap(), before);
        assert_eq!(std::fs::read(&manifest).unwrap(), saved_manifest);
        assert!(fixture.signals().is_empty());
    }
}

#[test]
fn board_commands_and_stage_payload_use_the_run_directory() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    let run = fixture.env.store().paths().root.join("team-notes/manual");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
    let link = fixture.env.project_root.join(".rimz/team");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    if link.is_symlink() {
        std::fs::remove_file(&link).unwrap();
    }
    std::os::unix::fs::symlink(&run, &link).unwrap();
    success(
        fixture
            .command()
            .args(["teams", "record", "Goal", "archive this goal"])
            .output()
            .unwrap(),
    );
    assert!(
        run.join("blackboard.md").exists(),
        "record must write inside the run"
    );
    success(fixture.flip("Done", None, Some("finished")));
    assert_eq!(
        fixture.signals()[0].payload["board"],
        run.join("blackboard.md").display().to_string()
    );
    assert!(
        std::fs::read_to_string(run.join("blackboard.md"))
            .unwrap()
            .contains("Stage: Done")
    );
    assert!(!fixture.env.project_root.join("blackboard.md").exists());
}

/// A board whose team's layout cell resolves nowhere refuses the flip with the team file's own
/// error and leaves the board unwritten.
#[test]
fn flip_refuses_a_team_whose_layout_cell_does_not_resolve() {
    let fixture = Fixture::new();
    let forge = crate::common::write_definition(
        &fixture.env,
        "teams",
        "forge",
        &format!("{CONFIG}layout: \"coder,reviewer,ghost\"\n"),
        "Complete the work.",
    );
    fixture.running("coder", None);
    let run = fixture.env.store().paths().root.join("team-notes/manual");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
    std::fs::write(run.join("blackboard.md"), BOARD).unwrap();
    let link = fixture.env.project_root.join(".rimz/team");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    if link.is_symlink() {
        std::fs::remove_file(&link).unwrap();
    }
    std::os::unix::fs::symlink(&run, &link).unwrap();
    let output = fixture.flip("Review", None, Some("handoff"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "error: {}: team `forge` layout token `ghost` is not a declared role or valid \
             roleless cell\n",
            forge.display()
        )
    );
    assert_eq!(
        std::fs::read_to_string(run.join("blackboard.md")).unwrap(),
        BOARD
    );
    assert!(fixture.signals().is_empty());
}

#[test]
fn done_stops_the_checkout_language_server_not_the_archive() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::new();
    fixture.running("coder", None);
    let checkout = fixture.env.project_root.canonicalize().unwrap();
    let key = rimz::lsp::registry::key(&checkout, "fake").unwrap();
    let directory = fixture.env.runtime_root.join("rimz/lsp").join(key);
    std::fs::create_dir_all(&directory).unwrap();
    let entry = json!({
        "root": checkout, "server": "fake", "nonce": "test",
        "broker_pid": std::process::id(), "broker_start_token": "test",
        "state": "ready", "started_at_ms": 0, "estimate_bytes": 0,
        "settings_hash": "test", "request_count": 0, "peak_rss_kb": 0, "leases": []
    });
    serde_json::from_value::<rimz::lsp::registry::Entry>(entry.clone()).unwrap();
    std::fs::write(
        directory.join("entry.json"),
        serde_json::to_vec(&entry).unwrap(),
    )
    .unwrap();
    let listener = UnixListener::bind(directory.join("sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    success(fixture.flip("Done", None, Some("finished")));
    let (stream, _) = listener
        .accept()
        .expect("Done must reach the checkout's language server");
    let mut request = String::new();
    BufReader::new(stream).read_line(&mut request).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&request).unwrap(),
        json!({"op": "stop", "reason": "team done"})
    );
}

#[test]
fn stage_wake_reaches_the_holder_of_a_swapped_seat() {
    let fixture = Fixture::new();
    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    let store = fixture.env.store();
    fixture.seed_member(
        "claude",
        "coder",
        "coder",
        None,
        "feature-team",
        &fixture.env.project_root,
    );
    fixture.seed_member(
        "claude",
        "reviewer",
        "reviewer",
        None,
        "feature-team",
        &fixture.env.project_root,
    );
    let mut observation =
        AgentLifecycleObservation::new(Some("session-first".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("coder".to_owned());
    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_3"));
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "seed",
            &observation,
        ))
        .unwrap();
    let source = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|row| row.agent_id == "session-first")
        .cloned()
        .unwrap();
    let swap = store
        .begin_agent_swap(
            &source,
            &rimz::store::writer::AgentLaunchRequest {
                kind: source.kind.clone(),
                agent_id: "launch_swap".into(),
                name: rimz::store::writer::AgentLaunchName::Soft("coder".into()),
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                launch: rimz::agents::LaunchParams {
                    team: source.team.clone(),
                    role: source.role.clone(),
                    lane: source.lane.clone(),
                    ..Default::default()
                },
                run_id: None,
                prompt: None,
            },
            rimz::store::writer::AgentLaunchScope {
                session_name: workspace.session_name.clone(),
                cwd: fixture.env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    store
        .bind_agent_launch(
            swap.single_identity().unwrap(),
            &workspace.session_name,
            &fixture.env.project_root,
            &PaneId::from_parts(MuxName::Zellij, "terminal_5"),
            None,
        )
        .unwrap();
    let mut observation =
        AgentLifecycleObservation::new(Some("session-new".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("coder".to_owned());
    observation.launch_id = Some("launch_coder".into());
    observation.launch.epoch = Some(1);
    observation.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_5"));
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "seed",
            &observation,
        ))
        .unwrap();
    std::fs::write(
        fixture.board(),
        BOARD.replace("Build (@coder)", "Review (@reviewer)"),
    )
    .unwrap();
    fixture.live_panes(&["terminal_3", "terminal_5"]);
    // The swap's bind stamps this test process as the holder's runtime
    // owner, so a flip without a caller would resolve the holder itself.
    success(fixture.flip(
        "Build",
        Some("reviewer"),
        Some("Continue with the new session."),
    ));
    let records = fixture.stage_records();
    assert_eq!(
        records
            .iter()
            .map(|record| record.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["session-new"],
        "the stage wake goes to the holder, never the replaced session"
    );
}

#[test]
fn stop_receipt_names_the_cohort_and_held_board() {
    for registered in [true, false] {
        let fixture = Fixture::new();
        if registered {
            fixture.running("coder", Some("terminal_3"));
        } else {
            fixture.unregistered(false);
        }
        fixture.live_panes(&["terminal_3"]);
        std::fs::write(fixture.board(), BOARD).unwrap();
        let audit = fixture
            .env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap();
        let owner = audit.agents[0].runtime_owner.as_ref().unwrap().pid;
        let failed = fixture
            .command()
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "100")
            .env("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE", "1")
            .args(["teams", "stop", "forge#feature-team"])
            .output()
            .unwrap();
        assert_eq!(failed.status.code(), Some(1), "{failed:?}");
        let receipt = String::from_utf8_lossy(&failed.stdout);
        assert!(
            receipt.starts_with("forge#feature-team: 0 of 1 member stopped\n"),
            "{receipt}"
        );
        assert!(
            receipt.contains(
                "error @coder#feature-team: @coder#feature-team: a pane still hosts it: \
                 zellij:terminal_3"
            ),
            "{receipt}"
        );
        assert!(!receipt.contains("board at"), "{receipt}");
        assert_eq!(
            rimz::proc::process_liveness(owner, None),
            rimz::proc::ProcessLiveness::Live,
            "{receipt}"
        );

        let started = Instant::now();
        let receipt = success(
            fixture
                .command()
                .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "1000")
                .args(["teams", "stop", "forge#feature-team"])
                .output()
                .unwrap(),
        );
        assert!(
            receipt.starts_with("stopped forge#feature-team (1 member)\n"),
            "{receipt}"
        );
        assert!(receipt.contains("stopped @coder"), "{receipt}");
        assert!(started.elapsed() >= Duration::from_millis(1000));
        assert!(!receipt.contains("still running"), "{receipt}");
        assert!(
            receipt.contains("board at Build; the checkout stays held"),
            "{receipt}"
        );
        assert!(
            receipt.contains("Resume: rimz teams resume 'forge#feature-team'"),
            "{receipt}"
        );
        assert!(
            receipt.contains("rimz teams flip 'forge#feature-team' Done"),
            "{receipt}"
        );
    }
}

#[test]
fn stop_receipt_resume_command_reopens_the_unregistered_cohort() {
    let fixture = Fixture::new();
    fixture.unregistered(false);
    let mut resume = fixture.launch_command();
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let mut owner = Command::new("cat")
        .env("HOME", &fixture.env.home_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    fixture
        .env
        .store()
        .attach_agent_pane(
            &AgentKind::new_unchecked("claude"),
            &"launch_coder".into(),
            Some(&"launch_coder".into()),
            &Default::default(),
            &workspace.session_name,
            &PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            rimz::store::runtime::process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "launch_coder",
                owner.id(),
            ),
            None,
            None,
            None,
        )
        .unwrap();
    let audit = fixture
        .env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    assert_eq!(
        rimz::store::runtime::agent_liveness(&audit.agents[0]),
        rimz::store::runtime::AgentLiveness::Live { pid: owner.id() }
    );
    let trace = fixture.trace.clone();
    let release = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .contains("close-pane")
        {
            assert!(Instant::now() < deadline, "stop never closed the pane");
            std::thread::sleep(Duration::from_millis(25));
        }
        std::thread::sleep(Duration::from_secs(1));
        drop(owner.stdin.take());
        owner.wait().unwrap();
    });
    let receipt = success(
        fixture
            .command()
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "10000")
            .args(["teams", "stop", "forge#feature-team"])
            .output()
            .unwrap(),
    );
    let command = receipt
        .lines()
        .find_map(|line| {
            line.split_once("Resume: ")
                .and_then(|(_, tail)| tail.split_once(" · release: ").map(|(command, _)| command))
        })
        .unwrap();
    let args = shlex::split(command).unwrap();
    assert_eq!(args[0], "rimz");
    fixture.live_panes(&[]);
    let receipt = success(resume.args(&args[1..]).output().unwrap());
    assert!(
        receipt.starts_with("resuming forge in #feature-team"),
        "{receipt}"
    );
    release.join().unwrap();
}

#[test]
fn team_show_root_resume_command_reopens_registered_cohort() {
    assert_root_show_resume(true);
}

#[test]
fn team_show_root_resume_command_reopens_unregistered_cohort() {
    assert_root_show_resume(false);
}

fn assert_root_show_resume(registered: bool) {
    for root_alias in ["root", "main", "directory", "path"] {
        let fixture = Fixture::new();
        let root = &fixture.env.project_root;
        let directory = root.file_name().unwrap().to_str().unwrap();
        // An in-place team on trunk is the named lane of the team's name.
        let lane = "forge";
        if registered {
            fixture.ended_in("claude", "coder", lane);
        } else {
            fixture.seed_member("claude", "coder", "coder", None, lane, root);
            let workspace = fixture.env.resolve_workspace(root);
            let ended =
                AgentLifecycleObservation::new(Some("launch_coder".into()), LifecycleSignal::Ended);
            fixture
                .env
                .store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    "claude",
                    "AgentEnded",
                    &ended,
                ))
                .unwrap();
            std::fs::write(fixture.board(), BOARD).unwrap();
        }
        let alias = match root_alias {
            "directory" => directory,
            "path" => root.to_str().unwrap(),
            _ => root_alias,
        };
        let output = fixture
            .command()
            .args(["teams", "show", &format!("forge#{alias}")])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if root_alias != "root" {
            // Neither `main`, trunk's directory name, nor its path names trunk.
            assert!(!stderr.contains("#root"), "{root_alias}: {stderr}");
            continue;
        }
        assert!(stderr.contains("no live cohort in #root"), "{stderr}");
        let command = stderr
            .lines()
            .find_map(|line| line.split_once("; resume: ").map(|(_, command)| command))
            .unwrap();
        let args = shlex::split(command).unwrap();
        assert_eq!(args[0], "rimz");
        let receipt = success(fixture.launch_command().args(&args[1..]).output().unwrap());
        assert!(
            receipt.starts_with(&format!("resuming forge in #{lane}")),
            "{receipt}"
        );
        assert_eq!(command, format!("rimz teams resume 'forge#{lane}'"));
    }
}

#[test]
fn team_resume_resolves_a_root_named_lane_without_git() {
    assert_resume_lane("project/forge");
}

#[test]
fn team_resume_resolves_a_lane_outside_the_worktree_charset() {
    assert_resume_lane("my.repo/forge");
}

#[test]
fn team_resume_reads_a_lane_less_cohort_under_a_spaced_name_as_absent() {
    let fixture = Fixture::new();
    let lane = "my repo/forge";
    fixture.seed_member(
        "claude",
        "coder",
        "coder",
        None,
        lane,
        &fixture.env.project_root,
    );
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = fixture
        .launch_command()
        .args(["teams", "resume", &format!("forge#{lane}")])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("nothing to resume for `forge#my repo/forge`"),
        "{stderr}"
    );
}

#[test]
fn team_resume_matches_the_custom_lane_not_the_linked_checkout_name() {
    assert_custom_lane_resume(true);
}

#[test]
fn team_resume_lists_the_board_held_lane_of_an_unregistered_cohort() {
    assert_custom_lane_resume(false);
}

fn assert_custom_lane_resume(registered: bool) {
    if crate::common::git::git_missing() {
        return;
    }
    let fixture = Fixture::new();
    crate::common::git::init_repo(&fixture.env.project_root);
    let checkout =
        rimz::worktree::worktree_path(&fixture.env.project_root, &Default::default(), "review")
            .unwrap();
    crate::common::git::git(
        &fixture.env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "review",
            checkout.to_str().unwrap(),
        ],
    );
    if registered {
        fixture.register(&checkout);
        fixture.ended_at_checkout("claude", "coder", "triage", &checkout);
    } else {
        fixture.seed_member("claude", "coder", "coder", None, "triage", &checkout);
    }
    std::fs::write(checkout.join(".rimz/team/blackboard.md"), BOARD).unwrap();
    let output = fixture
        .launch_command()
        .args(["teams", "resume", "forge#review"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout={}\nstderr={stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("#triage"), "{stderr}");
    let receipt = success(
        fixture
            .launch_command()
            .args(["teams", "resume", "forge#triage"])
            .output()
            .unwrap(),
    );
    assert!(
        receipt.starts_with("resuming forge in #triage"),
        "{receipt}"
    );
}

fn assert_resume_lane(lane: &str) {
    let fixture = Fixture::new();
    fixture.seed_member(
        "claude",
        "coder",
        "coder",
        None,
        lane,
        &fixture.env.project_root,
    );
    std::fs::write(fixture.board(), BOARD).unwrap();
    let receipt = success(
        fixture
            .launch_command()
            .args(["teams", "resume", &format!("forge#{lane}")])
            .output()
            .unwrap(),
    );
    assert!(
        receipt.starts_with(&format!("resuming forge in #{lane}")),
        "{receipt}"
    );
}

#[test]
fn addressed_flip_releases_a_stopped_unregistered_cohort() {
    finish_unregistered_board(true);
}

#[test]
fn unaddressed_flip_releases_a_stopped_unregistered_cohort() {
    finish_unregistered_board(false);
}

fn finish_unregistered_board(addressed: bool) {
    let fixture = Fixture::new();
    fixture.unregistered(true);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let mut command = fixture.command();
    command.args(["teams", "flip"]);
    if addressed {
        command.arg("forge#feature-team");
    }
    let receipt = success(command.args(["Done", "Abandoned."]).output().unwrap());
    assert!(receipt.contains("no live members"), "{receipt}");
    assert!(receipt.contains("checkout released"), "{receipt}");
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Done")
    );
    let audit = fixture
        .env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    assert!(
        rimz::harness::resume::inspect_team_hold(&audit.agents, &fixture.env.project_root)
            .is_none()
    );
}

#[test]
fn released_unregistered_cohort_resume_names_a_launch_not_the_failed_lane() {
    let fixture = Fixture::new();
    fixture.unregistered(true);
    std::fs::write(fixture.board(), BOARD).unwrap();
    success(
        fixture
            .command()
            .args(["teams", "flip", "forge#feature-team", "Done", "Abandoned."])
            .output()
            .unwrap(),
    );
    for target in ["forge#feature-team", "forge", "forge#typo"] {
        let output = fixture
            .launch_command()
            .args(["teams", "resume", target])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "nothing to resume for `{target}`; launch with `rimz teams forge`"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("retry with"), "{stderr}");
    }
}

#[test]
fn addressed_record_reaches_a_stopped_unregistered_cohort() {
    let fixture = Fixture::new();
    fixture.unregistered(true);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let receipt = success(
        fixture
            .command()
            .args([
                "teams",
                "record",
                "forge#feature-team",
                "Result",
                "Abandoned before registration.",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(receipt, "recorded Result @user\n");
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Abandoned before registration.")
    );
}

#[test]
fn user_can_finish_a_board_without_live_members() {
    use rimz::harness::team_stage::{self, FlipRequest, Flipper};
    let fixture = Fixture::new();
    std::fs::write(fixture.board(), BOARD).unwrap();
    let receipt = team_stage::flip(FlipRequest {
        workspace: &fixture.env.resolve_workspace(&fixture.env.project_root),
        store: &fixture.env.store(),
        instance: &"forge#feature-team".parse().unwrap(),
        team: &serde_json::from_value(
            json!({"roles": [{"role": "coder", "profile": "worker", "owns": ["Build"]}]}),
        )
        .unwrap(),
        worktree: &fixture.env.project_root,
        members: &[],
        to: "Done",
        note: "Abandoned.",
        flip_compact: None,
        by: Flipper::User,
        mux: None,
        now: jiff::Timestamp::now(),
    })
    .unwrap();
    assert_eq!(receipt.to, "Done");
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Done")
    );
}

#[test]
fn addressed_board_commands_reach_live_and_stopped_cohorts() {
    let fixture = Fixture::new();
    fixture.seed("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let receipt = success(
        fixture
            .command()
            .current_dir(&fixture.env.home_root)
            .env_remove(rimz::workspace::ENV_WORKTREE_PATH)
            .arg("--root")
            .arg(&fixture.env.project_root)
            .args([
                "teams",
                "flip",
                "forge#feature-team",
                "Review",
                "Review this.",
            ])
            .output()
            .unwrap(),
    );
    assert!(receipt.contains("Flipped Build -> Review"), "{receipt}");
    success(
        fixture
            .command()
            .args([
                "teams",
                "record",
                "forge#feature/team",
                "Result",
                "Delivered.",
            ])
            .output()
            .unwrap(),
    );
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Delivered.")
    );
    fixture.ended("claude", "coder");
    let receipt = success(
        fixture
            .command()
            .args(["teams", "flip", "forge#feature-team", "Done", "Finished."])
            .output()
            .unwrap(),
    );
    assert!(receipt.contains("no live members"), "{receipt}");
    assert!(receipt.contains("checkout released"), "{receipt}");
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(
        board.contains("Stage: Done")
            && board.contains("@user: Review -> Done")
            && board.contains("Finished."),
        "{board}"
    );
    assert!(
        fixture
            .signals()
            .iter()
            .any(|signal| signal.payload.get("to") == Some(&json!("Done")))
    );
    let audit = fixture
        .env
        .store()
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    assert!(
        rimz::harness::resume::inspect_team_hold(&audit.agents, &fixture.env.project_root)
            .is_none()
    );
}

#[test]
fn addressed_board_commands_match_lanes_like_the_drive_verbs() {
    let fixture = Fixture::new();
    fixture.seed_member(
        "claude",
        "coder",
        "coder",
        None,
        "root",
        &fixture.env.project_root,
    );
    std::fs::write(fixture.board(), BOARD).unwrap();
    let receipt = success(
        fixture
            .command()
            .args(["teams", "flip", "forge#root", "Review", "Review this."])
            .output()
            .unwrap(),
    );
    assert!(receipt.contains("Flipped Build -> Review"), "{receipt}");
    fixture.ended_in("claude", "coder", "");
    let receipt = success(
        fixture
            .command()
            .args(["teams", "flip", "forge#root", "Done", "Finished."])
            .output()
            .unwrap(),
    );
    assert!(receipt.contains("checkout released"), "{receipt}");
}

#[test]
fn record_bootstraps_without_a_cohort_or_side_effects_then_flip_uses_the_board() {
    let fixture = Fixture::new();
    let receipt = success(
        fixture
            .command()
            .args(["teams", "record", "goal", "Ship it."])
            .output()
            .unwrap(),
    );
    assert_eq!(receipt, "recorded Goal @user\n");
    let bootstrapped = std::fs::read_to_string(fixture.board()).unwrap();
    let entry = bootstrapped
        .strip_prefix("# Blackboard\n\n## Goal\n")
        .and_then(|rest| rest.strip_suffix("\n## Decisions\n\n## Progress\n\n## Result\n"))
        .unwrap_or_else(|| panic!("{bootstrapped}"));
    assert!(entry.ends_with(" @user: Ship it.\n"), "{entry}");
    assert!(fixture.signals().is_empty());
    assert!(
        fixture
            .env
            .store()
            .list_pending_messages()
            .unwrap()
            .is_empty()
    );
    fixture.seed("coder", None);
    success(fixture.flip("Build", Some("coder"), Some("Start.")));
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(board.starts_with("# Blackboard\nStage: Build (@coder)\n"));
    assert!(board.contains(entry));
    assert_eq!(board.matches("## Progress").count(), 1);
    assert!(board.contains("@coder: opened Build"));
}

#[test]
fn flip_and_record_receipts_name_each_member_beside_its_role() {
    let fixture = Fixture::new();
    fixture.seed_member(
        "claude",
        "amber-thread",
        "coder",
        None,
        "feature-team",
        &fixture.env.project_root,
    );
    std::fs::write(fixture.board(), BOARD).unwrap();
    let mut record = fixture.command();
    record
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch_amber-thread")
        .args(["teams", "record", "Decisions", "keep it"]);
    assert_eq!(
        success(record.output().unwrap()),
        "recorded Decisions @coder (@amber-thread)\n"
    );
    let output = success(fixture.flip("Review", Some("amber-thread"), Some("handoff")));
    assert!(
        output.contains("Flipped Build -> Review by @coder (@amber-thread)  ("),
        "{output}"
    );

    let fixture = Fixture::new();
    fixture.running("coder", None);
    fixture.seed_member(
        "claude",
        "round-binder",
        "reviewer",
        None,
        "feature-team",
        &fixture.env.project_root,
    );
    for event in ["SessionStart", "UserPromptSubmit"] {
        fixture.feed_from(
            "claude",
            "round-binder",
            "round-binder",
            event,
            None,
            None,
            "work",
        );
    }
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = success(fixture.flip("Review", None, Some("handoff")));
    assert!(
        output.contains("  owner    @reviewer (@round-binder), "),
        "{output}"
    );
}

#[test]
fn record_member_multiline_stdin_and_file_print_one_line_receipts() {
    let fixture = Fixture::new();
    fixture.seed("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let mut command = fixture.command();
    command
        .args(["teams", "record", "Goal", "--stdin"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch_coder")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = fixture
        .env
        .spawn_payload(command, "first\r\n## Injected\n\nStage: Done\n")
        .wait_with_output()
        .unwrap();
    assert_eq!(success(output), "recorded Goal @coder\n");
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(
        board.contains("@coder: first\n  ## Injected\n\n  Stage: Done\n"),
        "{board}"
    );
    assert!(board.contains("Stage: Build (@coder)"));
    assert!(!board.contains("\n## Injected"));
    let file = fixture.env.project_root.join("entry.txt");
    std::fs::write(&file, "Outcome\nnext").unwrap();
    let receipt = success(
        fixture
            .command()
            .args(["teams", "record", "Result", "--file"])
            .arg(file)
            .output()
            .unwrap(),
    );
    assert_eq!(receipt, "recorded Result @user\n");
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("@user: Outcome\n  next\n")
    );
    assert!(fixture.signals().is_empty());
    assert!(
        fixture
            .env
            .store()
            .list_pending_messages()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn record_refusals_leave_board_unchanged() {
    let fixture = Fixture::new();
    std::fs::write(fixture.board(), BOARD).unwrap();
    for (section, text, expected) in [
        (
            "Progress",
            "x",
            "`Progress` belongs to `rimz teams flip`; record takes Goal, Decisions, or Result",
        ),
        (
            "Progress log",
            "x",
            "`Progress log` belongs to `rimz teams flip`; record takes Goal, Decisions, or Result",
        ),
        (
            "Stage",
            "x",
            "`Stage` belongs to `rimz teams flip`; record takes Goal, Decisions, or Result",
        ),
        (
            "Evidence",
            "x",
            "unknown board section `Evidence`; choose Goal, Decisions, or Result",
        ),
        (
            "Goal",
            " \r\n ",
            "provide nonblank text for the board entry",
        ),
    ] {
        let output = fixture
            .command()
            .args(["teams", "record", section, text])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
        assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    }
}

#[test]
fn record_refuses_a_member_of_another_worktree() {
    let fixture = Fixture::new();
    let elsewhere = tempfile::tempdir().unwrap();
    fixture.seed_member(
        "claude",
        "coder",
        "coder",
        None,
        "elsewhere",
        elsewhere.path(),
    );
    let output = fixture
        .command()
        .args(["teams", "record", "Goal", "x"])
        .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "launch_coder")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("calling agent belongs to a team cohort in another worktree"),
        "{output:?}"
    );
    assert!(!fixture.board().exists());
}

#[test]
fn done_flip_stops_checkout_server_but_review_does_not() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let fixture = Fixture::new();
    fixture.running("coder", None);
    fixture.running("reviewer", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let config = serde_json::from_value(json!({
        "command": [crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"))],
        "extensions": ["rs"], "root-markers": ["Cargo.toml"], "memory-estimate": "1M"
    })).unwrap();
    let request = rimz::lsp::admission::ServeRequest {
        root: fixture.env.project_root.canonicalize().unwrap(),
        project: fixture.env.project_root.clone(),
        server: "rust".into(),
        settings_hash: rimz::lsp::history::settings_hash(&config),
        config,
        policy: rimz::config::LspConfig {
            reserve_min: "0".into(),
            reserve_percent: 0,
            ..Default::default()
        },
        eager: false,
    };
    let (mut broker, directory) = super::lsp::spawn_test_broker(&fixture.env, &request);
    let rpc = |value: serde_json::Value| -> serde_json::Value {
        let mut stream = UnixStream::connect(directory.join("sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        writeln!(stream, "{value}").unwrap();
        let mut response = String::new();
        BufReader::new(stream).read_line(&mut response).unwrap();
        serde_json::from_str(&response).unwrap()
    };
    assert_eq!(
        rpc(
            json!({"op": "query", "method": "workspace/symbol", "params": {"query": "ready"}, "wait_ms": 4000})
        )["result"],
        json!([])
    );
    success(fixture.flip("Review", None, Some("Review it.")));
    assert_eq!(rpc(json!({"op": "status"}))["state"], "ready");
    success(fixture.flip("Done", None, Some("Finished.")));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = rpc(json!({"op": "status"}));
        if status["state"]["dormant"]["reason"] == "team done" && status["server_pid"].is_null() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Done did not stop server: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        rpc(json!({"op": "stop", "reason": "checkout removed"}))["ok"],
        true
    );
    broker.wait().unwrap();
}

/// The blackboard tools write the caller's own cohort board, found from its recorded launch,
/// from a server whose process directory is outside the room, and a flip answers the stage it
/// opened with that stage's owner: `@role`, `you` for the caller, none at `Done`.
#[test]
fn blackboard_tools_write_the_callers_board_from_outside_the_room() {
    let fixture = Fixture::new();
    fixture.seed("reviewer", None);
    // A seat's name differs from its role, and the record answer names only the role.
    fixture.seed_launched("apt-spire", Some("coder"), None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut coder = fixture.serve("apt-spire", outside.path());
    assert_eq!(
        coder.answer(
            1,
            "blackboard_record",
            json!({"section": "decisions", "text": "Parse with nom."}),
        ),
        (json!("recorded Decisions @coder"), false)
    );
    assert_eq!(
        coder.answer(
            2,
            "blackboard_flip",
            json!({"stage": "Review", "note": "Built."}),
        ),
        (json!({"stage": "Review", "owner": "@reviewer"}), false)
    );
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(board.contains("Parse with nom."), "{board}");
    assert!(board.contains("Stage: Review (@reviewer)"), "{board}");
    assert_eq!(fixture.signals().len(), 1);
    assert_eq!(
        coder.answer(
            3,
            "blackboard_flip",
            json!({"stage": "Build", "note": "One more pass."}),
        ),
        (json!({"stage": "Build", "owner": "you"}), false)
    );
    assert_eq!(
        coder.answer(
            4,
            "blackboard_flip",
            json!({"stage": "Done", "note": "Shipped."}),
        ),
        (json!({"stage": "Done"}), false)
    );
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(board.contains("Stage: Done\n"), "{board}");
    assert_eq!(fixture.signals().len(), 3);
}

/// A tool flip refuses, as the command does, while another live cohort of the caller's team
/// shares its board's checkout, and writes nothing.
#[test]
fn a_blackboard_flip_refuses_a_board_another_cohort_of_its_team_shares() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.seed_member(
        "claude",
        "duplicate-coder",
        "coder",
        None,
        "duplicate-channel",
        &fixture.env.project_root,
    );
    let outside = tempfile::tempdir().unwrap();
    let (failure, is_error) = fixture.serve("coder", outside.path()).answer(
        1,
        "blackboard_flip",
        json!({"stage": "Review", "note": "Built."}),
    );
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({"error": format!(
            "team `forge` has multiple live cohorts in worktree {} in lanes #duplicate-channel, \
            #feature-team; stop the extra cohorts with `rimz teams stop forge#<lane>` before \
            flipping",
            fixture.env.project_root.display()
        )})
    );
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    let signals = fixture.signals();
    assert!(signals.is_empty(), "{signals:#?}");
}

/// A caller with no recorded launch, or on no live team, is refused with the shell command that
/// writes a board, and nothing is written.
#[test]
fn blackboard_tools_refuse_a_caller_on_no_live_team() {
    let fixture = Fixture::new();
    fixture.seed("coder", None);
    fixture.seed_launched("boss", None, None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let outside = tempfile::tempdir().unwrap();
    for (caller, error) in [
        ("ghost", "the calling agent has no recorded launch"),
        ("boss", "the calling agent is on no live team"),
    ] {
        let mut server = fixture.serve(caller, outside.path());
        assert_eq!(
            server.answer(
                1,
                "blackboard_flip",
                json!({"stage": "Review", "note": "Built."}),
            ),
            (
                json!({"error": error, "hint": "flip with `rimz teams flip <Stage> \"<note>\"`"}),
                true
            )
        );
        assert_eq!(
            server.answer(
                2,
                "blackboard_record",
                json!({"section": "goal", "text": "A goal."}),
            ),
            (
                json!({
                    "error": error,
                    "hint": "record with `rimz teams record <Goal|Decisions|Result> \"<text>\"`",
                }),
                true
            )
        );
    }
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert!(fixture.signals().is_empty());
}

/// A tool flip that wrote the board and then could not deliver answers the library's error as
/// the command prints it.
#[test]
fn a_blackboard_flip_whose_delivery_failed_answers_the_library_error() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    std::fs::remove_file(fixture.env.agent_config_path("claude")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let (failure, is_error) = fixture.serve("coder", outside.path()).answer(
        1,
        "blackboard_flip",
        json!({"stage": "Review", "note": "review ready"}),
    );
    assert!(is_error, "{failure}");
    assert_eq!(
        failure,
        json!({"error": "completed board, signal; queued delivery requires claude hooks so \
            messages can deliver at turn boundaries; run `rimz hooks install claude`; re-run \
            `rimz teams flip 'forge#feature-team' Review \"<progress note>\"` to repeat the \
            signal and delivery"})
    );
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Review (@reviewer)")
    );
}

/// A tool flip into `Done` sends the leader's `TEAM_REPORT` to the launcher, and a tool flip out
/// of it reopens the team run so the next `Done` reports again, as the command's flips do. A flip
/// that fails after its board write settles the run as the board now stands, or its printed
/// retry does.
#[test]
fn blackboard_flips_report_the_team_at_done_and_reopen_it_after() {
    let fixture = Fixture::new();
    fixture.seed_launched("boss", None, None);
    fixture.seed_launched("reviewer", Some("reviewer"), Some("boss"));
    // The fixture's seats share one owner process, so the last seeded seat is the live caller.
    fixture.seed_launched("coder", Some("coder"), Some("boss"));
    std::fs::write(fixture.board(), BOARD).unwrap();
    let store = fixture.env.store();
    let leader = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("coder"))
        .unwrap();
    rimz::harness::run::create_peer_prompt(
        store.paths(),
        &leader,
        None,
        rimz::agents::registry::definition_by_kind("claude").unwrap(),
        "Ship the feature.",
        &fixture.env.project_root,
        rimz::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .expect("the prompted leader of an agent-launched team holds a team run");
    let instance = "forge#feature-team"
        .parse::<rimz::ids::TeamInstanceId>()
        .unwrap();
    let answer = |text: &str| {
        let open = rimz::harness::run::open_team_run_for(store.paths(), &instance)
            .unwrap()
            .expect("an open team run");
        rimz::harness::run::record_assistant_message(
            store.paths(),
            &open.run_id,
            "claude",
            &leader.agent_id,
            text.to_owned(),
        )
        .unwrap();
    };
    let team_reports = || {
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                message.sender
                    == MessageSender::Harness {
                        notice: HarnessNotice::TeamReport,
                    }
            })
            .collect::<Vec<_>>()
    };
    let outside = tempfile::tempdir().unwrap();
    let mut coder = fixture.serve("coder", outside.path());
    answer("Shipped: PR #1.");
    assert_eq!(
        coder.answer(
            1,
            "blackboard_flip",
            json!({"stage": "Done", "note": "Finished."}),
        ),
        (json!({"stage": "Done"}), false)
    );
    let reports = team_reports();
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert_eq!(reports[0].agent_id.as_str(), "boss");
    assert_eq!(reports[0].gate, DeliveryGate::Done);
    assert!(
        reports[0]
            .text
            .starts_with("Team forge#feature-team reached Done; its leader reports:\n- @coder: "),
        "{}",
        reports[0].text
    );
    assert!(
        rimz::harness::run::open_team_run_for(store.paths(), &instance)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        coder.answer(
            2,
            "blackboard_flip",
            json!({"stage": "Review", "note": "One more pass."}),
        ),
        (json!({"stage": "Review", "owner": "@reviewer"}), false)
    );
    assert!(
        rimz::harness::run::open_team_run_for(store.paths(), &instance)
            .unwrap()
            .is_some(),
        "the flip out of Done reopens the team run"
    );
    answer("Fixed the review finding.");
    assert_eq!(
        coder.answer(
            3,
            "blackboard_flip",
            json!({"stage": "Done", "note": "Finished again."}),
        ),
        (json!({"stage": "Done"}), false)
    );
    assert_eq!(team_reports().len(), 2, "every Done reports");

    // A flip out of Done whose owner delivery fails has still left Done: it reopens the run, and
    // its printed retry keeps that run for the next Done to report.
    let open_run = || rimz::harness::run::open_team_run_for(store.paths(), &instance).unwrap();
    fixture.hook("reviewer", "SessionStart", None);
    fixture.hook("reviewer", "UserPromptSubmit", None);
    std::fs::remove_file(fixture.env.agent_config_path("claude")).unwrap();
    let partial = fixture.flip("Review", None, Some("A last pass."));
    let stderr = String::from_utf8_lossy(&partial.stderr);
    assert!(
        !partial.status.success() && stderr.contains("error: completed board, signal; "),
        "{stderr}"
    );
    let reopened = open_run().expect("the partial flip out of Done reopens the team run");
    fixture.env.install_agent_hooks("claude");
    success(fixture.flip("Review", None, Some("A last pass.")));
    assert_eq!(
        open_run().map(|run| run.run_id),
        Some(reopened.run_id),
        "the retry keeps the reopened run"
    );
    answer("Fixed the last finding.");
    success(fixture.flip("Done", None, Some("Finished for good.")));
    assert_eq!(team_reports().len(), 3, "every Done reports");

    // A flip into Done whose signal append fails has still reached Done, and the store failure
    // behind it fails the report too, so the printed retry from Done to Done sends the report.
    success(fixture.flip("Review", None, Some("Reopened once more.")));
    answer("Closed the follow-up.");
    let lock = store.paths().workspace_lock.clone();
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    let partial = fixture.flip("Done", None, Some("Finished the follow-up."));
    std::fs::remove_dir(&lock).unwrap();
    let stderr = String::from_utf8_lossy(&partial.stderr);
    assert!(
        !partial.status.success() && stderr.contains("error: completed board; "),
        "{stderr}"
    );
    assert_eq!(team_reports().len(), 3, "{stderr}");
    let retry = success(fixture.flip("Done", None, Some("Finished the follow-up.")));
    assert!(retry.contains("report   TEAM_REPORT to @boss"), "{retry}");
    assert_eq!(team_reports().len(), 4, "the retried Done reports");
}

struct Fixture {
    env: Env,
    panes: PathBuf,
    trace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        env.install_agent_hooks("claude");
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
        crate::common::write_definition(&env, "teams", "forge", CONFIG, "Complete the work.");
        let panes = env.write_pane_fixture(&[]);
        let trace = env.project_root.join("stage-mux.log");
        let fixture = Self { env, panes, trace };
        fixture.register(&fixture.env.project_root);
        fixture
    }

    fn board(&self) -> PathBuf {
        let link = self.env.project_root.join(".rimz/team");
        link.canonicalize().unwrap_or(link).join("blackboard.md")
    }

    fn register(&self, checkout: &Path) {
        rimz::harness::team_notes::register(
            &self.env.store(),
            checkout,
            "forge",
            &toml::from_str("stages = ['Build', 'Review']").unwrap(),
            rimz::harness::team_notes::Launch::Resume,
        )
        .unwrap();
    }

    fn command(&self) -> Command {
        let mut command = self.env.rimz();
        command
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", &self.trace)
            .env("RIMZ_TEST_PANE_LIST", &self.panes)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .env(rimz::workspace::ENV_WORKTREE_PATH, &self.env.project_root)
            .env(rimz::workspace::ENV_CHANNEL, "feature-team")
            .args(["--mux", "zellij"]);
        command
    }

    fn launch_command(&self) -> Command {
        let shim = crate::common::write_env_dump_shim(&self.env, "claude");
        let shell = crate::common::write_fake_login_shell(&self.env, "test-sh", &[]);
        std::fs::write(
            self.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        crate::common::room::seed_live_zellij_room(
            &self.env.runtime_paths(),
            &workspace.session_name,
            Vec::new(),
        );
        let mut command = self.command();
        command
            .env("PATH", crate::common::path_with_front(&shim))
            .env("SHELL", shell)
            .env(
                "RIMZ_TEST_AGENT_ENV_DUMP",
                self.env.home_root.join("agent-env"),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]");
        command
    }

    fn seed(&self, role: &str, parent: Option<&str>) {
        self.seed_member(
            "claude",
            role,
            role,
            parent,
            "feature-team",
            &self.env.project_root,
        );
    }

    fn unregistered(&self, ended: bool) {
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        let launch = rimz::store::writer::AgentLaunchIdentity {
            launch_id: None,
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "launch_coder".into(),
            name: "coder".into(),
            name_explicit: true,
            launch: rimz::agents::LaunchParams {
                team: Some("forge".into()),
                role: Some("coder".into()),
                lane: Some(crate::common::wait::stamped_lane(
                    &self.env,
                    &self.env.project_root,
                    "feature-team",
                )),
                ..Default::default()
            },
            run_id: None,
            prompt: None,
        };
        if ended {
            self.seed("coder", None);
            let observation =
                AgentLifecycleObservation::new(Some(launch.agent_id), LifecycleSignal::Ended);
            self.env
                .store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    "claude",
                    "seed",
                    &observation,
                ))
                .unwrap();
            let audit = self
                .env
                .store()
                .runtime_projection(rimz::RuntimeScope::Audit)
                .unwrap();
            assert_eq!(audit.agents.len(), 1);
            assert!(audit.agents[0].agent_id.is_provisional());
            assert!(audit.agents[0].ended_at.is_some());
            assert_eq!(
                rimz::store::runtime::agent_liveness(&audit.agents[0]),
                rimz::store::runtime::AgentLiveness::Unknown
            );
            let snapshot = self.env.store().snapshot().unwrap();
            assert!(rimz::address::team_cohorts(snapshot.agents.iter()).is_empty());
        } else {
            // The bound card's owner stands in for the launch's own process, which a stop
            // may signal; a bind from this process would make the test runner that owner.
            let mut owner = std::process::Command::new("sleep");
            let owner = owner.scrub_session_env().arg("30").spawn().unwrap();
            let runtime_owner = rimz::store::runtime::process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                launch.agent_id.as_str(),
                owner.id(),
            );
            std::thread::spawn(move || owner.wait_with_output());
            self.env
                .store()
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id,
                    &workspace.session_name,
                    &launch.kind,
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: launch.agent_id.clone(),
                        launch_id: Some(launch.agent_id.clone()),
                        agent_name: launch.name.clone(),
                        agent_name_explicit: true,
                        launch: launch.launch,
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_3")),
                        runtime_owner: Some(runtime_owner),
                        worktree_path: Some(self.env.project_root.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
        }
    }

    fn seed_member(
        &self,
        kind: &str,
        name: &str,
        role: &str,
        parent: Option<&str>,
        channel: &str,
        worktree: &Path,
    ) {
        self.register(worktree);
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        let mut launched = EventEnvelope::agent_launched(
            workspace.workspace_id,
            &workspace.session_name,
            &AgentKind::new_unchecked(kind),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("launch_{name}")),
                launch_id: Some(AgentSessionId::from(format!("launch_{name}"))),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    team: Some("forge".to_owned()),
                    role: Some(role.to_owned()),
                    lane: Some(crate::common::wait::stamped_lane(
                        &self.env, worktree, channel,
                    )),
                    parent_agent_id: parent.map(AgentSessionId::from),
                    parent_agent_kind: parent.map(|_| AgentKind::new_unchecked("claude")),
                    launch_depth: parent.map(|_| 1),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(worktree.display().to_string()),
                worktree_branch: Some(channel.to_owned()),
                prompt: None,
                description: None,
            },
        );
        if channel.parse::<rimz::ids::LaneName>().is_err() {
            // No lane holds this name (a directory with a space), so only an
            // older binary's `channel` stamp can carry it: seed that wire form.
            let mut params: serde_json::Value =
                serde_json::from_str(launched.params.get()).unwrap();
            params["channel"] = channel.into();
            params.as_object_mut().unwrap().remove("lane");
            launched.params = serde_json::value::to_raw_value(&params).unwrap();
        }
        self.env.store().append_event(&launched).unwrap();
    }

    /// Seed a live row launched by the agent `launched_by`: a team seat when
    /// `role` is set, a plain agent otherwise.
    ///
    /// Every seat shares the fixture's one owner process, so the seat hooked last is the caller a
    /// `serve` session resolves. Hook another seat after a `serve` session starts and that
    /// session's tool calls fail with "the calling agent has no recorded launch"; drive the flips
    /// after that point through the CLI as the user.
    fn seed_launched(&self, name: &str, role: Option<&str>, launched_by: Option<&str>) {
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        self.env
            .store()
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id,
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(format!("launch_{name}")),
                    launch_id: Some(AgentSessionId::from(format!("launch_{name}"))),
                    agent_name: name.to_owned(),
                    agent_name_explicit: true,
                    launch: rimz::agents::LaunchParams {
                        team: role.map(|_| "forge".to_owned()),
                        role: role.map(ToOwned::to_owned),
                        lane: Some(crate::common::wait::stamped_lane(
                            &self.env,
                            &self.env.project_root,
                            "feature-team",
                        )),
                        launch_depth: launched_by.map(|_| 1),
                        launched_by: launched_by.map(|launcher| {
                            Box::new(rimz::agents::LaunchedBy {
                                kind: AgentKind::new_unchecked("claude"),
                                agent_id: AgentSessionId::from(format!("launch_{launcher}")),
                            })
                        }),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(self.env.project_root.display().to_string()),
                    worktree_branch: Some("feature-team".to_owned()),
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        self.hook(name, "SessionStart", None);
        self.hook(name, "UserPromptSubmit", None);
    }

    /// Feed one hook as the agent `role`, which makes it the live caller (see `seed_launched`).
    fn hook(&self, role: &str, event: &str, pane: Option<&str>) {
        self.feed(role, event, pane, None);
    }

    /// One hook's stdout; `runtime_env` feeds it as a launch stamped with the runtime switch
    /// does, from the provider's current directory, with a long reply wait so load cannot turn
    /// a drainer stage-notice reply neutral.
    fn feed(
        &self,
        role: &str,
        event: &str,
        pane: Option<&str>,
        runtime_env: Option<&Path>,
    ) -> String {
        self.feed_from("claude", role, role, event, pane, runtime_env, "work")
    }

    #[allow(clippy::too_many_arguments)]
    fn feed_with_seat(
        &self,
        source: &str,
        name: &str,
        session: &str,
        event: &str,
        pane: Option<&str>,
        runtime_env: Option<&Path>,
        seat: Option<(&str, &str)>,
        payload_cwd: Option<&Path>,
        prompt: &str,
    ) -> String {
        let mut command = self.command();
        if let Some(cwd) = runtime_env {
            command
                .env(rimz::harness::launch::ENV_RUNTIME_ENV, "1")
                .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000")
                .current_dir(cwd);
        }
        if let Some((team, role)) = seat {
            command
                .env(rimz::harness::launch::ENV_TEAM, team)
                .env(rimz::harness::launch::ENV_AGENT_ROLE, role);
        }
        command
            .args(["hooks", "feed", "--source", source])
            .env(rimz::harness::launch::ENV_AGENT_NAME, name)
            .env("RIMZ_AGENT_PID", self.env.agent_owner_pid().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(pane) = pane {
            command.env("ZELLIJ_PANE_ID", pane.strip_prefix("terminal_").unwrap());
        }
        let output = self
            .env
            .spawn_payload(
                command,
                &json!({
                    "hook_event_name": event,
                    "session_id": session,
                    "cwd": payload_cwd.or(runtime_env).unwrap_or(&self.env.project_root),
                    "worktree_branch": "feature-team",
                    "prompt": prompt
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        self.env.drain_hooks();
        success(output)
    }

    #[allow(clippy::too_many_arguments)]
    fn feed_from(
        &self,
        source: &str,
        name: &str,
        session: &str,
        event: &str,
        pane: Option<&str>,
        runtime_env: Option<&Path>,
        prompt: &str,
    ) -> String {
        self.feed_with_seat(
            source,
            name,
            session,
            event,
            pane,
            runtime_env,
            None,
            None,
            prompt,
        )
    }

    /// Seed a `kind` member of `role` whose session `sess-<role>` registered and then ended,
    /// with no hook reactor running, as a crash leaves it.
    fn ended(&self, kind: &str, role: &str) -> AgentSessionId {
        self.ended_in(kind, role, "feature-team")
    }

    fn ended_in(&self, kind: &str, role: &str, channel: &str) -> AgentSessionId {
        self.ended_at_checkout(kind, role, channel, &self.env.project_root)
    }

    fn ended_at_checkout(
        &self,
        kind: &str,
        role: &str,
        channel: &str,
        checkout: &Path,
    ) -> AgentSessionId {
        self.ended_seat(
            "forge",
            kind,
            role,
            Some(role),
            None,
            None,
            channel,
            checkout,
        )
    }

    /// [`Self::ended_at_checkout`] for the seat `name` of `team`/`role` (none in a roleless team),
    /// launched from `profile` when one is given, at the layout agent-cell index `launch_ordinal`.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one launch identity field a seat test sets"
    )]
    fn ended_seat(
        &self,
        team: &str,
        kind: &str,
        name: &str,
        role: Option<&str>,
        profile: Option<&str>,
        launch_ordinal: Option<u32>,
        channel: &str,
        checkout: &Path,
    ) -> AgentSessionId {
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        let session = AgentSessionId::from(format!("sess-{name}"));
        for signal in [LifecycleSignal::Registered, LifecycleSignal::Ended] {
            let mut observation = AgentLifecycleObservation::new(Some(session.clone()), signal);
            observation.agent_name = Some(name.to_owned());
            observation.launch = rimz::agents::LaunchParams {
                team: Some(team.to_owned()),
                role: role.map(ToOwned::to_owned),
                profile: profile.map(ToOwned::to_owned),
                launch_ordinal,
                lane: Some(crate::common::wait::stamped_lane(
                    &self.env, checkout, channel,
                )),
                ..Default::default()
            };
            observation.worktree_path = Some(checkout.display().to_string());
            observation.worktree_branch = Some(channel.to_owned());
            self.env
                .store()
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    kind,
                    "seed",
                    &observation,
                ))
                .unwrap();
        }
        session
    }

    /// Resume `session` through the exec wrapper in pane `terminal_3`, with a provider that
    /// stays up, and return the wrapper once its re-wake has queued its Stage notice.
    fn resume(&self, kind: &str, role: &str, session: &AgentSessionId) -> Wrapper {
        let wrapper = self.spawn_resume(kind, role, session);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.stage_records().is_empty() {
            assert!(
                Instant::now() < deadline,
                "resume never re-woke the stage: {}\n{:#?}",
                self.wrapper_log(),
                self.env.read_events()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        wrapper
    }

    /// Start the resume wrapper without waiting for anything it writes.
    fn spawn_resume(&self, kind: &str, role: &str, session: &AgentSessionId) -> Wrapper {
        self.spawn_resume_with_env(kind, role, session, &[])
    }

    fn spawn_resume_with_env(
        &self,
        kind: &str,
        role: &str,
        session: &AgentSessionId,
        env: &[(&str, &Path)],
    ) -> Wrapper {
        self.spawn_resume_with(kind, role, session, env, false)
    }

    /// [`Self::spawn_resume_with_env`], as `rimz agents restart --no-continue` asks when
    /// `no_continue`.
    fn spawn_resume_with(
        &self,
        kind: &str,
        role: &str,
        session: &AgentSessionId,
        env: &[(&str, &Path)],
        no_continue: bool,
    ) -> Wrapper {
        self.spawn_resume_seat("forge", kind, Some(role), None, session, env, no_continue)
    }

    /// [`Self::spawn_resume_with`] for a seat of `team`/`role` (none in a roleless team), launched
    /// from `profile` when one is given.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one launch identity field a seat test sets"
    )]
    fn spawn_resume_seat(
        &self,
        team: &str,
        kind: &str,
        role: Option<&str>,
        profile: Option<&str>,
        session: &AgentSessionId,
        env: &[(&str, &Path)],
        no_continue: bool,
    ) -> Wrapper {
        let shims = self.env.home_root.join("provider-shims");
        // The wrapper's informational `--version` probe gets a prompt failure (an unknown
        // version) instead of a provider that sleeps through the probe's timeout. The provider
        // writes its NUL-separated argv for `Self::provider_argv`.
        let argv_log = shlex::try_quote(self.provider_argv_path(kind).to_str().unwrap())
            .unwrap()
            .into_owned();
        crate::common::write_path_shim(
            &shims,
            kind,
            &format!(
                "[ \"$1\" = --version ] && exit 1\nprintf '%s\\0' \"$@\" > {argv_log}.tmp\n\
                 mv {argv_log}.tmp {argv_log}\nexec sleep 60"
            ),
        );
        let stderr = self.wrapper_log_path();
        let mut request = ExecRequest {
            result_file: None,
            isolation_default: None,
            kind: AgentKind::new_unchecked(kind),
            action: ExecAction::Resume {
                session_id: session.to_string(),
                extra_args: Vec::new(),
            },
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            continue_session: false,
            no_continue,
            follow_up_message: None,
            reminder_section: None,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
            allowed_tools: None,
            tools: None,
            provider_account: ProviderAccountState::Unbound,
            run_id: None,
            // Closing the pane on exit keeps the wrapper supervising rather than exec'ing.
            worktree_path: None,
            close_pane_on_exit: true,
            exit_on_run_completion: false,
            subagent: false,
            identity: ExecIdentity::default(),
            rimz_capabilities: None,
            unload_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
        };
        request.identity.params = rimz::agents::LaunchParams {
            team: Some(team.to_owned()),
            role: role.map(ToOwned::to_owned),
            profile: profile.map(ToOwned::to_owned),
            lane: Some(crate::common::wait::stamped_lane(
                &self.env,
                &self.env.project_root,
                "feature-team",
            )),
            isolation: Some(rimz::config::Isolation::Host),
            ..Default::default()
        };
        Wrapper(
            self.command()
                .envs(env.iter().copied())
                .args(crate::common::exec_args(&self.env, &request))
                .arg("--root")
                .arg(&self.env.project_root)
                .env("SHELL", "/definitely/not/a/shell")
                .env("PATH", crate::common::path_with_front(&shims))
                .env("ZELLIJ_PANE_ID", "3")
                .env("RUST_LOG", "warn,rimz::cli::agents_cmd::exec=debug")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap(),
        )
    }

    fn provider_argv_path(&self, kind: &str) -> PathBuf {
        self.env.home_root.join(format!("{kind}-provider.argv"))
    }

    /// The resumed provider's argv after its program name, once it has started.
    fn provider_argv(&self, kind: &str) -> Vec<String> {
        let path = self.provider_argv_path(kind);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "the provider never started: {}",
                self.wrapper_log()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        std::fs::read_to_string(path)
            .unwrap()
            .split_terminator('\0')
            .map(ToOwned::to_owned)
            .collect()
    }

    /// Poll the event log until `done` holds.
    fn wait_for(&self, done: impl Fn(&[EventEnvelope]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let events = self.env.read_events();
            if done(&events) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out: {}\n{events:#?}",
                self.wrapper_log()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn wrapper_log_path(&self) -> PathBuf {
        self.env.home_root.join("resume-wrapper.err")
    }

    fn wrapper_log(&self) -> String {
        std::fs::read_to_string(self.wrapper_log_path()).unwrap_or_default()
    }

    /// The wrapper's stderr once it holds `line`.
    fn wrapper_log_until(&self, line: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = self.wrapper_log();
            if log.contains(line) {
                return log;
            }
            assert!(
                Instant::now() < deadline,
                "no `{line}` in the wrapper log: {log}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Sweep until the record `id` reaches `status`.
    fn sweep_until(&self, id: &rimz::ids::MessageId, status: MessageStatus) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            success(self.command().args(["message", "sweep"]).output().unwrap());
            let current = self
                .env
                .store()
                .list_messages()
                .unwrap()
                .into_iter()
                .find(|message| &message.message_id == id)
                .map(|message| message.status);
            if current == Some(status) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{id} remained {current:?}: {}",
                String::from_utf8_lossy(
                    &self
                        .command()
                        .args(["message", "show", id.as_str()])
                        .output()
                        .unwrap()
                        .stdout
                )
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stage_records(&self) -> Vec<rimz::store::message::MessageRecord> {
        let (live, history) = self.env.store().list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .filter(|message| {
                message.sender
                    == MessageSender::Harness {
                        notice: HarnessNotice::Stage,
                    }
            })
            .collect()
    }

    /// Queue a `rimz teams resume` PROMPT to the leader card `(kind, leader)`, naming `members`
    /// at their current launch and epoch as the ones its return brings back.
    fn return_prompt(
        &self,
        kind: &str,
        leader: &AgentSessionId,
        members: &[&str],
    ) -> rimz::store::message::MessageRecord {
        let store = self.env.store();
        let agents = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let returning = members
            .iter()
            .map(|name| {
                let agent = agents
                    .iter()
                    .find(|agent| agent.name.as_deref() == Some(name))
                    .unwrap();
                rimz::store::message::ReturningMember {
                    launch_id: agent.launch_key().clone(),
                    epoch: agent.epoch,
                }
            })
            .collect();
        let mut prompt = rimz::store::message::MessageRecord::new_for_card(
            self.env.workspace_id.clone(),
            AgentKind::new_unchecked(kind),
            leader.clone(),
            Some("coder".to_owned()),
            "say hi".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Human);
        prompt.team_return = returning;
        let workspace = self.env.resolve_workspace(&self.env.project_root);
        store
            .queue_message(&prompt, &workspace.session_name)
            .unwrap();
        prompt
    }

    fn running(&self, role: &str, pane: Option<&str>) {
        self.seed(role, None);
        self.hook(role, "SessionStart", pane);
        self.hook(role, "UserPromptSubmit", pane);
    }

    fn live_panes(&self, ids: &[&str]) {
        self.live_panes_running("claude", ids);
    }

    fn live_panes_running(&self, command: &str, ids: &[&str]) {
        let panes = ids
            .iter()
            .map(|pane| rimz::pane::PaneRef {
                pane_id: PaneId::from_parts(MuxName::Zellij, pane),
                session_name: "rimz-test".to_owned(),
                view_id: Some("tab_1".to_owned()),
                view_kind: Some(rimz::ids::ViewKind::Tab),
                view_name: Some("project".to_owned()),
                title: None,
                is_floating: false,
                command: Some(command.to_owned()),
                foreground_cmdline: None,
                spawn_command: None,
                cwd: Some(self.env.project_root.display().to_string()),
                pane_pid: None,
                pane_process_start: None,
                hosted_agent_kind: None,
                hosted_agent_process_start: None,
                resumed_session_id: None,
                elevated_agent: None,
                first_seen_at_ms: None,
            })
            .collect::<Vec<_>>();
        self.env.write_pane_fixture(&panes);
    }

    /// A `rimz-blackboard` server for the launch of `caller`, started in `outside` with a launch
    /// directory in the room that is not the board's checkout.
    fn serve(&self, caller: &str, outside: &Path) -> crate::mcp_server::McpServer {
        let start = self.env.project_root.join("src");
        std::fs::create_dir_all(&start).unwrap();
        let mut command = self.env.rimz();
        command
            .current_dir(outside)
            .args(["mcp", "serve", "--launch-env"])
            .env("RIMZ_MCP_SERVE", "rimz-blackboard")
            .env("RIMZ_MCP_CWD", &start)
            // A launch carries its room's pin, which names the room from any directory.
            .env(rimz::workspace::ENV_WORKSPACE_ID, self.env.workspace_id.as_str())
            .env(rimz::workspace::ENV_PROJECT_ROOT, &self.env.project_root)
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", &self.trace)
            .env("RIMZ_TEST_PANE_LIST", &self.panes)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(
                rimz::harness::launch::ENV_AGENT_ID,
                format!("launch_{caller}"),
            );
        let mut server = crate::mcp_server::McpServer::spawn(command);
        server.initialize();
        server
    }

    fn flip(&self, to: &str, caller: Option<&str>, note: Option<&str>) -> Output {
        let mut command = self.command();
        command.args(["teams", "flip", to, "--team", "forge"]);
        if let Some(caller) = caller {
            command
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(
                    rimz::harness::launch::ENV_AGENT_ID,
                    format!("launch_{caller}"),
                );
        }
        if let Some(note) = note {
            command.arg(note);
        }
        command.output().unwrap()
    }

    fn signals(&self) -> Vec<SignalEventPayload> {
        self.env
            .read_events()
            .iter()
            .filter_map(|event| match event.kind() {
                EventKind::Signal(signal) if signal.name.as_str() == "team.stage" => Some(signal),
                _ => None,
            })
            .collect()
    }

    fn context_tokens(&self, role: &str, used: u64) {
        self.context_reading(role, used, None);
    }

    /// The context sidecar's reading for `role`, with the retention of its newest cache write.
    fn context_reading(
        &self,
        role: &str,
        used: u64,
        cache_write: Option<rimz::agents::context::CacheWriteRetention>,
    ) {
        let mut context = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
        context.last_cache_write = cache_write;
        context.tokens = Some(rimz::agents::AgentTokenUsage {
            context_window_size: Some(200_000),
            current_usage: Some(rimz::agents::AgentCurrentUsage {
                input_tokens: Some(used),
                ..Default::default()
            }),
            ..Default::default()
        });
        let record =
            rimz::agents::context::record::AgentContextRecord::new("claude", role, context);
        rimz::store::agent_context::write_record(&self.env.runtime_paths(), &record).unwrap();
    }

    /// Flip coder's Build to Review mid-turn, over the limit, and return the queued command.
    fn queued_flip_compaction(&self) -> rimz::store::message::MessageRecord {
        let output = success(self.flip("Review", Some("coder"), Some("handoff")));
        assert!(output.contains("compact  queued"), "{output}");
        let command = self
            .env
            .store()
            .list_messages()
            .unwrap()
            .into_iter()
            .find(|message| message.body == MessageBody::Command)
            .unwrap();
        assert_eq!(command.idle_since, None);
        command
    }

    /// Close `role`'s turn without running boundary delivery before its next prompt.
    fn end_turn_without_boundary(&self, role: &str) {
        self.end_turn_without_boundary_at(role, jiff::Timestamp::now());
    }

    fn end_turn_without_boundary_at(&self, role: &str, at: jiff::Timestamp) {
        let mut event = EventEnvelope::agent_lifecycle(
            self.env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "test",
            &AgentLifecycleObservation::new(
                Some(role.into()),
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
            ),
        );
        event.timestamp = at;
        self.env.store().append_event(&event).unwrap();
    }

    /// Waits for a detached `message deliver` to type the compact command and press its Enter.
    fn wait_for_compact_then_enter(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let lines = crate::common::trace_lines(&self.trace);
            if lines
                .iter()
                .position(|line| line.ends_with("\t/compact "))
                .is_some_and(|at| {
                    lines[at..]
                        .iter()
                        .any(|line| crate::common::is_enter_key(line))
                })
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for /compact and its Enter; trace: {lines:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn sweep(&self) {
        success(self.command().args(["message", "sweep"]).output().unwrap());
    }

    fn row(&self, role: &str) -> rimz::agents::AgentState {
        self.env
            .store()
            .audit_rows()
            .unwrap()
            .iter()
            .find(|agent| agent.agent_id.as_str() == role)
            .unwrap()
            .clone()
    }

    /// The status of message `id`, live or in history, read in one locked view: a terminal
    /// transition removes the live row before it appends the history row.
    fn message_status(&self, id: &rimz::ids::MessageId) -> MessageStatus {
        let (live, history) = self.env.store().list_messages_and_history().unwrap();
        live.into_iter()
            .chain(history)
            .find(|message| message.message_id == *id)
            .unwrap_or_else(|| panic!("no message {id}"))
            .status
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn flip_cli_persists_board_signal_and_owner_note() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    fixture.running("reviewer", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let note = "Review the consumer boundary.\rKeep the evidence.\nReady.";
    let output = success(fixture.flip("Review", None, Some(note)));
    assert!(
        output.contains("Flipped Build -> Review by @user"),
        "{output}"
    );
    insta::assert_snapshot!(output.replace(fixture.env.project_root.file_name().unwrap().to_str().unwrap(), "<worktree>"), @"
    Flipped Build -> Review by @user  (forge#feature-team · <worktree>)
      Build → [Review] → Done
      owner    @reviewer, woken at its next turn boundary
    ");
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(board.contains("Stage: Review (@reviewer)\n"));
    assert!(board.contains(
        "@user: Build -> Review — Review the consumer boundary. Keep the evidence. Ready.\n"
    ));
    assert!(board.ends_with("\n## Evidence\nKeep this section.\n"));
    assert!(board.contains("- existing entry\n"));
    let stamp = board
        .lines()
        .find_map(|line| {
            line.strip_prefix("- ")?
                .split_once(" @user:")
                .map(|(stamp, _)| stamp)
        })
        .unwrap();
    jiff::Timestamp::strptime("%Y-%m-%dT%H:%M:%S%:z", stamp).unwrap();
    let signals = fixture.signals();
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].source, SignalSource::Team);
    let payload = &signals[0].payload;
    assert_eq!(payload["instance"], "forge#feature-team");
    assert_eq!(payload["from"], "Build");
    assert_eq!(payload["to"], "Review");
    assert_eq!(payload["owner"], "reviewer");
    assert_eq!(payload["by"], "user");
    assert_eq!(
        payload["board"],
        json!(fixture.board().canonicalize().unwrap())
    );
    assert_eq!(payload["note"], note);
    let flips = rimz::harness::team_stage::stage_flips(&fixture.env.store()).unwrap();
    assert_eq!(flips.len(), 1);
    assert_eq!(flips[0].channel(), "feature-team");
    assert_eq!(flips[0].from.as_deref(), Some("Build"));
    assert_eq!(flips[0].to, "Review");
    assert_eq!(flips[0].by, "user");
    assert_eq!(flips[0].note.as_deref(), Some(note));
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "reviewer");
    assert_eq!(messages[0].gate, DeliveryGate::Done);
    assert_eq!(
        messages[0].sender,
        MessageSender::Harness {
            notice: HarnessNotice::Stage
        }
    );
    assert_eq!(
        messages[0].text,
        format!(
            "@user flipped the stage Build -> Review. Review is yours: pick it up from .rimz/team/blackboard.md.\n\nNote: {note}\n\nYour report goes in your stage file and anything for the user to @coder; end the turn with the flip and no pane text."
        )
    );
    assert!(!messages[0].text.lines().any(|line| line.starts_with('{')));
}

#[test]
fn transcript_renders_flips_in_the_lane() {
    let fixture = Fixture::new();
    fixture.running("reviewer", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    success(fixture.flip("Review", None, Some("Review the seam.")));

    let json: serde_json::Value = serde_json::from_str(&success(
        fixture
            .command()
            .args(["transcript", "#feature-team", "--json"])
            .output()
            .unwrap(),
    ))
    .unwrap();
    let flip = json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry.get("stage").is_some())
        .expect("flip entry");
    assert_eq!(flip["from"], "user");
    assert_eq!(flip["text"], "Review the seam.");
    assert_eq!(flip["stage"]["from"], "Build");
    assert_eq!(flip["stage"]["to"], "Review");
    let human = success(
        fixture
            .command()
            .args(["transcript", "#feature-team", "--color", "never"])
            .output()
            .unwrap(),
    );
    // The user's flip continues the user's own prompt line from `running`.
    let flip_line = human
        .lines()
        .skip_while(|line| *line != "work")
        .nth(1)
        .unwrap_or_default();
    assert!(flip_line.starts_with("⇢ Build → Review  "), "{human}");
    assert!(flip_line.ends_with("  Review the seam."), "{human}");
}

#[test]
fn prompt_submit_lists_a_memory_file_written_after_launch_once() {
    let fixture = Fixture::new();
    fixture.seed("coder", None);
    fixture.hook("coder", "SessionStart", None);
    fixture.seed("reviewer", None);
    fixture.hook("reviewer", "SessionStart", None);
    std::fs::write(
        fixture.env.project_root.join(".rimz/team/plan-notes.md"),
        "plan\n",
    )
    .unwrap();
    assert_eq!(
        fixture.feed_with_seat(
            "claude",
            "coder",
            "coder",
            "UserPromptSubmit",
            None,
            None,
            Some(("forge", "coder")),
            None,
            "work",
        ),
        "",
        "a launch without the switch"
    );
    let below = fixture.env.project_root.join("crates");
    std::fs::create_dir(&below).unwrap();
    let foreign_cwd = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    ] {
        let status = Command::new("git")
            .current_dir(&fixture.env.project_root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    // Leader (`coder`) sampled from a subdirectory with the team link at the worktree root
    // and an unrelated payload cwd: git and the team-link walk ignore payload cwd.
    let reply: serde_json::Value = serde_json::from_str(&fixture.feed_with_seat(
        "claude",
        "coder",
        "coder",
        "UserPromptSubmit",
        None,
        Some(&below),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "work",
    ))
    .unwrap();
    let reply = &reply["hookSpecificOutput"];
    assert_eq!(reply["hookEventName"], "UserPromptSubmit");
    let context = reply["additionalContext"].as_str().unwrap();
    assert!(
        context.starts_with(
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n## "
        ),
        "{context}"
    );
    assert!(context.ends_with("</system_reminder>"), "{context}");
    assert_eq!(
        fixture.feed_with_seat(
            "claude",
            "coder",
            "coder",
            "UserPromptSubmit",
            None,
            Some(&below),
            Some(("forge", "coder")),
            Some(foreign_cwd.path()),
            "work",
        ),
        "",
        "the second prompt of the same conversation"
    );

    // Non-leader seat (`reviewer`) gets the member wording when no board exists.
    let member_reply: serde_json::Value = serde_json::from_str(&fixture.feed_with_seat(
        "claude",
        "reviewer",
        "reviewer",
        "UserPromptSubmit",
        None,
        Some(&below),
        Some(("forge", "reviewer")),
        Some(foreign_cwd.path()),
        "work",
    ))
    .unwrap();
    let member_context = member_reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        member_context.contains(
            "```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet; the leader has not opened it.\n\n```\n$ git status --short --branch\n"
        ),
        "{member_context}"
    );

    // A non-team launch (such as a `rimz subagents` child, whose launch clears RIMZ_TEAM)
    // gets the git fence and no team listing or board-missing paragraph.
    let solo_reply: serde_json::Value = serde_json::from_str(&fixture.feed_with_seat(
        "claude",
        "helper",
        "helper-sess",
        "UserPromptSubmit",
        None,
        Some(&below),
        None,
        Some(foreign_cwd.path()),
        "work",
    ))
    .unwrap();
    let solo_context = solo_reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        !solo_context.contains("$ ls .rimz/team/*.md"),
        "{solo_context}"
    );
    assert!(
        !solo_context.contains("There is no board yet"),
        "{solo_context}"
    );
    assert!(
        solo_context.contains("$ git status --short --branch\n## "),
        "{solo_context}"
    );

    // A later stage notice for the leader arrives through the drainer with the same
    // listing and leader board-missing paragraph from the shared renderer.
    let seat = rimz::testkit::agent_state("claude", "coder", jiff::Timestamp::now());
    let notice = rimz::store::message::MessageRecord::new(
        fixture.env.workspace_id.clone(),
        &seat,
        "Build is yours.".into(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Stage,
    });
    fixture
        .env
        .store()
        .queue_message(&notice, "teams-flip-test")
        .unwrap();
    fixture
        .env
        .store()
        .record_sent_batch(std::slice::from_ref(&notice), "teams-flip-test")
        .unwrap();
    let stage_reply: serde_json::Value = serde_json::from_str(&fixture.feed_with_seat(
        "claude",
        "coder",
        "coder",
        "UserPromptSubmit",
        None,
        Some(&below),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "Type: STAGE\nFrom: @rimz\nContent:\nBuild is yours.",
    ))
    .unwrap();
    let stage_context = stage_reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        stage_context.contains(
            "```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n"
        ),
        "{stage_context}"
    );
}

#[test]
fn subdirectory_team_link_drives_prompt_env_listing_and_board_note() {
    let fixture = Fixture::new();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    ] {
        let status = Command::new("git")
            .current_dir(&fixture.env.project_root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    fixture.seed("coder", None);
    fixture.hook("coder", "SessionStart", None);
    // Drop the root team link after `seed` (which re-registers project_root) so only the
    // subdirectory link will exist.
    std::fs::remove_file(fixture.env.project_root.join(".rimz/team")).unwrap();
    assert!(!fixture.env.project_root.join(".rimz/team").exists());
    let sub = fixture.env.project_root.join("crates/worker");
    let deep = sub.join("src");
    std::fs::create_dir_all(&deep).unwrap();
    let foreign_cwd = tempfile::tempdir().unwrap();

    let extract = |raw: &str| {
        let reply: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            reply["hookSpecificOutput"]["hookEventName"],
            "UserPromptSubmit"
        );
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Absent `.rimz/team`: listing shows `(no such files)` with no board-missing paragraph.
    let no_link = extract(&fixture.feed_with_seat(
        "claude",
        "coder",
        "sess-no-link",
        "UserPromptSubmit",
        None,
        Some(&deep),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "work",
    ));
    assert!(
        no_link.contains("```\n$ ls .rimz/team/*.md\n(no such files)\n```\n\n```\n$ git status --short --branch\n"),
        "{no_link}"
    );
    assert!(!no_link.contains("There is no board yet"), "{no_link}");

    // Register the team's archive link in the subdirectory, with no board yet.
    fixture.register(&sub);
    let sub_empty_leader = extract(&fixture.feed_with_seat(
        "claude",
        "coder",
        "sess-sub-empty-leader",
        "UserPromptSubmit",
        None,
        Some(&deep),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "work",
    ));
    assert!(
        sub_empty_leader.contains(
            "```\n$ ls .rimz/team/*.md\n(no such files)\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n"
        ),
        "{sub_empty_leader}"
    );

    // With a board in the subdirectory link, the frontend lists it and omits the paragraph.
    std::fs::write(sub.join(".rimz/team/blackboard.md"), BOARD).unwrap();
    let sub_board_leader = extract(&fixture.feed_with_seat(
        "claude",
        "coder",
        "coder",
        "UserPromptSubmit",
        None,
        Some(&deep),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "work",
    ));
    assert!(
        sub_board_leader.contains(
            "```\n$ ls .rimz/team/*.md\nblackboard.md\n```\n\n```\n$ git status --short --branch\n"
        ),
        "{sub_board_leader}"
    );
    assert!(
        !sub_board_leader.contains("There is no board yet"),
        "{sub_board_leader}"
    );

    // A later stage notice for the same conversation arrives through the drainer and scans the
    // same subdirectory link.
    let queue_stage = |body: &str| {
        let seat = rimz::testkit::agent_state("claude", "coder", jiff::Timestamp::now());
        let notice = rimz::store::message::MessageRecord::new(
            fixture.env.workspace_id.clone(),
            &seat,
            body.into(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::Stage,
        });
        fixture
            .env
            .store()
            .queue_message(&notice, "teams-flip-test")
            .unwrap();
        fixture
            .env
            .store()
            .record_sent_batch(std::slice::from_ref(&notice), "teams-flip-test")
            .unwrap();
    };
    queue_stage("Build is yours.");
    let stage_with_board = extract(&fixture.feed_with_seat(
        "claude",
        "coder",
        "coder",
        "UserPromptSubmit",
        None,
        Some(&deep),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "Type: STAGE\nFrom: @rimz\nContent:\nBuild is yours.",
    ));
    assert!(
        stage_with_board.contains(
            "```\n$ ls .rimz/team/*.md\nblackboard.md\n```\n\n```\n$ git status --short --branch\n"
        ),
        "{stage_with_board}"
    );
    assert!(
        !stage_with_board.contains("There is no board yet"),
        "{stage_with_board}"
    );

    // Removing the board while keeping the subdirectory link restores the leader paragraph on
    // a stage notice too.
    std::fs::remove_file(sub.join(".rimz/team/blackboard.md")).unwrap();
    queue_stage("Re-open the board.");
    let stage_without_board = extract(&fixture.feed_with_seat(
        "claude",
        "coder",
        "coder",
        "UserPromptSubmit",
        None,
        Some(&deep),
        Some(("forge", "coder")),
        Some(foreign_cwd.path()),
        "Type: STAGE\nFrom: @rimz\nContent:\nRe-open the board.",
    ));
    assert!(
        stage_without_board.contains(
            "```\n$ ls .rimz/team/*.md\n(no such files)\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n"
        ),
        "{stage_without_board}"
    );
}

#[test]
fn slow_git_drops_git_fence_and_keeps_team_listing_and_board_paragraph() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new();
    std::fs::write(
        fixture.env.project_root.join(".rimz/team/plan-notes.md"),
        "plan\n",
    )
    .unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    ] {
        let status = Command::new("git")
            .current_dir(&fixture.env.project_root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let real_git = Command::new("which")
        .arg("git")
        .output()
        .expect("locate real git");
    assert!(real_git.status.success());
    let real_git = String::from_utf8(real_git.stdout).unwrap();
    let real_git = real_git.trim();
    let bin_dir = tempfile::tempdir().unwrap();
    let fake_git = bin_dir.path().join("git");
    std::fs::write(
        &fake_git,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"status\" ]; then\n    sleep 30\n    exit 0\n  fi\ndone\nexec '{real_git}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Unanswered drainer socket ensures the frontend produces the reply itself.
    let store = fixture.env.store();
    let _lifetime =
        rimz::disk::lock::WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();

    let mut command = fixture.command();
    command
        .args(["hooks", "feed", "--source", "claude"])
        .env("PATH", crate::common::path_with_front(bin_dir.path()))
        .env(rimz::harness::launch::ENV_RUNTIME_ENV, "1")
        .env(rimz::harness::launch::ENV_TEAM, "forge")
        .env(rimz::harness::launch::ENV_AGENT_ROLE, "coder")
        .env(rimz::harness::launch::ENV_AGENT_NAME, "coder")
        .env("RIMZ_AGENT_PID", fixture.env.agent_owner_pid().to_string())
        .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000")
        .current_dir(&fixture.env.project_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let output = fixture
        .env
        .spawn_payload(
            command,
            &json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "slow-git-leader",
                "prompt": "open the board"
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(output.status.success(), "{output:?}");
    assert!(
        elapsed < Duration::from_secs(10),
        "slow git must time out at GIT_DEADLINE (1 s), took {elapsed:?}"
    );
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "slow git must keep listing and board-missing paragraph: {err}; stdout={:?}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(
        context,
        "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n</system_reminder>"
    );
}

#[test]
fn registration_rewake_reaches_stop_and_message_sweep_consumer() {
    let fixture = Fixture::new();
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.seed("coder", None);
    fixture.hook("coder", "SessionStart", None);
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert_eq!(fixture.signals().len(), 1);
    assert!(
        rimz::harness::team_stage::stage_flips(&fixture.env.store())
            .unwrap()
            .is_empty()
    );
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    let id = messages[0].message_id.clone();
    assert!(
        messages[0]
            .text
            .contains("The team resumed at stage Build, which is yours.")
    );
    // A real prompt answers the re-wake: its turn start withdraws the notice, which is never
    // typed, not even at the Stop that would have been its boundary.
    fixture.hook("coder", "UserPromptSubmit", Some("terminal_3"));
    fixture.live_panes(&["terminal_3"]);
    assert!(
        fixture
            .env
            .store()
            .list_pending_messages()
            .unwrap()
            .is_empty()
    );
    let withdrawn = fixture
        .env
        .store()
        .list_message_history()
        .unwrap()
        .into_iter()
        .find(|message| message.message_id == id)
        .unwrap();
    assert_eq!(withdrawn.status, MessageStatus::Canceled);
    assert_eq!(
        withdrawn.last_error.as_deref(),
        Some("agent was prompted after this message was queued")
    );
    fixture.hook("coder", "Stop", Some("terminal_3"));
    success(
        fixture
            .command()
            .args(["message", "sweep"])
            .output()
            .unwrap(),
    );
    let trace = std::fs::read_to_string(&fixture.trace).unwrap_or_default();
    let stage = "Type: STAGE"
        .bytes()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join("\t");
    assert!(
        !trace.contains(&stage),
        "a withdrawn notice reached the pane: {trace}"
    );
    assert_eq!(fixture.signals().len(), 1, "Stop must not reopen the stage");
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
}

#[test]
fn flip_requires_a_positional_note_and_rejects_legacy_flags() {
    let fixture = Fixture::new();
    fixture.running("reviewer", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = fixture.flip("Review", None, None);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("<NOTE>"));
    for note in ["", " ", "\t\r\n", "\u{2003}"] {
        let output = fixture.flip("Review", None, Some(note));
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("nonblank progress note"));
    }
    for flag in ["--note", "-m", "--steer", "--worktree"] {
        let output = fixture
            .command()
            .args([
                "teams",
                "flip",
                "Review",
                "review now",
                "--team",
                "forge",
                flag,
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "accepted {flag}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    }
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert!(fixture.signals().is_empty());
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
}

#[test]
fn flip_bootstraps_a_missing_board_or_stage_without_losing_prose() {
    for existing in [None, Some("# Work\n\n## Evidence\nKeep this section.\n")] {
        let fixture = Fixture::new();
        fixture.running("reviewer", None);
        if let Some(existing) = existing {
            std::fs::write(fixture.board(), existing).unwrap();
        }
        let output = success(fixture.flip("Review", None, Some("Start the review.")));
        assert!(output.contains("Opened Review by @user"), "{output}");
        insta::allow_duplicates! {
        insta::assert_snapshot!(output.replace(fixture.env.project_root.file_name().unwrap().to_str().unwrap(), "<worktree>"), @"
            Opened Review by @user  (forge#feature-team · <worktree>)
              Build → [Review] → Done
              owner    @reviewer, woken at its next turn boundary
            ");
        }
        let board = std::fs::read_to_string(fixture.board()).unwrap();
        assert!(board.contains("Stage: Review (@reviewer)\n"), "{board}");
        assert!(
            board.contains("@user: opened Review — Start the review."),
            "{board}"
        );
        if existing.is_some() {
            assert!(
                board.contains("## Evidence\nKeep this section.\n"),
                "{board}"
            );
        }
        let signals = fixture.signals();
        assert_eq!(signals.len(), 1);
        assert!(!signals[0].payload.contains_key("from"));
        let messages = fixture.env.store().list_pending_messages().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].text,
            "@user opened the stage Review. Review is yours: pick it up from .rimz/team/blackboard.md.\n\nNote: Start the review.\n\nYour report goes in your stage file and anything for the user to @coder; end the turn with the flip and no pane text."
        );
    }
}

#[test]
fn user_can_flip_out_of_done_without_compacting_a_member() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    fixture.context_tokens("coder", 150_000);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let done = success(fixture.flip("Done", None, Some("Finished.")));
    assert!(done.contains("Build → Review → [Done]"), "{done}");
    assert!(!done.contains("owner"), "{done}");
    assert!(!done.contains("compact"), "{done}");
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    let reopened = success(fixture.flip("Review", None, Some("One more review.")));
    assert!(
        reopened.contains("Flipped Done -> Review by @user"),
        "{reopened}"
    );
    assert!(!reopened.contains("compact"), "{reopened}");
    let signals = fixture.signals();
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[1].payload["from"], "Done");
    assert_eq!(signals[1].payload["to"], "Review");
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "reviewer");
    assert_ne!(messages[0].body, MessageBody::Command);
}

#[test]
fn flip_selects_the_worktree_cohort_not_the_current_channel() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    let other = fixture.env.home_root.join("other-worktree");
    std::fs::create_dir_all(&other).unwrap();
    fixture.register(&other);
    std::fs::write(other.join(".rimz/team/blackboard.md"), BOARD).unwrap();
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.seed_member(
        "claude",
        "other-coder",
        "coder",
        None,
        "other-channel",
        &other,
    );
    let output = success(
        fixture
            .command()
            .env(rimz::workspace::ENV_CHANNEL, "other-channel")
            .args(["teams", "flip", "Review", "Local worktree only."])
            .output()
            .unwrap(),
    );
    assert!(output.contains("forge#feature-team"), "{output}");
    assert_eq!(
        std::fs::read_to_string(other.join(".rimz/team/blackboard.md")).unwrap(),
        BOARD
    );
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Review (@reviewer)")
    );
    let signals = fixture.signals();
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].payload["instance"], "forge#feature-team");
    fixture.seed_member(
        "claude",
        "duplicate-coder",
        "coder",
        None,
        "duplicate-channel",
        &fixture.env.project_root,
    );
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    for select_team in [false, true] {
        let mut command = fixture.command();
        command.args(["teams", "flip", "Build", "Ambiguous cohort."]);
        if select_team {
            command.args(["--team", "forge"]);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr).unwrap();
        insta::allow_duplicates! {
            insta::assert_snapshot!(error.replace(fixture.env.project_root.to_str().unwrap(), "<worktree>"), @"error: team `forge` has multiple live cohorts in worktree <worktree> in lanes #duplicate-channel, #feature-team; stop the extra cohorts with `rimz teams stop forge#<lane>` before flipping");
        }
    }
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), board);
    assert_eq!(fixture.signals().len(), 1);
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
}

#[test]
fn user_flip_resolves_git_toplevel_from_a_nested_directory() {
    let fixture = Fixture::new();
    success(
        Command::new("git")
            .args(["init", "--quiet"])
            .arg(&fixture.env.project_root)
            .output()
            .unwrap(),
    );
    fixture.running("coder", None);
    let nested = fixture.env.project_root.join("src/nested");
    std::fs::create_dir_all(&nested).unwrap();
    let output = success(
        fixture
            .command()
            .env_remove(rimz::workspace::ENV_WORKTREE_PATH)
            .current_dir(&nested)
            .args(["teams", "flip", "Build", "Start from a shell."])
            .output()
            .unwrap(),
    );
    assert!(output.contains("Opened Build by @user"), "{output}");
    assert!(fixture.board().exists());
    assert!(!nested.join("blackboard.md").exists());
    assert_eq!(
        fixture.signals()[0].payload["board"],
        json!(fixture.board().canonicalize().unwrap())
    );
}

#[test]
fn foreign_team_member_cannot_flip_the_selected_worktree_as_a_user() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    let other = fixture.env.home_root.join("other-worktree");
    std::fs::create_dir_all(&other).unwrap();
    fixture.register(&other);
    std::fs::write(other.join(".rimz/team/blackboard.md"), BOARD).unwrap();
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.seed_member(
        "claude",
        "other-coder",
        "coder",
        None,
        "other-channel",
        &other,
    );
    let output = fixture.flip("Review", Some("other-coder"), Some("Not my cohort."));
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("different team cohort"), "{error}");
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert_eq!(
        std::fs::read_to_string(other.join(".rimz/team/blackboard.md")).unwrap(),
        BOARD
    );
    assert!(fixture.signals().is_empty());
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
}

#[test]
fn flip_compaction_threshold_is_checked_before_queuing() {
    for live_pane in [true, false] {
        for used in [None, Some(99_999), Some(100_000), Some(100_001)] {
            let fixture = Fixture::new();
            fixture.running("coder", Some("terminal_3"));
            if live_pane {
                fixture.live_panes(&["terminal_3"]);
            }
            if let Some(used) = used {
                fixture.context_tokens("coder", used);
            }
            std::fs::write(fixture.board(), BOARD).unwrap();
            let output = success(fixture.flip("Review", Some("coder"), Some("Finished building.")));
            let messages = fixture.env.store().list_pending_messages().unwrap();
            let reached = used.is_some_and(|used| used >= 100_000);
            assert_eq!(
                messages.len(),
                usize::from(reached && live_pane),
                "{used:?}: {output}"
            );
            let assists =
                rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
            assert_eq!(assists.len(), usize::from(reached));
            if reached && live_pane {
                assert!(output.contains("compact  queued"), "{output}");
                assert_eq!(messages[0].body, MessageBody::Command);
                assert_eq!(messages[0].agent_id.as_str(), "coder");
                assert_eq!(messages[0].gate, DeliveryGate::Done);
                assert_eq!(messages[0].compacted_context_tokens, used);
                assert!(matches!(
                    &assists[0].assist,
                    rimz::harness::assist_log::Assist::FlipCompact { threshold: 100_000, occupied_tokens, .. } if *occupied_tokens == used
                ));
            } else if reached {
                assert!(
                    output.contains("compact  skipped: no bound pane"),
                    "{output}"
                );
                assert!(matches!(
                    &assists[0].assist,
                    rimz::harness::assist_log::Assist::FlipCompact {
                        message_id: None,
                        ..
                    }
                ));
            } else {
                assert!(!output.contains("compact"), "{output}");
            }
            assert!(
                std::fs::read_to_string(fixture.board())
                    .unwrap()
                    .contains("Stage: Review (@reviewer)\n")
            );
            assert_eq!(fixture.signals().len(), 1);
        }
    }
}

#[test]
fn flip_compaction_uses_machine_default_unless_role_overrides_it() {
    for (role_policy, default, expected_threshold) in [
        (None, "100k", Some(100_000)),
        (None, "off", None),
        (Some("off"), "100k", None),
        (Some("100k"), "200k", Some(100_000)),
        (None, "70%", Some(140_000)),
        (Some("70%"), "200k", Some(140_000)),
    ] {
        let fixture = Fixture::new();
        let role_config = CONFIG.replace(
            "flip-compact: 100k",
            &role_policy
                .map(|policy| format!("flip-compact: '{policy}'"))
                .unwrap_or_default(),
        );
        crate::common::write_definition(
            &fixture.env,
            "teams",
            "forge",
            &role_config,
            "Complete the work.",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            format!("[harness]\nflip_compact = \"{default}\"\n"),
        )
        .unwrap();
        fixture.running("coder", Some("terminal_3"));
        fixture.live_panes(&["terminal_3"]);
        fixture.context_tokens("coder", 190_000);
        std::fs::write(fixture.board(), BOARD).unwrap();
        let output = success(fixture.flip("Review", Some("coder"), Some("Finished.")));
        assert_eq!(
            output.contains("compact  queued"),
            expected_threshold.is_some(),
            "{output}"
        );
        assert_eq!(
            fixture.env.store().list_pending_messages().unwrap().len(),
            usize::from(expected_threshold.is_some())
        );
        if let Some(expected) = expected_threshold {
            assert!(
                output.contains(&format!("190k tokens, over {}k", expected / 1000)),
                "{output}"
            );
            let assists =
                rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
            assert!(
                matches!(&assists[0].assist, rimz::harness::assist_log::Assist::FlipCompact { threshold, .. } if *threshold == expected)
            );
        }
    }
}

#[test]
fn flipping_own_stage_to_done_never_compacts() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.live_panes(&["terminal_3"]);
    fixture.context_tokens("coder", 150_000);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = success(fixture.flip("Done", Some("coder"), Some("Finished.")));
    assert!(!output.contains("compact"), "{output}");
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    assert!(
        rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None).is_empty()
    );
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Done\n")
    );
    assert_eq!(fixture.signals().len(), 1);
}

#[test]
fn absent_owner_does_not_prevent_compacting_the_outgoing_stage_owner() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.live_panes(&["terminal_3"]);
    fixture.context_tokens("coder", 150_000);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = success(fixture.flip("Review", Some("coder"), Some("Ready for review.")));
    assert!(
        output.contains("owner    @reviewer, not live; woken on resume"),
        "{output}"
    );
    assert!(output.contains("compact  queued"), "{output}");
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "coder");
    assert_eq!(messages[0].body, MessageBody::Command);
    assert_eq!(messages[0].gate, DeliveryGate::Done);
    assert_eq!(fixture.signals().len(), 1);
}

#[test]
fn repeated_compaction_keeps_the_live_age_out_of_the_assist_record() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.live_panes(&["terminal_3"]);
    fixture.hook("coder", "Stop", Some("terminal_3"));
    fixture.hook("coder", "PreCompact", Some("terminal_3"));
    fixture.hook("coder", "PostCompact", Some("terminal_3"));
    fixture.context_tokens("coder", 150_000);
    let snapshot = fixture.env.store().snapshot_cached().unwrap();
    assert!(
        snapshot.agents.iter().any(|agent| {
            agent.agent_id.as_str() == "coder" && agent.compacted_awaiting_prompt.is_some()
        }),
        "PostCompact must seed the repeat guard: {:?}",
        snapshot.agents
    );
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = success(fixture.flip("Review", Some("coder"), Some("Ready for review.")));
    assert!(
        output.contains("compact  skipped: already compacted ")
            && output.contains(" ago and has not taken a turn since;"),
        "{output}"
    );
    let records = rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
    let errors = records
        .iter()
        .filter_map(|record| match &record.assist {
            rimz::harness::assist_log::Assist::FlipCompact { error, .. } => error.as_deref(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            "already compacted and has not taken a turn since; a compaction never follows a compaction"
        ]
    );
}

#[test]
fn missing_pane_skips_compaction_without_failing_the_flip() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.context_tokens("coder", 150_000);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = success(fixture.flip("Review", Some("coder"), Some("Ready for review.")));
    assert!(
        output.contains("compact  skipped: no bound pane"),
        "{output}"
    );
    assert_eq!(fixture.signals().len(), 1);
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Review (@reviewer)")
    );
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "reviewer");
    assert_ne!(messages[0].body, MessageBody::Command);
    assert!(rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None).iter().any(|record| matches!(
        &record.assist,
        rimz::harness::assist_log::Assist::FlipCompact { error: Some(error), .. } if error == "no bound pane"
    )));
}

#[test]
fn compaction_delivery_error_does_not_fail_a_completed_flip() {
    for broken_wait_stamp in [false, true] {
        let fixture = Fixture::new();
        fixture.running("coder", Some("terminal_3"));
        fixture.live_panes(&["terminal_3"]);
        fixture.hook("coder", "Stop", Some("terminal_3"));
        fixture.context_tokens("coder", 150_000);
        std::fs::write(fixture.board(), BOARD).unwrap();
        if broken_wait_stamp {
            std::fs::create_dir(fixture.env.runtime_paths().lane_path("message-wake.json"))
                .unwrap();
        }
        let output = success(
            fixture
                .command()
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(rimz::harness::launch::ENV_AGENT_ID, "launch_coder")
                .env("RIMZ_TEST_ZELLIJ_MODE", "fail-write")
                .args(["teams", "flip", "Review", "Finished.", "--team", "forge"])
                .output()
                .unwrap(),
        );
        assert!(output.contains("compact  queued"), "{output}");
        assert!(
            std::fs::read_to_string(fixture.board())
                .unwrap()
                .contains("Stage: Review (@reviewer)\n")
        );
        assert_eq!(fixture.signals().len(), 1);
        let messages = fixture.env.store().list_pending_messages().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].body, MessageBody::Command);
        assert!(messages[0].last_error.is_some());
        let trace = std::fs::read_to_string(&fixture.trace).unwrap();
        assert!(
            trace.contains("\taction\twrite-chars\t--pane-id\tterminal_3\t--\t/compact"),
            "compaction must attempt a pane write: {trace}"
        );
        assert!(rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None).iter().any(|record| matches!(
        &record.assist,
        rimz::harness::assist_log::Assist::FlipCompact { message_id: Some(id), delivered: false, error, .. } if id == messages[0].message_id.as_str() && error.is_none()
    )));
    }
}

#[test]
fn flip_precondition_errors_leave_board_signals_and_queue_unchanged() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let output = fixture.flip("Unknown", None, Some("handoff"));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown stage"));
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert!(fixture.signals().is_empty());
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    for (config, expected) in [
        (
            CONFIG
                .replace("owns: [Build]", "owns: []")
                .replace("owns: [Review]", "owns: []"),
            "has no owner",
        ),
        (CONFIG.replace("owns: [Review]", "owns: []"), "has no owner"),
        (
            CONFIG.replace("owns: [Review]", "owns: [Build]"),
            "owned by both",
        ),
    ] {
        crate::common::write_definition(
            &fixture.env,
            "teams",
            "forge",
            &config,
            "Complete the work.",
        );
        let output = fixture.flip("Review", None, Some("handoff"));
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
        assert!(fixture.signals().is_empty());
        assert!(fixture.env.store().list_messages().unwrap().is_empty());
    }
}

#[test]
fn member_hand_off_is_refused_on_an_uncommitted_worktree() {
    let fixture = Fixture::new();
    let root = &fixture.env.project_root;
    success(
        Command::new("git")
            .args(["init", "--quiet"])
            .arg(root)
            .output()
            .unwrap(),
    );
    std::fs::write(root.join(".git/info/exclude"), "/stage-mux.log\n").unwrap();
    fixture.running("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    std::fs::write(root.join("half-done.rs"), "fn broken(\n").unwrap();

    let output = fixture.flip("Review", Some("coder"), Some("handoff"));
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(
            "has uncommitted changes: half-done.rs; commit or discard them, then flip again"
        ),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    assert!(fixture.signals().is_empty());

    success(fixture.flip("Build", Some("coder"), Some("still building")));
    success(fixture.flip("Review", None, Some("user forces the hand-off")));
    std::fs::remove_file(root.join("half-done.rs")).unwrap();
    std::fs::write(root.join(".git/info/exclude"), "/stage-mux.log\n").unwrap();
    std::fs::write(fixture.board(), BOARD).unwrap();
    success(fixture.flip("Review", Some("coder"), Some("committed")));
    assert_eq!(fixture.signals().len(), 3);
}

#[test]
fn concurrent_flips_keep_the_board_ledger_and_signals_in_one_order() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    let children = ["Review", "Done"].map(|stage| {
        fixture
            .command()
            .args(["teams", "flip", stage, "handoff", "--team", "forge"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for child in children {
        success(child.wait_with_output().unwrap());
    }
    let signals = fixture.signals();
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[0].payload["from"], "Build");
    assert_eq!(signals[1].payload["from"], signals[0].payload["to"]);
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    let mut last_position = 0;
    for signal in &signals {
        let transition = format!(
            "@user: {} -> {}",
            signal.payload["from"].as_str().unwrap(),
            signal.payload["to"].as_str().unwrap()
        );
        let position = board.find(&transition).unwrap();
        assert!(position > last_position);
        last_position = position;
    }
    assert_eq!(
        rimz::harness::scratch::board_stage(&fixture.env.project_root)
            .unwrap()
            .name,
        signals[1].payload["to"].as_str().unwrap()
    );
}

#[test]
fn failed_owner_delivery_reports_partial_flip_and_same_stage_repairs_it() {
    let fixture = Fixture::new();
    fixture.running("reviewer", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    std::fs::remove_file(fixture.env.agent_config_path("claude")).unwrap();
    let output = fixture.flip("Review", None, Some("review ready"));
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("completed board, signal"), "{error}");
    assert!(
        error.contains("re-run `rimz teams flip 'forge#feature-team' Review \"<progress note>\"`"),
        "{error}"
    );
    insta::assert_snapshot!(error.as_ref(), @r#"error: completed board, signal; queued delivery requires claude hooks so messages can deliver at turn boundaries; run `rimz hooks install claude`; re-run `rimz teams flip 'forge#feature-team' Review "<progress note>"` to repeat the signal and delivery"#);
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Review (@reviewer)")
    );
    assert_eq!(fixture.signals().len(), 1);
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    fixture.env.install_agent_hooks("claude");
    success(fixture.flip("Review", None, Some("review ready")));
    let signals = fixture.signals();
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[1].payload["from"], "Review");
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].text,
        "@user re-opened Review. It is still yours: pick it up from .rimz/team/blackboard.md.\n\nNote: review ready\n\nYour report goes in your stage file and anything for the user to @coder; end the turn with the flip and no pane text."
    );
}

#[test]
fn same_role_and_foreign_stage_do_not_compact_or_enqueue() {
    let fixture = Fixture::new();
    crate::common::write_definition(
        &fixture.env,
        "teams",
        "forge",
        &CONFIG
            .replace("stages: [Build, Review]", "stages: [Build, Polish, Review]")
            .replace("owns: [Build]", "owns: [Build, Polish]"),
        "Complete the work.",
    );
    fixture.running("coder", Some("terminal_3"));
    fixture.live_panes(&["terminal_3"]);
    fixture.context_tokens("coder", 150_000);
    std::fs::write(fixture.board(), BOARD).unwrap();
    for (stage, expected) in [
        ("Build", "owner    you, carry on"),
        ("Polish", "owner    you, carry on"),
        ("Done", "Flipped Review -> Done"),
    ] {
        if stage == "Done" {
            std::fs::write(
                fixture.board(),
                BOARD.replace("Build (@coder)", "Review (@reviewer)"),
            )
            .unwrap();
        }
        let output = success(fixture.flip(stage, Some("coder"), Some("handoff")));
        assert!(output.contains(expected), "{output}");
        assert!(!output.contains("compact"), "{output}");
        assert!(fixture.env.store().list_messages().unwrap().is_empty());
        assert!(
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );
    }
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    assert!(board.contains("Stage: Done\n"));
    let signals = fixture.signals();
    assert_eq!(signals.len(), 3);
    assert!(!signals[2].payload.contains_key("owner"));
    fixture.hook("coder", "SessionStart", Some("terminal_3"));
    assert_eq!(fixture.signals(), signals);
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
}

/// A prompt the member takes after the flip does not withdraw its hand-off compaction: the
/// command is typed at the next turn end.
#[test]
fn queued_flip_compaction_survives_a_later_turn() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.context_tokens("coder", 150_000);
    let command = fixture.queued_flip_compaction();
    fixture.end_turn_without_boundary("coder");
    fixture.hook("coder", "UserPromptSubmit", Some("terminal_3"));
    let receiver = fixture.row("coder");
    assert!(receiver.turn_started_at > Some(command.enqueued_at));
    // The Stop hook's own deliverer types the command; the test only waits for it.
    fixture.hook("coder", "Stop", Some("terminal_3"));
    fixture.wait_for_compact_then_enter();
    assert_ne!(
        fixture.message_status(&command.message_id),
        MessageStatus::Canceled
    );
}

/// A message waits for the member mid-turn, the member flips over its limit, the compaction is
/// typed first at the turn end, and the waiting message follows once the compaction finishes.
#[test]
fn flip_compaction_is_typed_ahead_of_a_message_waiting_before_it() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    success(
        fixture
            .command()
            .args(["message", "@coder", "--", "Check the subagent report."])
            .output()
            .unwrap(),
    );
    let waiting = fixture.env.store().list_messages().unwrap()[0]
        .message_id
        .clone();
    fixture.context_tokens("coder", 150_000);
    let command = fixture.queued_flip_compaction();
    fixture.hook("coder", "Stop", Some("terminal_3"));
    fixture.wait_for_compact_then_enter();
    assert_eq!(
        fixture.message_status(&command.message_id),
        MessageStatus::Sent
    );
    assert_eq!(fixture.message_status(&waiting), MessageStatus::Queued);
    let lines = crate::common::trace_lines(&fixture.trace);
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("Check the subagent report.")),
        "trace={lines:?}"
    );
    fixture.hook("coder", "PreCompact", Some("terminal_3"));
    fixture.context_tokens("coder", 20_000);
    fixture.hook("coder", "PostCompact", Some("terminal_3"));
    assert_eq!(
        fixture.message_status(&command.message_id),
        MessageStatus::Delivered
    );
    wait_for_text_then_enter(&fixture.trace, "Check the subagent report.");
    assert_eq!(fixture.message_status(&waiting), MessageStatus::Sent);
}

/// A turn that outlives the cache lifetime (from a five-minute cache write) holds the command:
/// a sweep mid-turn leaves it queued, and the turn's end, whose requests rewrote the cache,
/// types it.
#[test]
fn flip_compaction_holds_through_a_turn_that_outlives_the_cache() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    // The last request closed ten minutes ago, and the open turn has made none since.
    fixture
        .end_turn_without_boundary_at("coder", jiff::Timestamp::now() - Duration::from_secs(600));
    fixture.hook("coder", "UserPromptSubmit", Some("terminal_3"));
    fixture.context_reading(
        "coder",
        150_000,
        Some(rimz::agents::context::CacheWriteRetention::FiveMinutes),
    );
    let command = fixture.queued_flip_compaction();
    fixture.sweep();
    assert_eq!(
        fixture.message_status(&command.message_id),
        MessageStatus::Queued
    );
    fixture.hook("coder", "Stop", Some("terminal_3"));
    fixture.wait_for_compact_then_enter();
    assert_ne!(
        fixture.message_status(&command.message_id),
        MessageStatus::Canceled
    );
}

/// A member at rest over its limit whose last request outlived its five-minute cache write has
/// the queued compaction withdrawn by the sweep, never typed onto the cold cache.
#[test]
fn resting_flip_compaction_is_withdrawn_once_the_cache_goes_cold() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.context_reading(
        "coder",
        150_000,
        Some(rimz::agents::context::CacheWriteRetention::FiveMinutes),
    );
    let command = fixture.queued_flip_compaction();
    // A plain rest, not a park: the turn's last request closed ten minutes ago.
    let ended = jiff::Timestamp::now() - Duration::from_secs(600);
    fixture.end_turn_without_boundary_at("coder", ended);
    let row = fixture.row("coder");
    assert!(!row.holds_open_turn(), "{row:?}");
    assert_eq!(row.last_request_at(), Some(ended));
    fixture.sweep();
    assert_eq!(
        fixture.message_status(&command.message_id),
        MessageStatus::Canceled
    );
    let history = fixture.env.store().list_message_history().unwrap();
    let withdrawn = history
        .iter()
        .find(|message| message.message_id == command.message_id)
        .unwrap();
    assert_eq!(
        withdrawn.last_error.as_deref(),
        Some("agent's prompt cache went cold before the compaction was typed")
    );
    let lines = crate::common::trace_lines(&fixture.trace);
    assert!(
        !lines.iter().any(|line| line.ends_with("\t/compact ")),
        "trace={lines:?}"
    );
}

/// The reading is judged at the turn end: a mid-turn drop under the limit (an auto-compaction
/// the turn then outgrew) leaves the command queued, and it is typed once the turn ends over it.
#[test]
fn flip_compaction_judges_the_reading_at_the_turn_end() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.context_tokens("coder", 150_000);
    let command = fixture.queued_flip_compaction();
    fixture.context_tokens("coder", 20_000);
    fixture.sweep();
    assert_eq!(
        fixture.message_status(&command.message_id),
        MessageStatus::Queued
    );
    fixture.context_tokens("coder", 150_000);
    fixture.hook("coder", "Stop", Some("terminal_3"));
    fixture.wait_for_compact_then_enter();
    assert_ne!(
        fixture.message_status(&command.message_id),
        MessageStatus::Canceled
    );
}

/// A compaction that lands between the flip and the command, followed by a turn, leaves the
/// member under its limit: the command is withdrawn, never typed.
#[test]
fn queued_flip_compaction_is_withdrawn_once_under_the_limit() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.context_tokens("coder", 150_000);
    let command = fixture.queued_flip_compaction();
    fixture.end_turn_without_boundary("coder");
    fixture.context_tokens("coder", 20_000);
    fixture.hook("coder", "UserPromptSubmit", Some("terminal_3"));
    // The Stop hook's own deliverer withdraws the command; the test only waits for it.
    fixture.hook("coder", "Stop", Some("terminal_3"));
    let deadline = Instant::now() + Duration::from_secs(30);
    while fixture.message_status(&command.message_id) != MessageStatus::Canceled {
        assert!(Instant::now() < deadline, "compaction never withdrawn");
        std::thread::sleep(Duration::from_millis(25));
    }
    let history = fixture.env.store().list_message_history().unwrap();
    let withdrawn = history
        .iter()
        .find(|message| message.message_id == command.message_id)
        .unwrap();
    assert_eq!(
        withdrawn.last_error.as_deref(),
        Some("agent is no longer over the hand-off limit")
    );
    let lines = crate::common::trace_lines(&fixture.trace);
    assert!(
        !lines.iter().any(|line| line.ends_with("\t/compact ")),
        "trace={lines:?}"
    );
}

#[test]
fn pending_compaction_does_not_repeat_or_prevent_owner_handoff() {
    let fixture = Fixture::new();
    fixture.running("coder", Some("terminal_3"));
    fixture.running("reviewer", None);
    fixture.live_panes(&["terminal_3"]);
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.context_tokens("coder", 150_000);
    let store = fixture.env.store();
    let first = success(fixture.flip("Review", Some("coder"), Some("handoff")));
    assert!(first.contains("compact  queued"), "{first}");
    let messages = store.list_pending_messages().unwrap();
    assert_eq!(messages.len(), 2);
    let pending = messages
        .iter()
        .find(|message| message.body == MessageBody::Command)
        .unwrap();
    assert_eq!(pending.agent_id.as_str(), "coder");
    assert_eq!(pending.gate, DeliveryGate::Done);
    assert!(pending.text.starts_with("/compact"));
    let pending_id = pending.message_id.clone();
    success(fixture.flip("Build", None, Some("return to build")));
    let output = success(fixture.flip("Review", Some("coder"), Some("handoff")));
    assert!(output.contains("skipped"), "{output}");
    // The first Review visit's notice and the Build visit's notice ended with their visits.
    let messages = store.list_pending_messages().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.body == MessageBody::Command)
            .count(),
        1
    );
    assert!(
        messages
            .iter()
            .any(|message| message.message_id == pending_id)
    );
    assert!(
        messages
            .iter()
            .any(|message| message.agent_id.as_str() == "reviewer"
                && message.text.contains("Review is yours"))
    );
    assert_eq!(fixture.signals().len(), 3);
    assert!(
        std::fs::read_to_string(fixture.board())
            .unwrap()
            .contains("Stage: Review (@reviewer)")
    );
}

#[test]
fn child_registration_does_not_rewake_owned_stage() {
    let fixture = Fixture::new();
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.seed("coder", Some("parent"));
    fixture.hook("coder", "SessionStart", None);
    assert!(fixture.signals().is_empty());
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
}

#[test]
fn absent_owner_is_rewoken_when_its_root_session_registers() {
    let fixture = Fixture::new();
    fixture.running("coder", None);
    std::fs::write(fixture.board(), BOARD).unwrap();
    success(fixture.flip("Review", None, Some("handoff")));
    assert!(fixture.env.store().list_messages().unwrap().is_empty());
    let board = std::fs::read_to_string(fixture.board()).unwrap();
    fixture.hook("coder", "SessionStart", None);
    assert_eq!(
        fixture.signals().len(),
        1,
        "non-owner registration must not reopen the stage"
    );
    fixture.seed("reviewer", None);
    fixture.hook("reviewer", "SessionStart", None);
    let signals = fixture.signals();
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[1].source, SignalSource::Team);
    assert_eq!(signals[1].payload["from"], "Review");
    assert_eq!(signals[1].payload["to"], "Review");
    assert_eq!(signals[1].payload["by"], "rimz");
    let messages = fixture.env.store().list_pending_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "reviewer");
    assert!(
        messages[0]
            .text
            .contains("The team resumed at stage Review, which is yours.")
    );
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), board);
}

/// A team restart opens a member that comes back fresh on no briefing: a non-owner with its own
/// wait outstanding launches with no prompt, and a stage owner takes its stage notice once it
/// registers, and nothing else. Its team binding stays armed for it and listed in its waits.
#[cfg(unix)]
#[test]
fn team_restart_opens_a_fresh_member_on_its_stage_notice_alone() {
    for owner in [false, true] {
        let fixture = Fixture::new();
        crate::common::write_definition(
            &fixture.env,
            "teams",
            "forge",
            &CONFIG.replace(
                "    owns: [Review]\n",
                "    owns: [Review]\n    signals: [deploy.done]\n",
            ),
            "Complete the work.",
        );
        crate::common::trust_claude_project(&fixture.env, &fixture.env.project_root);
        std::fs::write(fixture.board(), BOARD).unwrap();
        fixture.live_panes(&["terminal_1", "terminal_9999"]);
        fixture.seed("reviewer", None);
        fixture.hook("reviewer", "SessionStart", Some("terminal_1"));
        if owner {
            std::fs::write(
                fixture.board(),
                BOARD.replace("Stage: Build (@coder)", "Stage: Review (@reviewer)"),
            )
            .unwrap();
        }
        let as_reviewer = |command: &mut Command| {
            command
                .env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "launch_reviewer")
                .env("RIMZ_AGENT_NAME", "reviewer");
        };
        let mut wait = fixture.command();
        as_reviewer(wait.args(["watch", "team.stage=Done"]));
        success(wait.output().unwrap());
        let instances = crate::common::wait::wait_instances(&fixture.env);
        let (binding, _) = instances
            .0
            .iter()
            .find(|(_, entry)| entry.team.is_some())
            .unwrap_or_else(|| panic!("the reviewer's binding is armed: {instances:#?}"));
        let binding = binding.clone();

        let panes =
            r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"claude","pane_command":"claude"}]"#;
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let mut restart = fixture.launch_command();
        crate::common::room::seed_live_zellij_room(
            &fixture.env.runtime_paths(),
            &workspace.session_name,
            serde_json::from_str(panes).unwrap(),
        );
        let receipt = success(
            restart
                .args(["teams", "restart", "forge"])
                .env("RIMZ_TEST_ZELLIJ_LIST_PANES", panes)
                .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
                .output()
                .unwrap(),
        );
        assert!(receipt.contains("restarted @reviewer"), "{receipt}");
        let rows = fixture.env.store().audit_rows().unwrap();
        let replacement = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("launch_reviewer") && row.epoch == 1)
            .unwrap_or_else(|| panic!("the restart reserved epoch 1: {rows:#?}"));
        assert_eq!(
            (owner, replacement.first_prompt.as_deref()),
            (owner, None),
            "a team restart launches a fresh member with no prompt"
        );

        let instances = crate::common::wait::wait_instances(&fixture.env);
        let target = instances
            .0
            .get(&binding)
            .and_then(|entry| entry.wait.as_ref());
        assert_eq!(
            target.map(|target| target.session.as_str()),
            Some("launch_reviewer"),
            "the binding stays armed for the member's launch: {instances:#?}"
        );
        // The replacement's provider registers under the reserved launch and epoch.
        let mut register = fixture.command();
        register
            .args(["hooks", "feed", "--source", "claude"])
            .env(rimz::harness::launch::ENV_AGENT_NAME, "reviewer")
            .env(rimz::harness::launch::ENV_AGENT_ID, "launch_reviewer")
            .env(rimz::harness::launch::ENV_AGENT_EPOCH, "1")
            .env("RIMZ_AGENT_PID", fixture.env.agent_owner_pid().to_string())
            .env("ZELLIJ_PANE_ID", "9999")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let payload = json!({
            "hook_event_name": "SessionStart",
            "session_id": "reviewer-fresh",
            "cwd": fixture.env.project_root,
            "worktree_branch": "feature-team",
        });
        success(
            fixture
                .env
                .spawn_payload(register, &payload.to_string())
                .wait_with_output()
                .unwrap(),
        );
        fixture.env.drain_hooks();
        let mut list = fixture.command();
        as_reviewer(list.args(["watch", "list"]));
        let listed = success(list.output().unwrap());
        assert!(
            listed.contains("also woken by deploy.done (team forge#feature-team)"),
            "{listed}"
        );
        let messages = fixture.env.store().list_messages().unwrap();
        let prompts = messages
            .iter()
            .filter(|message| message.launch_id.as_deref() == Some("launch_reviewer"))
            .map(|message| message.sender.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            (owner, prompts),
            (
                owner,
                if owner {
                    vec![MessageSender::Harness {
                        notice: HarnessNotice::Stage,
                    }]
                } else {
                    Vec::new()
                }
            ),
            "the owner takes its stage notice alone, a non-owner nothing: {messages:#?}"
        );
    }
}

/// A resumed exec wrapper, killed and reaped when the test ends, pass or fail.
struct Wrapper(std::process::Child);

impl Drop for Wrapper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Where `text` was first pasted in the mux trace, which logs paste bytes as decimals.
fn trace_position(trace: &str, text: &str) -> Option<usize> {
    let bytes = text
        .bytes()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join("\t");
    trace.find(&bytes)
}

#[test]
fn resumed_lazy_member_gets_its_stage_from_the_wrapper_without_a_prompt() {
    let fixture = Fixture::new();
    fixture.env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(&fixture.env);
    let session = fixture.ended("codex", "coder");
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.live_panes_running("codex", &["terminal_3"]);
    let _wrapper = fixture.resume("codex", "coder", &session);
    let stages = fixture.stage_records();
    assert_eq!(stages.len(), 1, "{stages:#?}");
    let stage = stages[0].clone();
    assert_eq!(stage.agent_id, session);
    assert!(
        stage
            .text
            .contains("The team resumed at stage Build, which is yours."),
        "{}",
        stage.text
    );
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
    fixture.sweep_until(&stage.message_id, MessageStatus::Sent);
    let trace = std::fs::read_to_string(&fixture.trace).unwrap();
    assert!(
        trace_position(&trace, "Type: STAGE").is_some(),
        "no STAGE in mux writes: {trace}"
    );
    let envelope = format!("Type: STAGE\nFrom: @rimz\nContent:\n{}", stage.text);
    fixture.feed_from(
        "codex",
        "coder",
        session.as_str(),
        "UserPromptSubmit",
        Some("terminal_3"),
        None,
        &envelope,
    );
    let delivered = fixture.stage_records();
    assert_eq!(delivered.len(), 1, "{delivered:#?}");
    assert_eq!(delivered[0].status, MessageStatus::Delivered);
    let entries = rimz::transcript::read_all(fixture.env.store().paths()).unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.message_id.as_ref() == Some(&stage.message_id))
        .expect("stage transcript entry");
    assert_eq!(entry.from.as_deref(), Some("@rimz"));
    fixture.feed_from(
        "codex",
        "coder",
        session.as_str(),
        "SessionStart",
        Some("terminal_3"),
        None,
        "",
    );
    assert_eq!(
        fixture.stage_records().len(),
        1,
        "registration re-woke again"
    );
    assert_eq!(fixture.signals().len(), 1, "{:#?}", fixture.signals());
}

#[test]
fn resumed_claude_member_gets_one_stage_held_until_registration() {
    let fixture = Fixture::new();
    let session = fixture.ended("claude", "coder");
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.live_panes(&["terminal_3"]);
    let _wrapper = fixture.resume("claude", "coder", &session);
    let stages = fixture.stage_records();
    assert_eq!(stages.len(), 1, "{stages:#?}");
    let id = stages[0].message_id.clone();
    success(
        fixture
            .command()
            .args(["message", "sweep"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        fixture.stage_records()[0].status,
        MessageStatus::Queued,
        "a resumed Claude holds its notice until it registers"
    );
    fixture.feed_from(
        "claude",
        "coder",
        session.as_str(),
        "SessionStart",
        Some("terminal_3"),
        None,
        "",
    );
    fixture.sweep_until(&id, MessageStatus::Sent);
    assert_eq!(
        fixture.stage_records().len(),
        1,
        "registration re-woke again"
    );
    assert_eq!(fixture.signals().len(), 1, "{:#?}", fixture.signals());
    assert_eq!(std::fs::read_to_string(fixture.board()).unwrap(), BOARD);
}

#[test]
fn resume_skips_a_stage_delivered_after_its_attempt_began() {
    let fixture = Fixture::new();
    let session = fixture.ended("claude", "coder");
    std::fs::write(fixture.board(), BOARD).unwrap();
    fixture.live_panes(&["terminal_3"]);
    let worktree = fixture.env.project_root.canonicalize().unwrap();
    let board_lock = rimz::disk::lock::WorkspaceLock::acquire(
        &fixture.env.runtime_paths().board_lock(&worktree),
    )
    .unwrap();
    let _wrapper = fixture.spawn_resume("claude", "coder", &session);
    // Past its stamp, the wrapper's re-wake waits on the board lock. A provider that registered
    // early takes its notice in this gap; any Stage notice delivered here stands in for it.
    fixture.wait_for(|events| {
        events.iter().any(|event| {
            matches!(event.kind(), EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("rimz.agent-resumed"))
        })
    });
    let kind = AgentKind::new_unchecked("claude");
    let notice = rimz::store::message::MessageRecord::new_for_card(
        fixture.env.workspace_id.clone(),
        kind.clone(),
        session.clone(),
        Some("coder".to_owned()),
        "stage".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Stage,
    })
    .with_pane_id(PaneId::from_parts(MuxName::Zellij, "terminal_3"));
    let store = fixture.env.store();
    let session_name = fixture
        .env
        .resolve_workspace(&fixture.env.project_root)
        .session_name;
    store.queue_message(&notice, &session_name).unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&notice), &session_name)
        .unwrap();
    store
        .confirm_delivered_for_card(
            &kind,
            &session,
            None,
            rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
            &session_name,
        )
        .unwrap();
    drop(board_lock);
    let log = fixture.wrapper_log_until("resume: ");
    assert!(log.contains("resume: no team stage to re-wake"), "{log}");
    let stages = fixture.stage_records();
    assert_eq!(stages.len(), 1, "{stages:#?}");
    assert_eq!(stages[0].status, MessageStatus::Delivered);
    assert!(fixture.signals().is_empty(), "{:#?}", fixture.signals());
}

/// A resumed member is owed one wake: the owner of the open stage its notice, the leader one
/// continue while no stage is open, and nobody anything at `Done` or on another role's stage.
/// `--no-continue` takes the leader's continue away, and so does a `rimz teams resume` PROMPT
/// queued for it, so the PROMPT is its one prompt. Other mail queued for the leader, due now or
/// later, leaves its continue queued beside it. A Codex leader takes its continue on its resume
/// command line instead, in flight, and nothing is left queued.
#[test]
fn a_resumed_member_is_owed_its_stage_the_leaders_continue_or_nothing() {
    let stage = || MessageSender::Harness {
        notice: HarnessNotice::Stage,
    };
    let no_stage = "# Work\n\n## Progress log\n";
    let review = BOARD.replace("Stage: Build (@coder)", "Stage: Review (@reviewer)");
    let done = BOARD.replace("Stage: Build (@coder)", "Stage: Done");
    #[derive(Clone, Copy)]
    enum Queued {
        Nothing,
        ReturnPrompt,
        Mail,
        Scheduled,
    }
    let cases = [
        (no_stage, "coder", false, Queued::Nothing),
        (no_stage, "reviewer", false, Queued::Nothing),
        (&review, "coder", false, Queued::Nothing),
        (&review, "reviewer", false, Queued::Nothing),
        (&done, "coder", false, Queued::Nothing),
        (no_stage, "coder", true, Queued::Nothing),
        (no_stage, "coder", false, Queued::ReturnPrompt),
        (no_stage, "coder", false, Queued::Mail),
        (no_stage, "coder", false, Queued::Scheduled),
    ];
    let mut woken = Vec::new();
    for (board, role, no_continue, queued) in cases {
        let fixture = Fixture::new();
        std::fs::write(fixture.board(), board).unwrap();
        let session = fixture.ended("claude", role);
        if let Queued::ReturnPrompt = queued {
            fixture.return_prompt("claude", &session, &[role]);
        }
        if let Queued::Mail | Queued::Scheduled = queued {
            let mut prompt = rimz::store::message::MessageRecord::new_for_card(
                fixture.env.workspace_id.clone(),
                AgentKind::new_unchecked("claude"),
                session.clone(),
                Some(role.to_owned()),
                "say hi".to_owned(),
                DeliveryGate::Done,
            )
            .with_sender(MessageSender::Human);
            if let Queued::Scheduled = queued {
                prompt.not_before = Some(jiff::Timestamp::now() + Duration::from_secs(7200));
            }
            let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
            fixture
                .env
                .store()
                .queue_message(&prompt, &workspace.session_name)
                .unwrap();
        }
        let _wrapper = fixture.spawn_resume_with("claude", role, &session, &[], no_continue);
        fixture.wrapper_log_until("resume: wake settled");
        let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
        woken.push(
            live.iter()
                .chain(&history)
                .map(|message| (message.agent_name.clone(), message.sender.clone()))
                .collect::<Vec<_>>(),
        );
    }
    let name = |role: &str| Some(role.to_owned());
    assert_eq!(
        woken,
        [
            vec![(name("coder"), MessageSender::System)],
            Vec::new(),
            Vec::new(),
            vec![(name("reviewer"), stage())],
            Vec::new(),
            Vec::new(),
            vec![(name("coder"), MessageSender::Human)],
            vec![
                (name("coder"), MessageSender::Human),
                (name("coder"), MessageSender::System)
            ],
            vec![
                (name("coder"), MessageSender::Human),
                (name("coder"), MessageSender::System)
            ],
        ]
    );

    let fixture = Fixture::new();
    std::fs::write(fixture.board(), no_stage).unwrap();
    fixture.env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(&fixture.env);
    let session = fixture.ended("codex", "coder");
    let _wrapper = fixture.spawn_resume("codex", "coder", &session);
    let argv = fixture.provider_argv("codex");
    assert_eq!(argv[argv.len() - 2..], ["--", "continue"], "{argv:?}");
    let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
    let records = live
        .iter()
        .chain(&history)
        .map(|message| {
            (
                message.agent_name.clone(),
                message.sender.clone(),
                message.status,
                message.on_argv,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        records,
        [(
            name("coder"),
            MessageSender::System,
            MessageStatus::Sent,
            true
        )]
    );
}

/// A team with no roles is led by the cell its `leader` names, the seat a `rimz teams resume`
/// PROMPT is addressed to: resumed while no stage is open, the member whose launch ordinal is that
/// cell's place in the layout takes the continue and the other member nothing.
#[test]
fn a_roleless_teams_named_leader_takes_the_resume_continue() {
    let mut woken = Vec::new();
    for (name, kind, ordinal) in [("lead", "claude", 0), ("other", "codex", 1)] {
        let fixture = Fixture::new();
        fixture.env.install_agent_hooks("codex");
        crate::common::trust_codex_hooks(&fixture.env);
        let session = fixture.ended_seat(
            "peer",
            kind,
            name,
            None,
            None,
            Some(ordinal),
            "feature-team",
            &fixture.env.project_root,
        );
        let _wrapper = fixture.spawn_resume_seat("peer", kind, None, None, &session, &[], false);
        fixture.wrapper_log_until("resume: wake settled");
        let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
        woken.push(
            live.iter()
                .chain(&history)
                .map(|message| (message.agent_name.clone(), message.sender.clone()))
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        woken,
        [
            vec![(Some("lead".to_owned()), MessageSender::System)],
            Vec::new()
        ]
    );
}

/// A leader's first launch is no return: its registration queues no continue while the board
/// has no open stage.
#[test]
fn a_leaders_first_launch_queues_no_continue() {
    let fixture = Fixture::new();
    std::fs::write(fixture.board(), "# Work\n\n## Progress log\n").unwrap();
    fixture.seed("coder", None);
    fixture.hook("coder", "SessionStart", None);
    let messages = fixture.env.store().list_messages().unwrap();
    assert!(messages.is_empty(), "{messages:#?}");
}

/// A `rimz teams resume` PROMPT to a leader that owns the open stage is its one prompt: its
/// return queues no Stage notice to batch with it.
#[test]
fn resumed_lazy_leader_gets_its_resume_prompt_alone() {
    let fixture = Fixture::new();
    fixture.env.install_agent_hooks("codex");
    crate::common::trust_codex_hooks(&fixture.env);
    let session = fixture.ended("codex", "coder");
    std::fs::write(fixture.board(), BOARD).unwrap();
    // The cohort resume queues the positional prompt to the leader before placing its pane.
    let prompt = fixture.return_prompt("codex", &session, &["coder"]);
    fixture.live_panes_running("codex", &["terminal_3"]);
    // A lazy leader sends no registration, so the provider-start hold ends with its window and
    // the host sweep, played here, types the prompt.
    let window = ("RIMZ_MESSAGE_DELIVERY_WINDOW_MS", Path::new("500"));
    let _wrapper = fixture.spawn_resume_with_env("codex", "coder", &session, &[window]);
    fixture.wrapper_log_until("resume: wake settled");
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = || {
        let live = fixture.env.store().list_messages().unwrap();
        live.into_iter()
            .find(|message| message.message_id == prompt.message_id)
            .map(|message| message.status)
    };
    while status() == Some(MessageStatus::Queued) {
        assert!(Instant::now() < deadline, "the held prompt was never typed");
        success(
            fixture
                .command()
                .env(window.0, window.1)
                .args(["message", "sweep"])
                .output()
                .unwrap(),
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    wait_for_text_then_key(&fixture.trace, "say hi", "9");
    fixture.feed_from(
        "codex",
        "coder",
        session.as_str(),
        "SessionStart",
        Some("terminal_3"),
        None,
        "",
    );
    let (live, history) = fixture.env.store().list_messages_and_history().unwrap();
    let messages = live
        .iter()
        .chain(&history)
        .map(|message| (message.message_id.clone(), message.status))
        .collect::<Vec<_>>();
    assert_eq!(messages, [(prompt.message_id, MessageStatus::Sent)]);
    let trace = std::fs::read_to_string(&fixture.trace).unwrap();
    assert!(
        trace_position(&trace, "Type: STAGE").is_none(),
        "a STAGE reached the pane: {trace}"
    );
}

/// A `rimz teams resume` PROMPT stands in for the stage re-wake of each member its return brings
/// back, from the wrapper and from registration alike, while it is on its way to the leader or
/// delivered on this return. A PROMPT delivered before an earlier return, or one withdrawn before
/// delivery, leaves the owner woken.
#[test]
fn a_team_resume_prompt_stands_in_for_its_returns_stage_wake() {
    #[derive(Clone, Copy, Debug)]
    enum Prompt {
        Queued,
        DeliveredBefore,
        Canceled,
    }
    let review = BOARD.replace("Stage: Build (@coder)", "Stage: Review (@reviewer)");
    let no_stage = "# Work\n\n## Progress log\n";
    let cases = [
        (review.as_str(), "reviewer", Prompt::Queued),
        (review.as_str(), "reviewer", Prompt::DeliveredBefore),
        (review.as_str(), "reviewer", Prompt::Canceled),
        (no_stage, "coder", Prompt::Queued),
    ];
    let mut woken = Vec::new();
    for (board, role, state) in cases {
        let fixture = Fixture::new();
        std::fs::write(fixture.board(), board).unwrap();
        let leader = fixture.ended("claude", "coder");
        let session = if role == "coder" {
            leader.clone()
        } else {
            fixture.ended("claude", role)
        };
        let prompt = fixture.return_prompt("claude", &leader, &["coder", role]);
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        match state {
            Prompt::Queued => {}
            Prompt::DeliveredBefore => {
                store
                    .record_sent_batch(std::slice::from_ref(&prompt), &workspace.session_name)
                    .unwrap();
                store
                    .confirm_delivered_for_card(
                        &prompt.kind,
                        &prompt.agent_id,
                        Some("coder"),
                        rimz::store::writer::DeliveryAck::TurnStarted { prompt: None },
                        &workspace.session_name,
                    )
                    .unwrap();
                assert_eq!(
                    fixture.message_status(&prompt.message_id),
                    MessageStatus::Delivered
                );
            }
            Prompt::Canceled => {
                assert!(
                    store
                        .cancel_message(&prompt.message_id, &workspace.session_name, "test")
                        .unwrap()
                );
            }
        }
        let _wrapper = fixture.spawn_resume("claude", role, &session);
        fixture.wrapper_log_until("resume: wake settled");
        fixture.feed_from(
            "claude",
            role,
            session.as_str(),
            "SessionStart",
            None,
            None,
            "",
        );
        let (live, history) = store.list_messages_and_history().unwrap();
        woken.push(
            live.iter()
                .chain(&history)
                .filter(|message| message.message_id != prompt.message_id)
                .map(|message| (message.agent_name.clone(), message.sender.clone()))
                .collect::<Vec<_>>(),
        );
    }
    let stage = vec![(
        Some("reviewer".to_owned()),
        MessageSender::Harness {
            notice: HarnessNotice::Stage,
        },
    )];
    assert_eq!(
        woken,
        [Vec::new(), stage.clone(), stage, Vec::new()],
        "{cases:?}"
    );
}

/// A member that comes back fresh on a `rimz teams resume` takes the PROMPT as its stage wake
/// too: its registration queues no Stage notice while the PROMPT is on its way.
#[test]
fn a_fresh_owner_registering_under_a_team_resume_prompt_is_not_woken() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.board(),
        BOARD.replace("Stage: Build (@coder)", "Stage: Review (@reviewer)"),
    )
    .unwrap();
    let leader = fixture.ended("claude", "coder");
    fixture.seed("reviewer", None);
    let prompt = fixture.return_prompt("claude", &leader, &["coder", "reviewer"]);
    fixture.hook("reviewer", "SessionStart", None);
    let messages = fixture.env.store().list_messages().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| &message.message_id)
            .collect::<Vec<_>>(),
        [&prompt.message_id],
        "{messages:#?}"
    );
}

#[test]
fn agent_launched_team_death_reports_once_and_respects_a_racing_done() {
    use rimz::harness::run;
    use rimz::store::run::RunStatus;

    for done in [false, true] {
        let fixture = Fixture::new();
        fixture.seed_launched("boss", None, None);
        fixture.seed_launched("coder", Some("coder"), Some("boss"));
        fixture.seed_launched("reviewer", Some("reviewer"), Some("boss"));
        std::fs::write(fixture.board(), BOARD).unwrap();
        let store = fixture.env.store();
        let leader = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.name.as_deref() == Some("coder"))
            .unwrap();
        let record = run::create_peer_prompt(
            store.paths(),
            &leader,
            None,
            rimz::agents::registry::definition_by_kind("claude").unwrap(),
            "Ship the feature.",
            &fixture.env.project_root,
            rimz::store::run::ReportTo::Launcher,
        )
        .unwrap()
        .unwrap();
        run::record_assistant_message(
            store.paths(),
            &record.run_id,
            "claude",
            &leader.agent_id,
            "Last answer.".into(),
        )
        .unwrap();
        fixture.hook("coder", "SessionEnd", None);
        fixture.hook("reviewer", "SessionEnd", None);
        if done {
            std::fs::write(fixture.board(), "# Work\nStage: Done\n").unwrap();
        }
        let settle = || {
            success(fixture.command().args(["agents", "subagent-digest", "--request",
                &json!({"workspace_id": fixture.env.workspace_id, "parent_agent_id": "launch_boss"}).to_string()])
                .output().unwrap());
        };
        settle();
        let settled = run::load(store.paths(), &record.run_id).unwrap();
        assert_eq!(
            settled.status,
            if done {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            }
        );
        assert_eq!(
            settled.failure_tail.as_deref(),
            if done {
                None
            } else {
                Some("cohort ended before Done")
            }
        );
        let id = settled.report_message_id.unwrap();
        let reports = || {
            store
                .list_messages()
                .unwrap()
                .into_iter()
                .filter(|message| {
                    message.sender
                        == MessageSender::Harness {
                            notice: HarnessNotice::TeamReport,
                        }
                })
                .collect::<Vec<_>>()
        };
        let messages = reports();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_id, id);
        assert_eq!(messages[0].agent_id.as_str(), "boss");
        assert_eq!(messages[0].gate, DeliveryGate::Done);
        let header = if done {
            "reached Done"
        } else {
            "ended before Done at stage Build"
        };
        assert!(
            messages[0].text.starts_with(&format!(
                "Team forge#feature-team {header}; its leader reports:\n"
            )),
            "{}",
            messages[0].text
        );
        if !done {
            assert!(messages[0].text.contains("failed in "));
            assert!(messages[0].text.contains("cohort ended before Done"));
        }
        let response = rimz::harness::run::response_path(store.paths(), &record).unwrap();
        assert_eq!(
            std::fs::read_to_string(&response).unwrap(),
            "Last answer.\n"
        );
        assert!(messages[0].text.contains(&response.display().to_string()));
        settle();
        assert_eq!(reports().len(), 1);
        assert!(
            run::open_team_run_for(
                store.paths(),
                &"forge#feature-team"
                    .parse::<rimz::ids::TeamInstanceId>()
                    .unwrap()
            )
            .unwrap()
            .is_none()
        );
    }
}

#[test]
fn agent_launched_team_reports_its_leader_to_the_launcher_at_each_done() {
    let fixture = Fixture::new();
    fixture.seed_launched("boss", None, None);
    fixture.seed_launched("coder", Some("coder"), Some("boss"));
    fixture.seed_launched("reviewer", Some("reviewer"), Some("boss"));
    std::fs::write(fixture.board(), BOARD).unwrap();
    let store = fixture.env.store();
    let leader = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("coder"))
        .unwrap();
    let adapter = rimz::agents::registry::definition_by_kind("claude").unwrap();
    let run = rimz::harness::run::create_peer_prompt(
        store.paths(),
        &leader,
        None,
        adapter,
        "Ship the feature.",
        &fixture.env.project_root,
        rimz::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .expect("the prompted leader of an agent-launched team holds a team run");
    let answer = |text: &str| {
        let open = rimz::harness::run::open_team_run_for(
            store.paths(),
            &"forge#feature-team"
                .parse::<rimz::ids::TeamInstanceId>()
                .unwrap(),
        )
        .unwrap()
        .unwrap();
        rimz::harness::run::record_assistant_message(
            store.paths(),
            &open.run_id,
            "claude",
            &leader.agent_id,
            text.to_owned(),
        )
        .unwrap();
    };
    let team_reports = || {
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                message.sender
                    == MessageSender::Harness {
                        notice: HarnessNotice::TeamReport,
                    }
            })
            .collect::<Vec<_>>()
    };
    answer("Shipped: PR #1.");

    let review = success(fixture.flip("Review", None, Some("Ready for review.")));
    assert!(!review.contains("TEAM_REPORT"), "{review}");
    assert!(team_reports().is_empty(), "only Done reports");

    let done = success(fixture.flip("Done", None, Some("Finished.")));
    assert!(
        done.contains("report   TEAM_REPORT to @boss, at its next turn boundary"),
        "{done}"
    );
    let reports = team_reports();
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert!(
        report.text.ends_with(&format!(
            "Memory: {}",
            fixture.board().canonicalize().unwrap().display()
        )),
        "{}",
        report.text
    );
    assert_eq!(report.agent_id.as_str(), "boss");
    assert_eq!(report.gate, DeliveryGate::Done);
    let response = rimz::harness::run::response_path(store.paths(), &run).unwrap();
    assert_eq!(
        std::fs::read_to_string(&response).unwrap(),
        "Shipped: PR #1.\n"
    );
    assert!(
        report.text.starts_with(
            "Team forge#feature-team reached Done; its leader reports:\n- @coder: completed in "
        ),
        "{}",
        report.text
    );
    assert!(
        report.text.contains("task: \"Ship the feature.\""),
        "{}",
        report.text
    );
    assert!(
        report.text.contains(&response.display().to_string()),
        "{}",
        report.text
    );
    assert!(
        store
            .list_messages()
            .unwrap()
            .iter()
            .all(|message| !matches!(
                message.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::SubagentReport | HarnessNotice::AgentReport
                }
            )),
        "team seats stay out of the launcher's fleet report"
    );

    let reopened = success(fixture.flip("Review", None, Some("One more pass.")));
    assert!(
        reopened.contains("report   TEAM_REPORT again at the next Done"),
        "{reopened}"
    );
    answer("Fixed the review finding.");
    success(fixture.flip("Done", None, Some("Finished again.")));
    let reports = team_reports();
    assert_eq!(reports.len(), 2, "every Done reports");
    assert!(
        reports
            .iter()
            .any(|report| report.text != reports[0].text && report.agent_id.as_str() == "boss")
    );
}

#[test]
fn detached_team_follows_its_board_and_reports_to_nobody() {
    let fixture = Fixture::new();
    fixture.seed_launched("boss", None, None);
    fixture.seed_launched("coder", Some("coder"), Some("boss"));
    fixture.seed_launched("reviewer", Some("reviewer"), Some("boss"));
    std::fs::write(fixture.board(), BOARD).unwrap();
    let store = fixture.env.store();
    let leader = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents
        .into_iter()
        .find(|agent| agent.name.as_deref() == Some("coder"))
        .unwrap();
    let adapter = rimz::agents::registry::definition_by_kind("claude").unwrap();
    let run = rimz::harness::run::create_peer_prompt(
        store.paths(),
        &leader,
        None,
        adapter,
        "Ship the feature.",
        &fixture.env.project_root,
        rimz::store::run::ReportTo::Nobody,
    )
    .unwrap()
    .expect("a detached team still holds its team run");
    assert_eq!(run.report_to, rimz::store::run::ReportTo::Nobody);
    rimz::harness::run::record_assistant_message(
        store.paths(),
        &run.run_id,
        "claude",
        &leader.agent_id,
        "Shipped: PR #1.".to_owned(),
    )
    .unwrap();

    // Flips still message the seats; only the launcher's report is dropped.
    let team_reports = || {
        store
            .list_messages()
            .unwrap()
            .into_iter()
            .filter(|message| {
                message.agent_id.as_str() == "boss"
                    || message.sender
                        == MessageSender::Harness {
                            notice: HarnessNotice::TeamReport,
                        }
            })
            .collect::<Vec<_>>()
    };
    let detached = "report   none: the team was launched without --report; rimz teams wait forge#feature-team blocks on Done";
    let done = success(fixture.flip("Done", None, Some("Finished.")));
    assert!(done.contains(detached), "{done}");
    assert!(!done.contains("TEAM_REPORT"), "{done}");
    let settled = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(settled.status, rimz::store::run::RunStatus::Completed);
    assert_eq!(settled.report_message_id, None);
    assert_eq!(
        std::fs::read_to_string(rimz::harness::run::response_path(store.paths(), &run).unwrap())
            .unwrap(),
        "Shipped: PR #1.\n"
    );
    assert!(team_reports().is_empty(), "{:?}", team_reports());

    let reopened = success(fixture.flip("Review", None, Some("One more pass.")));
    assert!(reopened.contains(detached), "{reopened}");
    assert!(!reopened.contains("TEAM_REPORT"), "{reopened}");
    assert_eq!(
        rimz::harness::run::open_team_run_for(
            store.paths(),
            &"forge#feature-team"
                .parse::<rimz::ids::TeamInstanceId>()
                .unwrap()
        )
        .unwrap()
        .expect("the reopened stretch has its run")
        .report_to,
        rimz::store::run::ReportTo::Nobody
    );
    success(fixture.flip("Done", None, Some("Finished again.")));
    assert!(team_reports().is_empty(), "{:?}", team_reports());
}

#[cfg(target_os = "linux")]
#[test]
fn pid_namespaced_commit_resolves_caller_without_reaping_or_overwriting_host_snapshot() {
    let bwrap = match rimz::sandbox::preflight(rimz::config::Isolation::Scoped) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(err) => {
            crate::common::skip(&format!("bubblewrap unusable: {err}"));
            return;
        }
    };
    let probe = Command::new(&bwrap)
        .args([
            "--dev-bind",
            "/",
            "/",
            "--unshare-pid",
            "--proc",
            "/proc",
            "--",
            "true",
        ])
        .output()
        .expect("probe bubblewrap PID namespace");
    if !probe.status.success() {
        crate::common::skip(&format!(
            "bubblewrap PID namespace unusable: {}",
            String::from_utf8_lossy(&probe.stderr).trim()
        ));
        return;
    }

    let fixture = Fixture::new();
    let store = fixture.env.store();
    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    std::fs::write(fixture.board(), BOARD).unwrap();

    // Seed two unrostered launch-keyed host agents on distinct live host PIDs:
    // - `coder` owns this test process's live host PID with a namespace-tagged token.
    // - `bystander` owns a live host child PID with a legacy bare `<ticks>` token.
    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let bystander_child = Guard(
        Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn bystander host process"),
    );
    let tagged_owner = rimz::store::runtime::current_process_owner(
        rimz::pane::RuntimeOwnerKind::Agent,
        "launch_coder",
    );
    let bystander_pid = bystander_child.0.id();
    let bystander_bare_start = rimz::proc::process_start_token(bystander_pid)
        .and_then(|token| token.rsplit(':').next().map(ToOwned::to_owned));
    let bare_owner = rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        "launch_bystander",
        bystander_pid,
        bystander_bare_start,
    );
    for (kind, name, team, role, owner) in [
        (
            "claude",
            "coder",
            Some("forge".to_owned()),
            Some("coder".to_owned()),
            tagged_owner,
        ),
        ("codex", "bystander", None, None, bare_owner),
    ] {
        let launch_id = AgentSessionId::from(format!("launch_{name}"));
        let launched = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked(kind),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: launch_id.clone(),
                launch_id: Some(launch_id.clone()),
                agent_name: name.to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    team,
                    role,
                    lane: Some(crate::common::wait::stamped_lane(
                        &fixture.env,
                        &fixture.env.project_root,
                        "feature-team",
                    )),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: Some(owner),
                worktree_path: Some(fixture.env.project_root.display().to_string()),
                worktree_branch: Some("feature-team".to_owned()),
                prompt: None,
                description: None,
            },
        );
        store.append_event(&launched).expect("seed host launch");
    }

    // Stamp the host room binary (and host_pid_ns) on the host, ensuring latest.json is published
    // with both unrostered agents and dead-reap.stamp is clear so the reap debounce window is open.
    store
        .record_room_bin(&workspace, fixture.env.rimz_bin(), "host-build".to_owned())
        .expect("record room bin");
    assert!(!store.paths().live_roster.exists());
    let latest_path = store.paths().latest_snapshot().expect("latest path");
    let before_latest = std::fs::read(&latest_path).expect("host latest.json");
    let before_snapshot: rimz::store::snapshot::SidebarSnapshot =
        serde_json::from_slice(&before_latest).expect("parse host snapshot");
    let before_ids: Vec<&str> = before_snapshot
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert!(
        before_ids.contains(&"launch_coder") && before_ids.contains(&"launch_bystander"),
        "both host agents must be in host latest.json before private-ns command: {before_ids:?}"
    );
    let dead_reap_stamp = store.paths().cache_dir.join("dead-reap.stamp");
    let _ = std::fs::remove_file(&dead_reap_stamp);

    let run_in_private_pid_ns = |args: &[&str]| {
        let mut cmd = Command::new(&bwrap);
        cmd.current_dir(&fixture.env.project_root)
            .scrub_session_env()
            .env("HOME", &fixture.env.home_root)
            .env("RIMZ_HOME", fixture.env.rimz_home())
            .env("XDG_RUNTIME_DIR", &fixture.env.runtime_root)
            .env(
                "RIMZ_ZELLIJ_BIN",
                crate::common::cargo_bin("zellij-trace", env!("CARGO_BIN_EXE_zellij-trace")),
            )
            .env("RIMZ_TEST_ZELLIJ_LOG", &fixture.trace)
            .env("RIMZ_TEST_PANE_LIST", &fixture.panes)
            .env("RIMZ_MESSAGE_SETTLE_MS", "0")
            .env(
                rimz::workspace::ENV_WORKTREE_PATH,
                &fixture.env.project_root,
            )
            .env(rimz::workspace::ENV_CHANNEL, "feature-team")
            .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
            .env(rimz::harness::launch::ENV_AGENT_ID, "launch_coder")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--unshare-pid",
                "--proc",
                "/proc",
                "--",
            ])
            .arg(fixture.env.rimz_bin())
            .args(["--mux", "zellij"])
            .args(args);
        cmd.output().expect("run rimz inside private PID namespace")
    };

    // 1. `teams record` resolves the tagged calling agent's launch identity inside `--unshare-pid`.
    let record_out = success(run_in_private_pid_ns(&[
        "teams",
        "record",
        "Decisions",
        "keep host agents live",
    ]));
    assert!(
        record_out.contains("recorded Decisions @coder"),
        "teams record must resolve caller launch identity inside private PID ns: {record_out}"
    );

    // 2. `teams flip` resolves the caller and commits a durable Signal event through Store::commit.
    let flip_out = success(run_in_private_pid_ns(&[
        "teams",
        "flip",
        "Review",
        "--team",
        "forge",
        "handoff from private ns",
    ]));
    assert!(
        flip_out.contains("Flipped Build -> Review by @coder"),
        "{flip_out}"
    );

    // Durable Signal event landed in the store without any ReapedDead event.
    assert!(
        !fixture.signals().is_empty(),
        "durable team.stage Signal event must be appended"
    );
    let events = store.read_events().expect("read store events");
    assert!(
        !events.iter().any(|event| {
            matches!(
                event.kind(),
                EventKind::AgentLifecycle(payload)
                    if payload.event_name.as_deref() == Some("ReapedDead")
            )
        }),
        "private-ns commit must never reap live unrostered host agents"
    );
    assert!(
        !dead_reap_stamp.exists(),
        "private-ns commit must not claim dead-reap.stamp"
    );
    assert_eq!(
        std::fs::read(&latest_path).expect("read latest.json after private-ns commit"),
        before_latest,
        "private-ns commit must not overwrite snapshots/latest.json or expel host agents"
    );
}

#[test]
fn home_cohort_flips_and_resolves_leader_on_home_team_when_repo_shadows_name() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.env.project_root.join(".rimz/teams")).unwrap();
    std::fs::write(
        fixture.env.project_root.join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: reviewer\nstages: [Ship, Audit]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Ship]\n  - role: reviewer\n    profile: worker\n    owns: [Audit]\n---\nRepo forge.\n",
    )
    .unwrap();
    success(
        fixture
            .env
            .rimz()
            .args(["trust", "grant"])
            .output()
            .unwrap(),
    );

    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    let store = fixture.env.store();
    fixture.register(&fixture.env.project_root);
    for (role, pane) in [("coder", "terminal_1"), ("reviewer", "terminal_2")] {
        let launched = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("launch_{role}")),
                launch_id: Some(AgentSessionId::from(format!("launch_{role}"))),
                agent_name: role.to_owned(),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    team: Some("forge".to_owned()),
                    role: Some(role.to_owned()),
                    profile: Some(format!("forge.{role}")),
                    lane: Some(crate::common::wait::stamped_lane(
                        &fixture.env,
                        &fixture.env.project_root,
                        "feature-team",
                    )),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(fixture.env.project_root.display().to_string()),
                worktree_branch: Some("feature-team".to_owned()),
                prompt: None,
                description: None,
            },
        );
        store.append_event(&launched).unwrap();
        fixture.hook(role, "SessionStart", Some(pane));
        fixture.hook(role, "UserPromptSubmit", Some(pane));
    }
    fixture.live_panes(&["terminal_1", "terminal_2"]);
    let board = fixture.board();
    std::fs::write(&board, BOARD).unwrap();

    let flip = fixture
        .command()
        .args([
            "teams",
            "flip",
            "Review",
            "--team",
            "forge",
            "home stage handoff",
        ])
        .output()
        .expect("run teams flip");
    let stdout = String::from_utf8_lossy(&flip.stdout);
    let stderr = String::from_utf8_lossy(&flip.stderr);
    assert!(
        flip.status.success(),
        "home cohort must flip using home stages, got status {:?}\nstdout: {stdout}\nstderr: {stderr}",
        flip.status
    );
    assert!(
        stdout.contains("Flipped Build -> Review"),
        "expected home stage transition in stdout: {stdout}"
    );

    let show = fixture
        .command()
        .args(["agents", "show", "@leader#feature-team", "--json"])
        .output()
        .expect("run agents show @leader");
    let show_stdout = String::from_utf8_lossy(&show.stdout);
    let show_stderr = String::from_utf8_lossy(&show.stderr);
    assert!(
        show.status.success(),
        "@leader must resolve against home cohort leader, got {:?}\nstdout: {show_stdout}\nstderr: {show_stderr}",
        show.status
    );
    let shown: serde_json::Value = serde_json::from_str(&show_stdout).expect("parse show json");
    assert_eq!(
        shown["agent"]["role"].as_str(),
        Some("coder"),
        "home cohort @leader must resolve to home leader `coder`, not repo leader `reviewer`: {shown}"
    );
}

#[test]
fn cohort_flip_and_leader_respect_cohort_tier_when_repo_team_is_held_or_removed() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.env.project_root.join(".rimz/teams")).unwrap();
    std::fs::write(
        fixture.env.project_root.join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: reviewer\nstages: [Ship, Audit]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Ship]\n  - role: reviewer\n    profile: worker\n    owns: [Audit]\n---\nRepo forge.\n",
    )
    .unwrap();

    let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
    let store = fixture.env.store();
    fixture.register(&fixture.env.project_root);
    for (role, pane) in [("coder", "terminal_1"), ("reviewer", "terminal_2")] {
        let launched = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("launch_home_{role}")),
                launch_id: Some(AgentSessionId::from(format!("launch_home_{role}"))),
                agent_name: format!("home-{role}"),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    team: Some("forge".to_owned()),
                    role: Some(role.to_owned()),
                    profile: Some(format!("forge.{role}")),
                    lane: Some(crate::common::wait::stamped_lane(
                        &fixture.env,
                        &fixture.env.project_root,
                        "feature-team",
                    )),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(fixture.env.project_root.display().to_string()),
                worktree_branch: Some("feature-team".to_owned()),
                prompt: None,
                description: None,
            },
        );
        store.append_event(&launched).unwrap();
        fixture.hook(&format!("home-{role}"), "SessionStart", Some(pane));
        fixture.hook(&format!("home-{role}"), "UserPromptSubmit", Some(pane));
    }
    fixture.live_panes(&["terminal_1", "terminal_2"]);
    let board = fixture.board();
    std::fs::write(&board, BOARD).unwrap();

    let flip = fixture
        .command()
        .args([
            "teams",
            "flip",
            "Review",
            "--team",
            "forge",
            "home stage handoff while repo team is held",
        ])
        .output()
        .expect("run teams flip");
    let stdout = String::from_utf8_lossy(&flip.stdout);
    let stderr = String::from_utf8_lossy(&flip.stderr);
    assert!(
        flip.status.success(),
        "home cohort must flip while repo namesake is held, got {:?}\nstdout: {stdout}\nstderr: {stderr}",
        flip.status
    );
    assert!(
        stdout.contains("Flipped Build -> Review"),
        "expected home stage transition in stdout: {stdout}"
    );

    let show = fixture
        .command()
        .args(["agents", "show", "@leader#feature-team", "--json"])
        .output()
        .expect("run agents show @leader");
    let show_stdout = String::from_utf8_lossy(&show.stdout);
    let show_stderr = String::from_utf8_lossy(&show.stderr);
    assert!(
        show.status.success(),
        "@leader must resolve for home cohort while repo team is held, got {:?}\nstdout: {show_stdout}\nstderr: {show_stderr}",
        show.status
    );
    let shown: serde_json::Value = serde_json::from_str(&show_stdout).expect("parse show json");
    assert_eq!(shown["agent"]["role"].as_str(), Some("coder"), "{shown}");

    let repo_fixture = Fixture::new();
    std::fs::create_dir_all(repo_fixture.env.project_root.join(".rimz/teams")).unwrap();
    std::fs::write(
        repo_fixture.env.project_root.join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: reviewer\nstages: [Ship, Audit]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Ship]\n  - role: reviewer\n    profile: worker\n    owns: [Audit]\n---\nRepo forge.\n",
    )
    .unwrap();
    let repo_workspace = repo_fixture
        .env
        .resolve_workspace(&repo_fixture.env.project_root);
    let repo_store = repo_fixture.env.store();
    repo_fixture.register(&repo_fixture.env.project_root);
    for (role, pane) in [("coder", "terminal_1"), ("reviewer", "terminal_2")] {
        let launched = EventEnvelope::agent_launched(
            repo_workspace.workspace_id.clone(),
            &repo_workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(format!("launch_repo_{role}")),
                launch_id: Some(AgentSessionId::from(format!("launch_repo_{role}"))),
                agent_name: format!("repo-{role}"),
                agent_name_explicit: true,
                launch: rimz::agents::LaunchParams {
                    team: Some("forge".to_owned()),
                    role: Some(role.to_owned()),
                    profile: Some(format!("~forge.{role}")),
                    lane: Some(crate::common::wait::stamped_lane(
                        &repo_fixture.env,
                        &repo_fixture.env.project_root,
                        "feature-team",
                    )),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(repo_fixture.env.project_root.display().to_string()),
                worktree_branch: Some("feature-team".to_owned()),
                prompt: None,
                description: None,
            },
        );
        repo_store.append_event(&launched).unwrap();
        repo_fixture.hook(&format!("repo-{role}"), "SessionStart", Some(pane));
        repo_fixture.hook(&format!("repo-{role}"), "UserPromptSubmit", Some(pane));
    }
    repo_fixture.live_panes(&["terminal_1", "terminal_2"]);
    std::fs::write(repo_fixture.board(), BOARD).unwrap();

    let held_flip = repo_fixture
        .command()
        .args([
            "teams",
            "flip",
            "Review",
            "--team",
            "forge",
            "repo cohort flip while held",
        ])
        .output()
        .expect("run teams flip while held");
    let held_stderr = String::from_utf8_lossy(&held_flip.stderr);
    assert!(
        !held_flip.status.success(),
        "repo cohort must refuse flip while its repo team is held; stdout: {}",
        String::from_utf8_lossy(&held_flip.stdout)
    );
    assert!(
        held_stderr.contains("untrusted") && held_stderr.contains("rimz trust"),
        "expected trust refusal for held repo cohort flip, got stderr: {held_stderr}"
    );

    std::fs::remove_file(repo_fixture.env.project_root.join(".rimz/teams/forge.md")).unwrap();
    let gone_flip = repo_fixture
        .command()
        .args([
            "teams",
            "flip",
            "Review",
            "--team",
            "forge",
            "repo cohort flip after deletion",
        ])
        .output()
        .expect("run teams flip after deletion");
    let gone_stderr = String::from_utf8_lossy(&gone_flip.stderr);
    assert!(
        !gone_flip.status.success(),
        "repo cohort must refuse flip after its repo team is deleted instead of binding home forge; stdout: {}",
        String::from_utf8_lossy(&gone_flip.stdout)
    );
    assert!(
        gone_stderr.contains("repository team `forge`"),
        "expected missing repository team refusal, got stderr: {gone_stderr}"
    );
}
