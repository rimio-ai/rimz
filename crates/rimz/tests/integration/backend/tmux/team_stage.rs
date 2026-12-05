//! Stage notices consumed by a registered provider shim on a private tmux server.

use super::support::*;
use rimz::agents::LaunchParams;
use rimz::ids::AgentSessionId;
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
use rimz::store::message::{DeliveryGate, HarnessNotice, MessageSender, MessageStatus};
use std::process::Stdio;

#[test]
fn flip_and_registration_rewake_reach_receiver_after_done() {
    require_tmux!();
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    let config = env.rimz_home().join("config.toml");
    std::fs::create_dir_all(config.parent().expect("config parent")).unwrap();
    std::fs::write(config, "[agents]\nisolation = \"host\"\n").unwrap();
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
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build, Review]\nroles:\n  - {role: coder, profile: worker, owns: [Build]}\n  - {role: reviewer, profile: worker, owns: [Review]}",
        "Complete the work.",
    );
    let received = env.home_root.join("received");
    let ready = env.home_root.join("receiver-pid");
    let shim = env.home_root.join("claude");
    std::fs::write(
        &shim,
        r#"#!/bin/bash
set -eu
stty -echo
: > "$1"
printf '%s' "$$" > "$2"
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$1"
done
"#,
    )
    .unwrap();
    chmod_executable(&shim);
    let workspace = env.resolve_workspace(&env.project_root);
    let server = TmuxServer::in_runtime_root(&env.runtime_root);
    let mut options = session_opts(
        &workspace.session_name,
        workspace.workspace_id.clone(),
        &workspace.project_root,
        &workspace.worktree_root,
        Some((160, 40)),
    );
    options
        .extra_env
        .extend(env.rimz().get_envs().filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        }));
    server.backend.ensure_session(&options).unwrap();
    let pane = PaneId::from_parts(
        MuxName::Tmux,
        server.display(&workspace.session_name, "#{pane_id}"),
    );
    let mut argv = vec!["env".to_owned()];
    for (key, value) in env.rimz().get_envs() {
        if value.is_none() {
            argv.extend(["-u".to_owned(), key.to_str().unwrap().to_owned()]);
        }
    }
    argv.extend([
        "RIMZ_AGENT_KIND=claude".to_owned(),
        "RIMZ_AGENT_NAME=reviewer".to_owned(),
        "RIMZ_AGENT_ROLE=reviewer".to_owned(),
        "RIMZ_AGENT_ID=launch_reviewer".to_owned(),
        "RIMZ_TEAM=forge".to_owned(),
        shim.to_str().unwrap().to_owned(),
        received.to_str().unwrap().to_owned(),
        ready.to_str().unwrap().to_owned(),
    ]);
    let command = shlex::try_join(argv.iter().map(String::as_str)).unwrap();
    server.output(&["respawn-pane", "-k", "-t", pane.raw(), &command]);
    wait_for_text(&ready, "", &server, &pane);
    let pid = std::fs::read_to_string(&ready).unwrap();
    let store = env.store();
    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("launch_reviewer"),
                launch_id: Some(AgentSessionId::from("launch_reviewer")),
                agent_name: "reviewer".to_owned(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    team: Some("forge".to_owned()),
                    role: Some("reviewer".to_owned()),
                    lane: Some(crate::common::wait::stamped_lane(
                        &env,
                        &env.project_root,
                        "stage-test",
                    )),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(pane.clone()),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let command = || {
        let mut command = env.rimz();
        command
            .env(rimz::workspace::ENV_WORKTREE_PATH, &env.project_root)
            .env(rimz::workspace::ENV_CHANNEL, "stage-test")
            .args(["--mux", "tmux"]);
        command
    };
    let hook = |event: &str| {
        let mut hook = command();
        hook.args(["hooks", "feed", "--source", "claude"])
            .env(rimz::harness::launch::ENV_AGENT_NAME, "reviewer")
            .env("RIMZ_AGENT_PID", &pid)
            .env("TMUX_PANE", pane.raw())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = env
            .spawn_payload(
                hook,
                &serde_json::json!({
                    "hook_event_name": event,
                    "session_id": "stage-reviewer",
                    "cwd": env.project_root,
                    "prompt": "review the change"
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        env.drain_hooks();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    hook("SessionStart");
    hook("UserPromptSubmit");
    rimz::harness::team_notes::register(
        &env.store(),
        &env.project_root,
        "forge",
        &toml::from_str("stages = ['Build', 'Review']").unwrap(),
        rimz::harness::team_notes::Launch::Resume,
    )
    .unwrap();
    let board = env.project_root.join(".rimz/team/blackboard.md");
    std::fs::write(
        &board,
        "# Work\nStage: Build (@coder)\n\n## Evidence\nKeep this.\n",
    )
    .unwrap();
    let flipped = command()
        .args([
            "teams",
            "flip",
            "Review",
            "--team",
            "forge",
            "Inspect the receiver.",
        ])
        .bounded_output()
        .unwrap();
    assert!(
        flipped.status.success(),
        "{}",
        String::from_utf8_lossy(&flipped.stderr)
    );
    let flipped_board = std::fs::read(&board).unwrap();
    assert!(String::from_utf8_lossy(&flipped_board).contains("Stage: Review (@reviewer)\n"));

    let before = std::fs::read(&received).unwrap();
    let pending = store.list_pending_messages().unwrap();
    assert_eq!(
        pending.len(),
        1,
        "{}",
        String::from_utf8_lossy(&flipped.stdout),
    );
    assert_eq!(pending[0].gate, DeliveryGate::Done);
    assert_eq!(
        pending[0].sender,
        MessageSender::Harness {
            notice: HarnessNotice::Stage,
        }
    );
    assert_eq!(
        pending[0].text,
        "@user flipped the stage Build -> Review. Review is yours: pick it up from .rimz/team/blackboard.md.\n\nNote: Inspect the receiver.\n\nYour report goes in your stage file and anything for the user to @coder; end the turn with the flip and no pane text."
    );
    let message_id = pending[0].message_id.clone();
    command()
        .args(["message", "sweep"])
        .assert_success_within_timeout("sweep while the receiver is running");
    assert_eq!(
        store.list_pending_messages().unwrap()[0].message_id,
        message_id
    );
    assert_eq!(std::fs::read(&received).unwrap(), before);
    // The Done boundary's hook delivers the notice; a sweep here would race it.
    hook("Stop");
    let text = wait_for_text(&received, &pending[0].text, &server, &pane);
    let delivered = &text[before.len()..];
    assert!(delivered.contains("Type: STAGE"), "{delivered}");
    assert!(delivered.contains("From: @rimz"), "{delivered}");
    assert!(store.list_messages().unwrap().iter().any(|message| {
        message.message_id == message_id && message.status == MessageStatus::Sent
    }));
    assert!(store.list_pending_messages().unwrap().is_empty());
    assert_eq!(std::fs::read(&board).unwrap(), flipped_board);
    let before = std::fs::read(&received).unwrap();
    let stage_count = || {
        let (live, history) = store.list_messages_and_history().unwrap();
        live.iter()
            .chain(&history)
            .filter(|message| {
                message.sender
                    == MessageSender::Harness {
                        notice: HarnessNotice::Stage,
                    }
            })
            .count()
    };
    // The typed notice is unconfirmed but still in flight, so registration adds none.
    hook("SessionStart");
    command()
        .args(["message", "sweep"])
        .assert_success_within_timeout("sweep after a registration covered by the sent notice");
    assert_eq!(stage_count(), 1);
    assert_eq!(std::fs::read(&received).unwrap(), before);
    // Once that write times out unconfirmed, the next registration re-wakes the receiver.
    let deadline = store.list_messages().unwrap()[0]
        .sent_reconcile_deadline()
        .expect("the notice is sent");
    let report = store
        .reconcile_stale_messages(&workspace.session_name, deadline, 0)
        .unwrap();
    assert_eq!(report.timed_out, 1);
    // The registration's hook queues the re-wake and delivers it.
    hook("SessionStart");
    assert_eq!(stage_count(), 2);
    let messages = store.list_messages().unwrap();
    let rewake = messages
        .iter()
        .find(|message| {
            message
                .text
                .contains("The team resumed at stage Review, which is yours.")
        })
        .expect("registration creates a still-yours notice");
    assert_eq!(rewake.gate, DeliveryGate::Done);
    let text = wait_for_text(&received, &rewake.text, &server, &pane);
    assert!(store.list_messages().unwrap().iter().any(|message| {
        message.message_id == rewake.message_id && message.status == MessageStatus::Sent
    }));
    let delivered = &text[before.len()..];
    assert!(delivered.contains("Type: STAGE"), "{delivered}");
    assert!(delivered.contains("From: @rimz"), "{delivered}");
    assert!(!delivered.lines().any(|line| line.starts_with('{')));
    assert!(
        delivered.contains("reread .rimz/team/blackboard.md"),
        "{delivered}"
    );
    assert!(store.list_pending_messages().unwrap().is_empty());
    assert_eq!(std::fs::read(&board).unwrap(), flipped_board);
}

fn wait_for_text(path: &Path, needle: &str, server: &TmuxServer, pane: &PaneId) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
            && text.contains(needle)
        {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "receiver did not record {needle:?}: {:?}",
            server
                .backend
                .capture_pane(pane, ANY_SESSION, Some(30), false)
        );
        thread::sleep(Duration::from_millis(25));
    }
}
