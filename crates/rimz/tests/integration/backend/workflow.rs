use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::common::{
    CommandTimeoutExt, Env, path_with_front, write_fake_login_shell, write_path_shim,
};
use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
use rimz::mux::{MuxBackend, PaneListOptions, PaneReadConsistency};
use rimz::store::workflow_run::Ending;

/// A run's agent step opens its agent in a pane of the room, stamped with its run's workflow,
/// step, and depth. The turn end of an agent that does not stay settles the step with its last
/// message, and the agent's pane closes while `unrelated` stays. An agent that stays, for good or
/// for a rest, with or without a `schema`, stays open past its turn end and settles once its
/// session closes: with its last message, or with the answer it handed in.
pub(super) fn check_agent_step(
    env: &Env,
    backend: &dyn MuxBackend,
    session: &str,
    unrelated: &rimz::ids::PaneId,
    command: impl Fn() -> Command,
) {
    if crate::common::git::git_missing() {
        return;
    }
    crate::common::git::init_repo(&env.project_root);
    env.install_agent_hooks("claude");
    let bin = env.home_root.join("workflow-bin");
    let provider_ready = env.home_root.join("provider-ready");
    write_path_shim(
        &bin,
        "claude",
        &format!(
            "[ \"$1\" = --version ] && {{ printf '2.1.296 (Claude Code)\\n'; exit; }}; printf '%s' \"$$\" > {}; exec sleep 300",
            shlex::try_quote(provider_ready.to_str().unwrap()).unwrap()
        ),
    );
    let shell = write_fake_login_shell(env, "workflow-shell", &[]);
    fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&serde_json::json!({
            "mux": {"default": unrelated.mux()},
            "agents": {"shell": shell}
        }))
        .unwrap(),
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        &toml::to_string(&serde_json::json!({
            "agents": [{"name":"claude", "isolation":"host", "env":{"PATH":path_with_front(&bin).to_string_lossy()}}]
        }))
        .unwrap(),
    );
    let grant = command()
        .args(["trust", "grant", "--agents", "claude"])
        .env("PATH", path_with_front(&bin))
        .output()
        .unwrap();
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );
    let dir = env.rimz_home().join("workflows/step");
    fs::create_dir_all(&dir).unwrap();
    let state = env.state_path_for(&env.project_root);
    let store = env.store();
    let panes = || {
        backend
            .list_panes(PaneListOptions {
                session_name: Some(session.into()),
                consistency: PaneReadConsistency::RequireAuthoritative,
                ..Default::default()
            })
            .unwrap()
    };
    // The agent's pane closes once its session has, and `unrelated` stays.
    let closed = |cell: &rimz::ids::PaneId| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let current = panes().panes;
            assert!(
                current.iter().any(|pane| &pane.pane_id == unrelated),
                "an unrelated pane must stay: {current:?}"
            );
            if current.iter().all(|pane| &pane.pane_id != cell) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the agent's pane must close: {current:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let advance = |id: &rimz::ids::WorkflowRunId| {
        let advance = command()
            .args(["workflow", "advance", id.as_str()])
            .output()
            .unwrap();
        assert!(
            advance.status.success(),
            "{}",
            String::from_utf8_lossy(&advance.stderr)
        );
    };
    let ended = |id: &rimz::ids::WorkflowRunId, run: &rimz::ids::RunId| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let record = rimz::store::workflow_run::load(&state.workflow_run(id))
                .unwrap()
                .unwrap();
            if let Some(ended) = record.ended {
                break ended.ending;
            }
            assert!(
                Instant::now() < deadline,
                "the step must settle the run: {record:#?}\n{:#?}",
                rimz::harness::run::load(&state, run)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let schema =
        "schema: { type: 'object', properties: { ok: { type: 'boolean' } }, required: ['ok'] }";
    for call in [
        "stay: false".to_owned(),
        "stay: true".to_owned(),
        "stay: '10m'".to_owned(),
        format!("stay: true, {schema}"),
    ] {
        fs::write(
            dir.join("workflow.js"),
            format!(
                "export const meta = {{ name: 'step', description: 'One agent' }}\n\
                 export default async function () {{ return await agent({{ profile: 'claude', prompt: 'Work with me', {call} }}) }}\n"
            ),
        )
        .unwrap();
        let output = command()
            .env("PATH", path_with_front(&bin))
            .env("SHELL", &shell)
            .args(["workflow", "run", "step"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{call}: an agent step must launch: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id: rimz::ids::WorkflowRunId = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .find(|word| word.starts_with("wf_"))
            .unwrap_or_else(|| panic!("the receipt names the run: {output:?}"))
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let (run, provider) = loop {
            let started = fs::read_to_string(&provider_ready)
                .ok()
                .and_then(|pid| pid.parse::<u32>().ok());
            let pinned = rimz::harness::run::list(&state)
                .unwrap()
                .into_iter()
                .find(|run| run.workflow_step.as_ref().is_some_and(|pin| pin.run == id));
            if let Some(run) = pinned.filter(|run| {
                run.pane_id.is_some() && started.is_some() && started == run.provider_pid
            }) {
                break (run, started.unwrap());
            }
            assert!(
                Instant::now() < deadline,
                "{call}: the agent must start in a pane: panes={:?}, run={:?}",
                panes(),
                rimz::store::workflow_run::load(&state.workflow_run(&id))
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        let cell = run.pane_id.clone().unwrap();
        assert!(panes().panes.iter().any(|pane| pane.pane_id == cell));
        let agent = store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| run.matches_agent(agent))
            .unwrap();
        assert_eq!(
            agent.automation,
            Some(rimz::agents::Automation::Workflow {
                workflow: "step".to_owned(),
                step: "claude".to_owned(),
                depth: Some(0),
            }),
            "a step's launch carries its run's stamp"
        );
        let turn_ended = || LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        };
        // The agent's row takes a turn and rests, so its session closes at rest.
        for signal in [LifecycleSignal::TurnStarted { turn_id: None }, turn_ended()] {
            store
                .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                    session_name: session,
                    agent_kind: agent.kind.clone(),
                    event_name: "test",
                    observation: &AgentLifecycleObservation::new(
                        Some(agent.agent_id.clone()),
                        signal,
                    ),
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        let adapter = rimz::agents::find_definition("claude").unwrap();
        for signal in [LifecycleSignal::Registered, turn_ended()] {
            let observation = AgentLifecycleObservation::new(Some(agent.agent_id.clone()), signal);
            rimz::harness::run::settle_lifecycle(
                &store,
                &run.run_id,
                adapter,
                &observation,
                Some("shipped".to_owned()),
                None,
            )
            .unwrap();
        }
        // The settle above wakes the run from this process, whose executable is no `rimz`.
        advance(&id);
        if call == "stay: false" {
            let ending = ended(&id, &run.run_id);
            assert!(
                matches!(&ending, Ending::Done { result } if result["report"] == "shipped"),
                "{ending:?}"
            );
            closed(&cell);
            continue;
        }
        let record = rimz::store::workflow_run::load(&state.workflow_run(&id))
            .unwrap()
            .unwrap();
        assert!(
            record.ended.is_none() && !record.open.is_empty(),
            "{call}: a staying agent's turn end leaves its step open: {record:#?}"
        );
        let expected = if call.contains("schema") {
            rimz::harness::call::submit(
                &state,
                run.launch_id.as_ref().unwrap(),
                serde_json::json!({"ok": true}),
                jiff::Timestamp::now(),
            )
            .unwrap();
            serde_json::json!({"ok": true})
        } else {
            serde_json::json!("shipped")
        };
        let killed = Command::new("kill")
            .arg(provider.to_string())
            .status()
            .unwrap();
        assert!(killed.success(), "{call}: the provider must take the kill");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !rimz::harness::run::load(&state, &run.run_id)
            .unwrap()
            .status
            .is_terminal()
        {
            assert!(
                Instant::now() < deadline,
                "{call}: the session's close must settle its run: {:#?}",
                rimz::harness::run::load(&state, &run.run_id)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        advance(&id);
        let ending = ended(&id, &run.run_id);
        let result = match &ending {
            Ending::Done { result } if call.contains("schema") => result.clone(),
            Ending::Done { result } => result["report"].clone(),
            _ => panic!("{call}: {ending:?}"),
        };
        assert_eq!(result, expected, "{call}");
        closed(&cell);
    }
}

/// A run's command runs on the PATH the room started with, whichever process advanced the run:
/// `workflow run` here runs from the test process, whose PATH lacks the command's directory, as
/// a tmux server's or a hook's can. `attach` holds a client on the room `command` starts.
pub(super) fn check_command_runs_on_the_room_path<G>(
    env: &Env,
    command: impl Fn() -> Command,
    attach: impl FnOnce() -> G,
) {
    let bin = env.home_root.join("room-bin");
    let ran = env.home_root.join("room-path-check.ran");
    write_path_shim(
        &bin,
        "room-path-check",
        &format!(
            "printf '%s' \"$PATH\" > {}",
            shlex::try_quote(ran.to_str().unwrap()).unwrap()
        ),
    );
    command()
        .env("PATH", path_with_front(&bin))
        .args(["start", "--no-attach"])
        .assert_success_within_timeout("start the room on the PATH with the check");
    let _client = attach();
    let dir = env.rimz_home().join("workflows/room-path");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workflow.js"),
        "export const meta = { name: 'room-path', description: 'One command' }\n\
         export default async function () { return await shell({ command: 'room-path-check' }) }\n",
    )
    .unwrap();
    let output = command()
        .args(["workflow", "run", "room-path"])
        .output()
        .unwrap();
    assert!(output.status.success(), "workflow run: {output:?}");
    let id: rimz::ids::WorkflowRunId = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .unwrap_or_else(|| panic!("the receipt names the run: {output:?}"))
        .parse()
        .unwrap();
    let state = env.state_path_for(&env.project_root);
    let deadline = Instant::now() + Duration::from_secs(30);
    let ending = loop {
        let record = rimz::store::workflow_run::load(&state.workflow_run(&id))
            .unwrap()
            .unwrap();
        if let Some(ended) = record.ended {
            break ended.ending;
        }
        assert!(
            Instant::now() < deadline,
            "the command must settle the run: {record:#?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        (
            matches!(ending, Ending::Done { .. }),
            fs::read_to_string(&ran).ok()
        ),
        (true, Some(path_with_front(&bin).into_string().unwrap())),
        "{ending:?}"
    );
}
