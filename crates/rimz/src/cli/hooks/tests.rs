use std::sync::atomic::{AtomicUsize, Ordering};

use rimz::agents::AgentLifecycleObservation;
use rimz::agents::lifecycle::LifecycleSignal;
use rimz::hook_drain::testkit::handle_lifecycle_hook;
use rimz::ids::{AgentSessionId, PaneId};

fn decode_hook(
    agent: &rimz::agents::AgentDefinition,
    event: &str,
    payload: &serde_json::Value,
) -> rimz::agents::HookOutput {
    agent
        .decode_hook(event, payload, &Default::default())
        .unwrap()
}

fn hooks_test_store() -> (tempfile::TempDir, rimz::Store) {
    let dir = tempfile::TempDir::new().unwrap();
    let workspace_id =
        rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
    let paths = rimz::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = rimz::disk::paths::RuntimePaths::under(workspace_id, dir.path()).unwrap();
    let store = rimz::Store::open(paths, runtime).unwrap();
    (dir, store)
}

#[test]
fn drainer_attaches_runtime_env_context_only_to_a_delivered_stage_notice() {
    use rimz::agents::HookReply;
    use rimz::harness::launch::ENV_RUNTIME_ENV;

    if std::env::var_os("RIMZ_TEST_RUNTIME_ENV_FEED").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::drainer_attaches_runtime_env_context_only_to_a_delivered_stage_notice"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .env("RIMZ_TEST_RUNTIME_ENV_FEED", "1")
            .env(ENV_RUNTIME_ENV, "1")
            .env_remove(rimz::harness::launch::ENV_RUN_ID)
            .env_remove(rimz::harness::launch::ENV_AGENT_ID)
            .env_remove(rimz::harness::launch::ENV_AGENT_NAME)
            .env_remove(rimz::harness::launch::ENV_TEAM)
            .env("RIMZ_BIN", "/nonexistent/rimz")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (_dir, store) = hooks_test_store();
    let repo = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    ] {
        let status = std::process::Command::new("git")
            .current_dir(repo.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let adapter = rimz::agents::definition_by_kind("claude").unwrap();
    let submit =
        |session: &str, prompt: &str, native_child: bool, owner: rimz::pane::RuntimeOwnerKind| {
            let mut payload =
                serde_json::json!({"session_id":session, "cwd":repo.path(), "prompt":prompt});
            if native_child {
                payload["agent_id"] = serde_json::json!("native-child");
            }
            let mut decoded = decode_hook(adapter, "UserPromptSubmit", &payload);
            handle_lifecycle_hook(
                &rimz::ResolvedWorkspace {
                    worktree_root: repo.path().into(),
                    ..hooks_test_workspace(Some("main"))
                },
                &store,
                adapter,
                &mut decoded,
                &payload,
                rimz::agents::HookIngressOwner {
                    pid: Some(std::process::id()),
                    kind: owner,
                },
                None,
            )
            .unwrap();
            match decoded.reply() {
                HookReply::Silent => None,
                HookReply::Json(reply) => {
                    assert_eq!(
                        reply["hookSpecificOutput"]["hookEventName"],
                        "UserPromptSubmit"
                    );
                    reply["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .map(ToOwned::to_owned)
                }
            }
        };
    use rimz::pane::RuntimeOwnerKind::{Agent, Daemon};
    assert!(
        super::check_first_prompt_claim(
            &store,
            adapter,
            rimz::agents::HookIngressOwner {
                pid: Some(std::process::id()),
                kind: Daemon,
            },
            "UserPromptSubmit",
            &serde_json::json!({"session_id": "daemon-owned", "prompt": "work"}),
        )
        .is_none(),
        "a daemon-owned hook never claims a frontend Environment block"
    );
    let feed = |session, native_child, owner| submit(session, "work", native_child, owner);
    assert_eq!(feed("daemon-owned", false, Daemon), None);
    assert_eq!(feed("root", true, Agent), None, "a native child's prompt");
    assert_eq!(
        feed("root", false, Agent),
        None,
        "a plain first prompt is built in the hook frontend, never the drainer"
    );
    assert_eq!(feed("resumed", false, Agent), None, "another plain prompt");

    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};
    let root = rimz::testkit::agent_state("claude", "root", jiff::Timestamp::now());
    let notice = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &root,
        "Implement is yours.".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Stage,
    });
    store.queue_message(&notice, "hooks-test").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&notice), "hooks-test")
        .unwrap();
    let staged = submit(
        "root",
        "Type: STAGE\nFrom: @rimz\nContent:\nImplement is yours.",
        false,
        Agent,
    )
    .expect("a delivered stage notice");
    assert!(
        store.list_messages().unwrap().is_empty(),
        "the prompt confirmed the stage notice as delivered"
    );
    assert!(
        staged.starts_with(
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ git status --short --branch\n## main\n$ git log -5 --oneline\n"
        ),
        "{staged}"
    );
    assert!(
        !store
            .runtime_paths()
            .root
            .join("live")
            .join("runtime-env")
            .exists(),
        "the drainer never creates or touches the first-prompt claim marker"
    );
    assert_eq!(feed("root", false, Agent), None, "the next plain prompt");
}

#[test]
fn deadline_context_reaches_only_the_root_post_tool_consumer_once() {
    use rimz::agents::HookReply;
    use rimz::harness::launch::ENV_RUN_ID;
    use rimz::store::run::{RunRecord, RunStatus};
    use std::time::Duration;

    if std::env::var_os("RIMZ_TEST_DEADLINE_FEED").is_none() {
        let run_id = rimz::RunId::new();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::deadline_context_reaches_only_the_root_post_tool_consumer_once"
                )
                .split_once("::")
                .unwrap()
                .1,
                "--nocapture",
            ])
            .env("RIMZ_TEST_DEADLINE_FEED", "1")
            .env(ENV_RUN_ID, run_id.as_str())
            .env(rimz::harness::launch::ENV_SELF_COMPACT_TOOL, "1")
            .env_remove(rimz::harness::launch::ENV_AGENT_ID)
            .env_remove(rimz::harness::launch::ENV_AGENT_NAME)
            .env("RIMZ_BIN", "/nonexistent/rimz")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (_dir, store) = hooks_test_store();
    let adapter = rimz::agents::definition_by_kind("claude").unwrap();
    let mut record = RunRecord::new(
        store.paths().workspace_id.clone(),
        adapter.spec().kind_id(),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    record.run_id = rimz::RunId::parse(&std::env::var(ENV_RUN_ID).unwrap()).unwrap();
    record.agent_id = Some("deadline-child".into());
    record.subagent = true;
    record.status = RunStatus::Running;
    record.timeout = Some(Duration::from_secs(1800));
    record.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    record.grace = Some(Duration::from_secs(180));
    record.deadline_at = Some(jiff::Timestamp::now() + Duration::from_secs(299));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let feed = |event, native_child: bool| {
        let mut payload = serde_json::json!({"session_id":"deadline-child", "cwd":"/tmp/hooks-test", "tool_name":"Read", "tool_input":{}, "tool_response":{}});
        if native_child {
            payload["agent_id"] = serde_json::json!("native-child");
        }
        let mut decoded = decode_hook(adapter, event, &payload);
        assert_eq!(
            decoded.lifecycle().unwrap().parent_agent_id.is_some(),
            native_child
        );
        handle_lifecycle_hook(
            &hooks_test_workspace(Some("main")),
            &store,
            adapter,
            &mut decoded,
            &payload,
            rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
        let owner = rimz::RuntimeOwnerKind::Agent;
        let claim = super::claim_reminder(&store, adapter, owner, event, &payload);
        super::attach_context(&store, adapter, owner, event, &payload, claim.as_ref())
    };
    // The host pass armed a reminder before the deadline's first rung fell due.
    let kind = adapter.spec().kind_id();
    assert!(rimz::harness::soft_compact::arm(
        store.runtime_paths(),
        &kind,
        None,
        &rimz::store::event::SoftCompactClaim {
            agent_id: "deadline-child".into(),
            compactions: 0,
            rung: 1,
            threshold: rimz::store::message::AutoCompact::Tokens(100_000),
            label: None,
            occupied_tokens: None,
        },
    ));
    assert_eq!(feed("PreToolUse", false), HookReply::Silent);
    assert_eq!(
        feed("PostToolUse", true),
        HookReply::Silent,
        "a native subagent's payload claims nothing"
    );
    let root_context =
        rimz::store::agent_context::read_one(store.runtime_paths(), "claude", "deadline-child");
    assert_eq!(feed("SubagentStop", true), HookReply::Silent);
    assert_eq!(
        rimz::store::agent_context::read_one(store.runtime_paths(), "claude", "deadline-child"),
        root_context
    );
    let mut activity = rimz::agent_activity::read_for_keys(
        store.runtime_paths(),
        [("claude", "native-child"), ("claude", "deadline-child")],
    );
    activity.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    assert_eq!(activity.len(), 2);
    assert_eq!(activity[0].agent_id.as_str(), "deadline-child");
    assert_eq!(activity[1].agent_id.as_str(), "native-child");
    assert_eq!(activity[1].tool_at, None);
    assert!(
        rimz::store::agent_context::read_one(store.runtime_paths(), "claude", "native-child")
            .is_none()
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &record.run_id)
            .unwrap()
            .deadline_notice_at,
        None
    );
    let reply = |text: &str| {
        HookReply::Json(
            serde_json::json!({"hookSpecificOutput":{"hookEventName":"PostToolUse", "additionalContext":format!("<system_reminder>\n{text}\n</system_reminder>")}}),
        )
    };
    assert_eq!(
        feed("PostToolUse", false),
        reply(
            "4m of 30m left. Don't start new investigation; if the task can be finished in a few more steps, finish it, otherwise prepare to report.\n</system_reminder>\n\n<system_reminder>\nYour context is getting high. If this turn finishes your work, just finish and rest. Otherwise, take a pause and write down what is left to do, then compact yourself: run `mcp(self_compact)` and end your turn."
        ),
        "a rung and a reminder due together go out in one reply, the rung first"
    );
    assert_eq!(feed("PostToolUse", false), HookReply::Silent);
    record = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(
        record.deadline_notice_at,
        record.deadline_at.map(|at| at - Duration::from_secs(360))
    );
    record.deadline_at = Some(jiff::Timestamp::now() + Duration::from_secs(150));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    assert_eq!(
        feed("PostToolUse", false),
        reply(
            "2m left. Wrap up now: finish only what is in flight, then report what is done, what is unverified, and what remains."
        )
    );
    record = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    record.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    assert_eq!(
        feed("PostToolUse", false),
        reply(
            "Time is up. Stop now and report what is done, what is unverified, and what remains. End your turn."
        )
    );
    assert_eq!(feed("PostToolUse", false), HookReply::Silent);
    assert_eq!(
        rimz::harness::run::load(store.paths(), &record.run_id)
            .unwrap()
            .deadline_notice_at,
        record.deadline_at
    );
}

fn hooks_test_workspace(worktree_branch: Option<&str>) -> rimz::ResolvedWorkspace {
    rimz::ResolvedWorkspace {
        workspace_id: rimz::ids::WorkspaceId::from_project_root(std::path::Path::new(
            "/tmp/hooks-test",
        )),
        project_root: std::path::PathBuf::from("/tmp/hooks-test"),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: std::path::PathBuf::from("/tmp/hooks-test"),
        worktree_branch: worktree_branch.map(ToOwned::to_owned),
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    }
}

/// Antigravity with a fixed table of provider-native children in place of its transcript
/// correlation. Any id outside this list is uncorrelated: a test of a child's hook asserts the
/// child row's `parent_agent_id` before it asserts an absence.
#[derive(Default)]
struct CorrelationTestAdapter {
    correlation_calls: AtomicUsize,
}

fn hook_definition<T>(provider: &'static T) -> rimz::agents::AgentDefinition
where
    T: rimz::agents::capabilities::AgentIntegration,
{
    rimz::agents::AgentDefinition::new(provider)
}

impl rimz::agents::capabilities::CoreCapability for CorrelationTestAdapter {
    fn spec(&self) -> &'static rimz::agents::AgentSpec {
        rimz::agents::definition_by_kind("antigravity")
            .unwrap()
            .spec()
    }
}

impl rimz::agents::capabilities::HookCapability for CorrelationTestAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &serde_json::Value,
        login_env: &std::collections::BTreeMap<String, String>,
    ) -> rimz::agents::Result<rimz::agents::HookOutput> {
        let mut decoded = rimz::agents::definition_by_kind("antigravity")
            .unwrap()
            .decode_hook(event_name, payload, login_env)?;
        decoded.update_lifecycle(|observation| {
            observation.pane_id = Some(PaneId::from_parts(
                rimz::ids::MuxName::Zellij,
                "terminal_77",
            ));
        });
        Ok(decoded)
    }

    fn correlate_subagent(
        &self,
        input: rimz::agents::SubagentCorrelationInput<'_>,
    ) -> Option<rimz::agents::SubagentCorrelation> {
        self.correlation_calls.fetch_add(1, Ordering::Relaxed);
        let child = input.child_agent_id.as_str();
        let parent = input.parent_agent_id.as_str();
        let matches = match child {
            "child-clean" | "child-failed" | "child-parked" | "child-recovered" => parent == "root",
            "nested-child" => parent == "child-clean",
            "ambiguous-child" => {
                matches!(parent, "ambiguous-parent-a" | "ambiguous-parent-b")
            }
            "cycle-child" => parent == "cycle-parent",
            _ => false,
        };
        matches.then(|| rimz::agents::SubagentCorrelation {
            agent_name: Some(format!("name-{child}")),
            role: Some(format!("role-{child}")),
            task: Some(format!("task-{child}")),
            prompt: Some(format!("prompt-{child}")),
            model: None,
        })
    }

    fn spawned_subagents(
        &self,
        input: rimz::agents::SubagentSpawnInput<'_>,
    ) -> Vec<rimz::agents::SpawnedSubagent> {
        let child =
            |id: &'static str, name: &'static str, role: &'static str, prompt: &'static str| {
                rimz::agents::SpawnedSubagent {
                    child_agent_id: AgentSessionId::from(id),
                    agent_name: Some(name.to_owned()),
                    role: Some(role.to_owned()),
                    prompt: Some(prompt.to_owned()),
                    model: None,
                    usage: Default::default(),
                    finished: true,
                    interrupted: false,
                }
            };
        match input.parent_agent_id.as_str() {
            "late-root" => vec![
                child(
                    "late-child-clean",
                    "clean-name",
                    "clean-role",
                    "clean prompt",
                ),
                child(
                    "late-child-failed",
                    "failed-name",
                    "failed-role",
                    "failed prompt",
                ),
            ],
            "reaped-root" => vec![child(
                "late-child-reaped",
                "reaped-name",
                "reaped-role",
                "reaped prompt",
            )],
            _ => Vec::new(),
        }
    }
}

fn antigravity_payload(agent_id: &str) -> serde_json::Value {
    serde_json::json!({
        "conversationId": agent_id,
        "workspacePaths": ["/tmp/hooks-test"],
        "transcriptPath": format!("/tmp/{agent_id}.jsonl"),
    })
}

fn feed_antigravity(
    store: &rimz::Store,
    adapter: &rimz::agents::AgentDefinition,
    event_name: &str,
    payload: serde_json::Value,
) {
    let mut decoded = decode_hook(adapter, event_name, &payload);
    handle_lifecycle_hook(
        &hooks_test_workspace(Some("main")),
        store,
        adapter,
        &mut decoded,
        &payload,
        rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
        None,
    )
    .unwrap();
}

fn feed_antigravity_statusline(
    store: &rimz::Store,
    agent_id: &str,
    fields: serde_json::Value,
) -> Vec<rimz::store::ingress::HookIngress> {
    feed_antigravity_statusline_in(store, agent_id, fields, &std::collections::BTreeMap::new())
}

/// Feed one statusline payload, then apply the hook frames it appended in log order, as the
/// drainer does, and return them.
fn feed_antigravity_statusline_in(
    store: &rimz::Store,
    agent_id: &str,
    fields: serde_json::Value,
    env: &std::collections::BTreeMap<String, String>,
) -> Vec<rimz::store::ingress::HookIngress> {
    let (payload, observation) = observe_antigravity_statusline(agent_id, fields);
    // The hook and the statusline stamp their own clocks; keep them apart.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let from = ingress_len(store);
    persist_antigravity_statusline(store, &payload, observation, env);
    apply_antigravity_frames_from(store, from)
}

fn feed_antigravity_statusline_at(
    store: &rimz::Store,
    agent_id: &str,
    fields: serde_json::Value,
    env: &std::collections::BTreeMap<String, String>,
    observed_at: jiff::Timestamp,
) -> Vec<rimz::store::ingress::HookIngress> {
    let (payload, mut observation) = observe_antigravity_statusline(agent_id, fields);
    observation.context.observed_at = observed_at;
    if let Some(settle) = &mut observation.context.settle {
        settle.at = observed_at;
    }
    let from = ingress_len(store);
    persist_antigravity_statusline(store, &payload, observation, env);
    apply_antigravity_frames_from(store, from)
}

fn observe_antigravity_statusline(
    agent_id: &str,
    fields: serde_json::Value,
) -> (serde_json::Value, rimz::agents::context::ContextObservation) {
    let mut payload = fields;
    payload["conversation_id"] = serde_json::json!(agent_id);
    let observation = rimz::agents::definition_by_kind("antigravity")
        .unwrap()
        .observe_context("antigravity", &payload)
        .unwrap();
    (payload, observation)
}

fn persist_antigravity_statusline(
    store: &rimz::Store,
    payload: &serde_json::Value,
    observation: rimz::agents::context::ContextObservation,
    env: &std::collections::BTreeMap<String, String>,
) {
    let agent = rimz::agents::definition_by_kind("antigravity").unwrap();
    crate::cli::statusline::persist_observation(store, agent, payload, observation, env).unwrap();
}

fn ingress_len(store: &rimz::Store) -> u64 {
    std::fs::metadata(&store.paths().hook_ingress_log).map_or(0, |metadata| metadata.len())
}

fn apply_antigravity_frames_from(
    store: &rimz::Store,
    from: u64,
) -> Vec<rimz::store::ingress::HookIngress> {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};
    if ingress_len(store) == from {
        return Vec::new();
    }
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let (frames, _) = rimz::store::ingress::read_from_offset(store.paths(), from).unwrap();
    let frames: Vec<_> = frames.into_iter().map(|(frame, _)| frame).collect();
    for frame in &frames {
        let payload: serde_json::Value = serde_json::from_str(&frame.payload).unwrap();
        let event = frame.event.as_deref().unwrap();
        with_frame_env(frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event, &payload, &frame.env).unwrap();
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap()
        });
    }
    frames
}

/// The lifecycle signals the log holds for `agent_id`, in log order.
fn antigravity_signals(store: &rimz::Store, agent_id: &str) -> Vec<LifecycleSignal> {
    store
        .read_events()
        .unwrap()
        .into_iter()
        .filter_map(|envelope| match envelope.kind() {
            rimz::store::event::EventKind::AgentLifecycle(payload)
                if payload
                    .observation
                    .agent_id
                    .as_ref()
                    .is_some_and(|id| id.as_str() == agent_id) =>
            {
                Some(payload.observation.signal)
            }
            _ => None,
        })
        .collect()
}

fn queue_antigravity_continue(
    store: &rimz::Store,
    agent_id: &str,
    past_stop: bool,
) -> rimz::ids::MessageId {
    use rimz::store::message::{DeliveryGate, MessageRecord, MessageSender, SoftCompactStep};
    let mut message = MessageRecord::new(
        store.paths().workspace_id.clone(),
        &antigravity_row(store, agent_id),
        "continue".to_owned(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::System);
    message.soft_compact = Some(SoftCompactStep::Continue);
    message.past_stop = past_stop;
    store.queue_message(&message, "main").unwrap();
    message.message_id
}

fn antigravity_continue_owed(store: &rimz::Store, agent_id: &str) -> bool {
    antigravity_row(store, agent_id)
        .soft_compact
        .is_some_and(|mark| mark.continue_owed.is_some())
}

fn antigravity_row(store: &rimz::Store, agent_id: &str) -> rimz::agents::AgentState {
    store
        .snapshot_cached()
        .unwrap()
        .agents
        .iter()
        .find(|state| state.agent_id == agent_id)
        .cloned()
        .unwrap()
}

fn stored_settle(store: &rimz::Store, agent_id: &str) -> Option<rimz::agents::TurnSettle> {
    rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", agent_id)
        .unwrap()
        .context
        .settle
}

fn start_antigravity_turn(store: &rimz::Store, agent_id: &str) {
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let mut start = antigravity_payload(agent_id);
    start["invocationNum"] = serde_json::json!(0);
    feed_antigravity(store, adapter, "PreInvocation", start);
}

fn stop_antigravity_turn(store: &rimz::Store, agent_id: &str, fully_idle: bool) {
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let mut stop = antigravity_payload(agent_id);
    stop["fullyIdle"] = serde_json::json!(fully_idle);
    stop["terminationReason"] = serde_json::json!("model_stop");
    feed_antigravity(store, adapter, "Stop", stop);
}

fn park_antigravity_with_shell(store: &rimz::Store, agent_id: &str, shell_id: &str, command: &str) {
    let workspace = hooks_test_workspace(Some("main"));
    let mut observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from(agent_id)),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            turn_id: None,
        },
    );
    observation.background_shells = Some(rimz::agents::BackgroundShellReport::Snapshot {
        shells: vec![rimz::agents::BackgroundShell {
            id: shell_id.to_owned(),
            command: Some(command.to_owned()),
            description: None,
            started_at: jiff::Timestamp::now(),
        }],
    });
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: rimz::ids::AgentKind::new_unchecked("antigravity"),
            event_name: "Stop",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
}

fn create_antigravity_child_run(
    store: &rimz::Store,
    agent_id: &str,
) -> rimz::store::run::RunRecord {
    let mut run = rimz::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        rimz::ids::AgentKind::new_unchecked("antigravity"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    run.agent_id = Some(agent_id.into());
    rimz::harness::run::create(store.paths(), &run).unwrap();
    run
}

fn write_antigravity_transcript(
    home: &std::path::Path,
    agent_id: &str,
    reply: &str,
) -> std::path::PathBuf {
    let path = home
        .join(".gemini/antigravity-cli/brain")
        .join(agent_id)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let user = serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-07-13T23:23:08Z",
        "content": "run task",
    });
    let assistant = serde_json::json!({
        "step_index": 1,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-07-13T23:23:09Z",
        "content": reply,
    });
    std::fs::write(&path, format!("{user}\n{assistant}\n")).unwrap();
    path
}

#[test]
fn an_antigravity_rest_report_interrupts_only_a_turn_its_hooks_hold_open() {
    let (_dir, store) = hooks_test_store();
    let idle = || serde_json::json!({"agent_state": "idle"});
    let interrupted = LifecycleSignal::TurnInterrupted { turn_id: None };

    start_antigravity_turn(&store, "escaped");
    let frames = feed_antigravity_statusline(&store, "escaped", idle());
    assert_eq!(frames.len(), 1);
    assert_eq!(
        antigravity_signals(&store, "escaped").last(),
        Some(&interrupted),
        "an Escape records the interrupt"
    );
    let escaped = antigravity_row(&store, "escaped");
    assert_eq!(escaped.status, rimz::agents::AgentStatus::Idle);
    assert_eq!(
        stored_settle(&store, "escaped"),
        None,
        "no settle is written"
    );
    let recorded = antigravity_signals(&store, "escaped").len();
    assert_eq!(
        feed_antigravity_statusline(&store, "escaped", idle()).len(),
        1
    );
    assert_eq!(
        antigravity_signals(&store, "escaped").len(),
        recorded,
        "a re-emitted idle on a rested row records nothing"
    );
    assert_eq!(
        antigravity_row(&store, "escaped").last_activity,
        escaped.last_activity
    );
}

#[test]
fn an_antigravity_rest_after_a_turn_end_changes_nothing_and_leaves_an_owed_continue_owed() {
    let (_dir, store) = hooks_test_store();
    start_antigravity_turn(&store, "finished");
    queue_antigravity_continue(&store, "finished", false);
    stop_antigravity_turn(&store, "finished", true);
    assert!(antigravity_continue_owed(&store, "finished"));
    let (payload, observation) =
        observe_antigravity_statusline("finished", serde_json::json!({"agent_state": "idle"}));
    let from = ingress_len(&store);
    persist_antigravity_statusline(
        &store,
        &payload,
        observation,
        &std::collections::BTreeMap::new(),
    );
    let before = antigravity_row(&store, "finished");
    let signals = antigravity_signals(&store, "finished");
    let sidecar =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "finished");

    assert_eq!(apply_antigravity_frames_from(&store, from).len(), 1);
    let after = antigravity_row(&store, "finished");
    assert_eq!(antigravity_signals(&store, "finished"), signals);
    assert_eq!(
        (after.status, after.last_activity, after.context.clone()),
        (before.status, before.last_activity, before.context.clone())
    );
    assert_eq!(after.status, rimz::agents::AgentStatus::Success);
    assert_eq!(
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "finished"),
        sidecar
    );
    assert!(antigravity_continue_owed(&store, "finished"));
}

#[test]
fn an_antigravity_rest_report_rests_a_waiting_row_and_closes_its_ask() {
    let (_dir, store) = hooks_test_store();
    start_antigravity_turn(&store, "asking");
    let workspace = hooks_test_workspace(Some("main"));
    let observation = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("asking")),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: rimz::agents::AskKind::Permission,
            ask_id: Some(rimz::ids::AskId::new()),
            detail: None,
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: &workspace.session_name,
            agent_kind: rimz::ids::AgentKind::new_unchecked("antigravity"),
            event_name: "Ask",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
    let waiting = antigravity_row(&store, "asking");
    assert_eq!(waiting.status, rimz::agents::AgentStatus::Waiting);
    assert!(waiting.open_ask.is_some());

    feed_antigravity_statusline(&store, "asking", serde_json::json!({"agent_state": "idle"}));
    let rested = antigravity_row(&store, "asking");
    assert_eq!(
        (rested.status, rested.open_ask.is_some()),
        (rimz::agents::AgentStatus::Idle, false)
    );
}

#[test]
fn an_antigravity_rest_report_leaves_a_busy_or_newer_turn_alone() {
    let (_dir, store) = hooks_test_store();
    let idle = || serde_json::json!({"agent_state": "idle"});
    let interrupts = |agent_id: &str| {
        antigravity_signals(&store, agent_id)
            .iter()
            .filter(|signal| matches!(signal, LifecycleSignal::TurnInterrupted { .. }))
            .count()
    };

    // Pending task_count (command, timer, or recurring job) or working state changes nothing.
    start_antigravity_turn(&store, "parked");
    park_antigravity_with_shell(&store, "parked", "task-1", "sleep 60");
    let before = antigravity_row(&store, "parked");
    let signals_before = antigravity_signals(&store, "parked");
    for payload in [
        serde_json::json!({"agent_state": "idle", "task_count": 1}),
        serde_json::json!({"agent_state": "working"}),
    ] {
        assert_eq!(
            feed_antigravity_statusline(&store, "parked", payload).len(),
            0
        );
    }
    let after = antigravity_row(&store, "parked");
    assert_eq!(
        (after.status, after.phase, after.background_shells.len()),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Parked,
            1
        )
    );
    assert_eq!(after.last_activity, before.last_activity);
    assert_eq!(antigravity_signals(&store, "parked"), signals_before);

    // agy reads idle before a new turn's first hook; the report lands after that hook.
    start_antigravity_turn(&store, "newer");
    stop_antigravity_turn(&store, "newer", true);
    let (payload, observation) = observe_antigravity_statusline("newer", idle());
    std::thread::sleep(std::time::Duration::from_millis(2));
    start_antigravity_turn(&store, "newer");
    let from = ingress_len(&store);
    persist_antigravity_statusline(
        &store,
        &payload,
        observation,
        &std::collections::BTreeMap::new(),
    );
    assert_eq!(apply_antigravity_frames_from(&store, from).len(), 1);
    assert_eq!(
        interrupts("newer"),
        0,
        "a report observed before the new turn"
    );
    assert_eq!(
        antigravity_row(&store, "newer").status,
        rimz::agents::AgentStatus::Running
    );
}

#[test]
fn an_antigravity_escape_after_a_self_compaction_cancels_its_continue_for_good() {
    let (_dir, store) = hooks_test_store();
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    start_antigravity_turn(&store, "compacted");
    queue_antigravity_continue(&store, "compacted", false);
    assert!(antigravity_continue_owed(&store, "compacted"));

    feed_antigravity_statusline(
        &store,
        "compacted",
        serde_json::json!({"agent_state": "idle"}),
    );
    let mut owed = vec![antigravity_continue_owed(&store, "compacted")];
    feed_antigravity_statusline(
        &store,
        "compacted",
        serde_json::json!({"agent_state": "working"}),
    );
    owed.push(antigravity_continue_owed(&store, "compacted"));
    let mut compact = antigravity_payload("compacted");
    compact["lastUserInput"] = serde_json::json!("/compact");
    compact["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, adapter, "PreInvocation", compact.clone());
    owed.push(antigravity_continue_owed(&store, "compacted"));
    compact["fullyIdle"] = serde_json::json!(true);
    compact["terminationReason"] = serde_json::json!("TERMINAL_CUSTOM_HOOK");
    feed_antigravity(&store, adapter, "Stop", compact);
    assert!(
        antigravity_signals(&store, "compacted")
            .iter()
            .any(|signal| matches!(signal, LifecycleSignal::CompactionEnded { .. }))
    );
    owed.push(antigravity_continue_owed(&store, "compacted"));
    assert_eq!(
        owed, [false; 4],
        "escape, working, compacting, compaction ended"
    );
}

#[test]
fn an_antigravity_rest_report_opens_the_interrupt_hold_of_a_supervised_child() {
    let (_dir, store) = hooks_test_store();
    let mut run = rimz::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        rimz::ids::AgentKind::new_unchecked("antigravity"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    run.subagent = true;
    run.status = rimz::store::run::RunStatus::Running;
    run.agent_id = Some("child".into());
    rimz::harness::run::create(store.paths(), &run).unwrap();
    start_antigravity_turn(&store, "child");

    let env =
        std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
    let frames = feed_antigravity_statusline_in(
        &store,
        "child",
        serde_json::json!({"agent_state": "idle"}),
        &env,
    );
    assert_eq!(frames.len(), 1);
    let held = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (held.status, held.interrupted_at),
        (rimz::store::run::RunStatus::Running, Some(frames[0].ts))
    );
}

/// A rest report while RimZ ends the turn for a compaction records a clean turn end: the continue
/// stays owed and the run parks on it. Once the debt closes, the same report is a stop again: a
/// supervised child's run opens the interrupt hold and an ordinary run cancels.
#[test]
fn a_rest_report_under_an_open_hard_compaction_debt_is_a_clean_turn_end() {
    use rimz::store::run::{ParkCause, RunStatus};

    for subagent in [true, false] {
        let (_dir, store) = hooks_test_store();
        let mut run = rimz::store::run::RunRecord::new(
            store.paths().workspace_id.clone(),
            rimz::ids::AgentKind::new_unchecked("antigravity"),
            rimz::agents::PermissionMode::Auto,
            "task".into(),
            "/tmp/hooks-test".into(),
        );
        run.subagent = subagent;
        run.status = RunStatus::Running;
        run.agent_id = Some("child".into());
        rimz::harness::run::create(store.paths(), &run).unwrap();
        let env =
            std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
        let idle = || serde_json::json!({"agent_state": "idle"});
        start_antigravity_turn(&store, "child");
        let continue_id = queue_antigravity_continue(&store, "child", true);
        assert!(antigravity_row(&store, "child").ends_turn_for_rimz(jiff::Timestamp::now()));

        feed_antigravity_statusline_in(&store, "child", idle(), &env);
        assert!(
            matches!(
                antigravity_signals(&store, "child").last(),
                Some(LifecycleSignal::TurnEnded { errored: false, .. })
            ),
            "{:?}",
            antigravity_signals(&store, "child")
        );
        assert!(
            antigravity_continue_owed(&store, "child"),
            "subagent {subagent}"
        );
        let parked = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert_eq!(
            (parked.status, parked.parked_on, parked.interrupted_at),
            (RunStatus::Running, Some(ParkCause::SoftCompact), None),
            "subagent {subagent}"
        );

        store
            .cancel_message(&continue_id, "main", "test closes the debt")
            .unwrap();
        start_antigravity_turn(&store, "child");
        assert!(!antigravity_row(&store, "child").ends_turn_for_rimz(jiff::Timestamp::now()));
        let frames = feed_antigravity_statusline_in(&store, "child", idle(), &env);
        assert!(matches!(
            antigravity_signals(&store, "child").last(),
            Some(LifecycleSignal::TurnInterrupted { .. })
        ));
        let stopped = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        if subagent {
            assert_eq!(
                (stopped.status, stopped.interrupted_at),
                (RunStatus::Running, Some(frames[0].ts))
            );
        } else {
            assert_eq!(stopped.status, RunStatus::Canceled);
        }
    }
}

#[test]
fn antigravity_quota_stop_keeps_subagent_run_open_and_survives_statusline() {
    use rimz::store::run::{LimitHold, ParkCause, ReportTo, RunStatus};
    use rimz::transcript::TranscriptKind;

    const CAPTURED_QUOTA_ERROR: &str = "generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 125h15m30s.: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 125h15m30s.";

    let (_dir, store) = hooks_test_store();
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();

    // 1. Admitted subagent run stays open on captured quota Stop, clears interrupt/park stamps,
    //    records an Error transcript entry, and survives a statusline push reading Paused.
    let mut run = create_antigravity_child_run(&store, "agy-child");
    let t0 = jiff::Timestamp::now();
    run.timeout = Some(std::time::Duration::from_secs(1800));
    run.deadline_at = Some(t0 + std::time::Duration::from_secs(1800));
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let run_env =
        std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);

    let mut start = antigravity_payload("agy-child");
    start["invocationNum"] = serde_json::json!(0);
    feed_antigravity_in(
        &store,
        adapter,
        "PreInvocation",
        start.clone(),
        &run_env,
        t0,
    );

    // Stamped after the turn start, so only the Stop can clear them.
    let mut started = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    started.interrupted_at = Some(t0 + std::time::Duration::from_secs(1));
    started.parked_at = Some(t0 + std::time::Duration::from_secs(1));
    started.parked_on = Some(ParkCause::Message);
    rimz::harness::run::create(store.paths(), &started).unwrap();
    let t1 = t0 + std::time::Duration::from_secs(2);
    let mut quota_stop = antigravity_payload("agy-child");
    quota_stop["terminationReason"] = serde_json::json!("ERROR");
    quota_stop["fullyIdle"] = serde_json::json!(true);
    quota_stop["error"] = serde_json::json!(CAPTURED_QUOTA_ERROR);
    feed_antigravity_in(&store, adapter, "Stop", quota_stop.clone(), &run_env, t1);

    let after_stop = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        after_stop.status,
        RunStatus::Running,
        "quota Stop keeps admitted subagent run open"
    );
    assert_eq!(after_stop.completed_at, None);
    assert_eq!(
        after_stop.limit_failure, None,
        "the hold wins over the stop's typed limit"
    );
    assert_eq!(after_stop.interrupted_at, None);
    assert_eq!(after_stop.parked_at, None);
    assert_eq!(after_stop.parked_on, None);

    let entries = rimz::transcript::read_all(store.paths()).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.entry == TranscriptKind::Error
                && entry.agent_id.as_str() == "agy-child"
                && entry.text.contains("Individual quota reached")),
        "errored Antigravity Stop with a marker appends an Error transcript entry"
    );

    // Statusline push keeps the marker and its stated refill, stamps model, and the row reads
    // Paused.
    let stated_refill =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "agy-child")
            .and_then(|record| record.context.turn_error)
            .and_then(|marker| marker.refill_at);
    assert!(stated_refill.is_some(), "the quota Stop states its refill");
    feed_antigravity_statusline_in(
        &store,
        "agy-child",
        serde_json::json!({
            "agent_state": "idle",
            "model": { "id": "gemini-4-neon-high" }
        }),
        &run_env,
    );
    let sidecar =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "agy-child")
            .expect("sidecar present after statusline push");
    let marker = sidecar
        .context
        .turn_error
        .as_ref()
        .expect("turn_error survives statusline push");
    assert_eq!(marker.class, rimz::agents::TurnErrorClass::PausedRateLimit);
    assert_eq!(marker.model.as_deref(), Some("gemini-4-neon-high"));
    assert_eq!(
        marker.refill_at, stated_refill,
        "the stated refill survives the statusline push"
    );
    let mut row = antigravity_row(&store, "agy-child");
    rimz::store::agent_context::attach_child_display_context(
        store.runtime_paths(),
        std::iter::once(&mut row),
    );
    assert_eq!(
        row.effective_status(jiff::Timestamp::now()),
        rimz::agents::AgentStatus::Paused,
        "card reads Paused after statusline push"
    );

    // A second limit Stop ends a hold claimed since its turn started, and opens a new park.
    let t2 = t1 + std::time::Duration::from_secs(300);
    feed_antigravity_in(&store, adapter, "PreInvocation", start, &run_env, t2);
    let held_at = t2 + std::time::Duration::from_secs(1);
    let hold = LimitHold {
        activity: held_at,
        since: held_at,
        until: held_at + std::time::Duration::from_secs(3600),
    };
    assert!(rimz::harness::run::claim_limit_hold(store.paths(), &run.run_id, hold).unwrap());
    let t3 = held_at + std::time::Duration::from_secs(1);
    feed_antigravity_in(&store, adapter, "Stop", quota_stop.clone(), &run_env, t3);
    let after_second = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(after_second.status, RunStatus::Running);
    assert_eq!(
        after_second.limit_hold, None,
        "a second limit Stop ends the older hold"
    );

    // 2. Non-limit error settles Failed; a quota stop holds a ReportTo::Nobody run too.
    let non_limit_run = create_antigravity_child_run(&store, "agy-non-limit");
    let non_limit_env = std::collections::BTreeMap::from([(
        "RIMZ_RUN_ID".to_owned(),
        non_limit_run.run_id.to_string(),
    )]);
    let mut non_limit_stop = antigravity_payload("agy-non-limit");
    non_limit_stop["terminationReason"] = serde_json::json!("ERROR");
    non_limit_stop["fullyIdle"] = serde_json::json!(true);
    non_limit_stop["error"] = serde_json::json!("invalid tool schema");
    feed_antigravity_in(&store, adapter, "Stop", non_limit_stop, &non_limit_env, t3);
    assert_eq!(
        rimz::harness::run::load(store.paths(), &non_limit_run.run_id)
            .unwrap()
            .status,
        RunStatus::Failed,
        "non-limit error settles Failed"
    );

    let mut nobody_run = create_antigravity_child_run(&store, "agy-nobody");
    nobody_run.report_to = ReportTo::Nobody;
    rimz::harness::run::create(store.paths(), &nobody_run).unwrap();
    let nobody_env = std::collections::BTreeMap::from([(
        "RIMZ_RUN_ID".to_owned(),
        nobody_run.run_id.to_string(),
    )]);
    let mut nobody_stop = quota_stop;
    nobody_stop["conversationId"] = serde_json::json!("agy-nobody");
    feed_antigravity_in(&store, adapter, "Stop", nobody_stop, &nobody_env, t3);
    let nobody_settled = rimz::harness::run::load(store.paths(), &nobody_run.run_id).unwrap();
    assert_eq!(
        (
            nobody_settled.status,
            nobody_settled.limit_failure.map(|failure| failure.cause)
        ),
        (RunStatus::Running, None),
        "run with ReportTo::Nobody stays open with no typed limit"
    );

    // 3. Provider-native Antigravity child's quota Stop writes no marker to either sidecar.
    let provider = Box::leak(Box::new(CorrelationTestAdapter::default()));
    let corr_adapter = hook_definition(&*provider);
    let mut root = antigravity_payload("root");
    root["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &corr_adapter, "PreInvocation", root);
    let mut native_child = antigravity_payload("child-clean");
    native_child["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, &corr_adapter, "PreInvocation", native_child.clone());
    assert_eq!(
        antigravity_row(&store, "child-clean")
            .parent_agent_id
            .as_deref(),
        Some("root")
    );
    native_child["terminationReason"] = serde_json::json!("ERROR");
    native_child["fullyIdle"] = serde_json::json!(true);
    native_child["error"] = serde_json::json!(CAPTURED_QUOTA_ERROR);
    feed_antigravity(&store, &corr_adapter, "Stop", native_child);
    for id in ["root", "child-clean"] {
        let marker = rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", id)
            .and_then(|record| record.context.turn_error);
        assert_eq!(
            marker, None,
            "{id}: a provider-native child's quota Stop writes no marker"
        );
    }
}

#[test]
fn an_antigravity_statusline_appends_one_rest_frame_only_when_it_reports_rest() {
    let (_dir, store) = hooks_test_store();
    start_antigravity_turn(&store, "working");
    let rows = rimz::testkit::rollup_rows_materialized();
    let feed = |fields| {
        let (payload, observation) = observe_antigravity_statusline("working", fields);
        let observed_at = observation.context.observed_at;
        let from = ingress_len(&store);
        persist_antigravity_statusline(
            &store,
            &payload,
            observation,
            &std::collections::BTreeMap::new(),
        );
        let (frames, _) = rimz::store::ingress::read_from_offset(store.paths(), from).unwrap();
        (
            frames
                .into_iter()
                .map(|(frame, _)| frame)
                .collect::<Vec<_>>(),
            observed_at,
        )
    };
    let (working, _) = feed(serde_json::json!({"agent_state": "working"}));
    let (background, _) = feed(serde_json::json!({"agent_state": "idle", "task_count": 1}));
    let (rest, observed_at) = feed(serde_json::json!({"agent_state": "idle"}));
    assert_eq!([working.len(), background.len()], [0, 0]);
    assert_eq!(
        rest.iter()
            .map(|frame| (frame.source.as_str(), frame.event.as_deref(), frame.ts))
            .collect::<Vec<_>>(),
        [(
            "antigravity",
            Some(rimz::agents::PROVIDER_REST_EVENT),
            observed_at
        )]
    );
    assert_eq!(stored_settle(&store, "working"), None);
    assert_eq!(
        rimz::testkit::rollup_rows_materialized(),
        rows,
        "the statusline reads no row"
    );

    // A failed append still stores the context.
    let (_dir, store) = hooks_test_store();
    std::fs::create_dir_all(&store.paths().hook_ingress_log).unwrap();
    let (payload, observation) =
        observe_antigravity_statusline("unlogged", serde_json::json!({"agent_state": "idle"}));
    persist_antigravity_statusline(
        &store,
        &payload,
        observation,
        &std::collections::BTreeMap::new(),
    );
    assert!(
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "unlogged")
            .is_some()
    );
}

#[test]
fn antigravity_statusline_permission_edges_open_dedup_close_and_preserve_existing_closes() {
    use rimz::agents::{AgentStatus, AskKind, PROVIDER_PERMISSION_ASK_EVENT, PermissionMode};

    // 1. Open on absent -> true, dedup on duplicate true, close on true -> absent (working).
    let (_dir, store) = hooks_test_store();
    let agent_id = "perm-edges";
    start_antigravity_turn(&store, agent_id);
    let base = antigravity_row(&store, agent_id).last_activity;
    let env = std::collections::BTreeMap::new();

    // Baseline working frame appends nothing.
    let t0 = base + jiff::SignedDuration::from_secs(1);
    let initial = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &env,
        t0,
    );
    assert!(initial.is_empty());

    // Absent -> true opens one keyless permission ask stamped at frame time with Auto proof.
    let t1 = base + jiff::SignedDuration::from_secs(2);
    let opened = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t1,
    );
    assert_eq!(opened.len(), 1);
    assert_eq!(
        opened[0].event.as_deref(),
        Some(PROVIDER_PERMISSION_ASK_EVENT)
    );
    assert_eq!(opened[0].ts, t1);
    let waiting = antigravity_row(&store, agent_id);
    assert_eq!(waiting.status, AgentStatus::Waiting);
    let ask = waiting.open_ask.as_ref().expect("open permission ask");
    assert_eq!(ask.kind, AskKind::Permission);
    assert_eq!(ask.native_key, None);
    assert_eq!(ask.detail, None);
    assert_eq!(ask.granted_mode, Some(PermissionMode::Auto));
    assert_eq!(ask.since, t1);
    let first_ask_id = ask.id.clone();

    // `rimz answer` / `read_open_ask` routes through the shared shell offer.
    let detail = rimz::agents::read_open_ask(store.paths(), &waiting, None)
        .unwrap()
        .expect("ask detail");
    assert_eq!(detail.route, rimz::agents::AskRoute::Shell);
    assert_eq!(detail.pane_actions, Some("deny and persistent grants"));
    assert_eq!(detail.questions.len(), 1);
    assert_eq!(detail.questions[0].options.len(), 1);
    assert_eq!(detail.questions[0].options[0].label, "allow");

    // Duplicate true payload appends nothing; ask keeps its AskId and `since`.
    let t2 = base + jiff::SignedDuration::from_secs(3);
    let dup = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t2,
    );
    assert!(
        dup.is_empty(),
        "duplicate true must append no ingress frame"
    );
    let still_waiting = antigravity_row(&store, agent_id);
    let still_ask = still_waiting.open_ask.as_ref().expect("ask stays open");
    assert_eq!(still_ask.id, first_ask_id);
    assert_eq!(still_ask.since, t1);

    // True -> absent while working closes the ask via AskResolved without ending the turn.
    let t3 = base + jiff::SignedDuration::from_secs(4);
    let closed = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &env,
        t3,
    );
    assert_eq!(closed.len(), 1);
    assert_eq!(
        closed[0].event.as_deref(),
        Some(PROVIDER_PERMISSION_ASK_EVENT)
    );
    let running = antigravity_row(&store, agent_id);
    assert_eq!(running.status, AgentStatus::Running);
    assert_eq!(running.open_ask, None);
    assert_eq!(running.turn_ended_at, None);
    assert_eq!(
        antigravity_signals(&store, agent_id).last(),
        Some(&LifecycleSignal::AskResolved { native_key: None })
    );

    // 2. Non-auto cycle_mode never reads as Auto, even if the seat launched in AutoApprove.
    let (_dir2, store2) = hooks_test_store();
    let non_auto_id = "perm-non-auto";
    let mut start = antigravity_payload(non_auto_id);
    start["invocationNum"] = serde_json::json!(0);
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    feed_antigravity(&store2, adapter, "PreInvocation", start);
    let base2 = antigravity_row(&store2, non_auto_id).last_activity;
    let opened_non_auto = feed_antigravity_statusline_at(
        &store2,
        non_auto_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "accept-edits",
            "tool_confirmation_pending": true,
        }),
        &env,
        base2 + jiff::SignedDuration::from_secs(1),
    );
    assert_eq!(opened_non_auto.len(), 1);
    let mut non_auto_row = antigravity_row(&store2, non_auto_id);
    non_auto_row.mode = Some(PermissionMode::AutoApprove);
    assert_eq!(
        non_auto_row.open_ask.as_ref().unwrap().granted_mode,
        None,
        "non-auto cycle_mode must not stamp granted_mode Auto"
    );
    assert_eq!(
        rimz::harness::auto_approve::eligible_permission_ask(&non_auto_row),
        None
    );

    // 3. Existing closes keep working: PostToolUse (keyless ToolUsed) closes the ask.
    let mut post_tool = antigravity_payload(non_auto_id);
    post_tool["toolCall"] = serde_json::json!({"name": "run_command"});
    feed_antigravity(&store2, adapter, "PostToolUse:mutating", post_tool);
    let after_tool = antigravity_row(&store2, non_auto_id);
    assert_eq!(after_tool.status, AgentStatus::Running);
    assert_eq!(after_tool.open_ask, None);
}

#[test]
fn antigravity_unrelated_post_tool_use_does_not_close_keyed_permission_ask() {
    use std::io::Write as _;

    use rimz::agents::{AgentStatus, AskKind, PermissionMode};

    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    let agent_id = "agy-trap-512";
    let task_512 = format!("{agent_id}/task-512");
    let transcript_path = home
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join(agent_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
    let initial_transcript = format!(
        "{}\n{}\n",
        serde_json::json!({
            "step_index": 512,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "RUNNING",
            "created_at": "2026-12-12T00:00:01Z",
            "content": "background task running"
        }),
        serde_json::json!({
            "step_index": 523,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-12T00:00:05Z",
            "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "cargo xtask check"}},
                {"name": "mcp_rimz_tools_lsp", "args": {}}
            ]
        }),
    );
    std::fs::write(&transcript_path, initial_transcript).unwrap();

    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();

    start_antigravity_turn(&store, agent_id);
    park_antigravity_with_shell(&store, agent_id, &task_512, "sleep 60");
    start_antigravity_turn(&store, agent_id);
    let before = antigravity_row(&store, agent_id);
    assert!(
        before
            .background_shells
            .iter()
            .any(|shell| shell.id == task_512)
    );
    let base = before.last_activity;

    let t1 = base + jiff::SignedDuration::from_secs(1);
    let opened = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t1,
    );
    assert_eq!(opened.len(), 1);
    let waiting = antigravity_row(&store, agent_id);
    assert_eq!(waiting.status, AgentStatus::Waiting);
    let open_ask = waiting.open_ask.as_ref().expect("open permission ask");
    assert_eq!(open_ask.kind, AskKind::Permission);
    assert_eq!(open_ask.granted_mode, Some(PermissionMode::Auto));
    let ask_id = open_ask.id.clone();
    let opened_key = open_ask.native_key.clone();

    let t2 = base + jiff::SignedDuration::from_secs(2);
    let mut sibling_post = antigravity_payload(agent_id);
    sibling_post["stepIdx"] = serde_json::json!(512);
    sibling_post["toolCall"] = serde_json::json!({"name": "run_command"});
    feed_antigravity_in(
        &store,
        adapter,
        "PostToolUse:mutating",
        sibling_post,
        &env,
        t2,
    );
    let after_sibling = antigravity_row(&store, agent_id);
    assert_eq!(
        after_sibling.status,
        AgentStatus::Waiting,
        "unrelated PostToolUse at stepIdx 512 must leave the open permission ask Waiting"
    );
    let still_open = after_sibling
        .open_ask
        .as_ref()
        .expect("permission ask must remain open after stepIdx 512 PostToolUse");
    assert_eq!(still_open.id, ask_id);
    assert!(
        after_sibling
            .background_shells
            .iter()
            .all(|shell| shell.id != task_512),
        "task-512 must be retired from background_shells when its PostToolUse arrives"
    );
    let expected_key = format!("{agent_id}:step:524");
    assert_eq!(opened_key.as_deref(), Some(expected_key.as_str()));
    assert_eq!(
        still_open.native_key.as_deref(),
        Some(expected_key.as_str())
    );

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript_path)
        .unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({
            "step_index": 524,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "created_at": "2026-12-12T00:00:08Z",
            "content": "command finished"
        })
    )
    .unwrap();
    drop(file);

    let t3 = base + jiff::SignedDuration::from_secs(3);
    let mut matching_post = antigravity_payload(agent_id);
    matching_post["stepIdx"] = serde_json::json!(524);
    matching_post["toolCall"] = serde_json::json!({"name": "run_command"});
    feed_antigravity_in(
        &store,
        adapter,
        "PostToolUse:mutating",
        matching_post,
        &env,
        t3,
    );
    let after_match = antigravity_row(&store, agent_id);
    assert_eq!(after_match.status, AgentStatus::Running);
    assert_eq!(after_match.open_ask, None);
}

#[test]
fn antigravity_missed_statusline_clear_releases_keyed_ask_on_later_sibling_post_tool_use() {
    use std::io::Write as _;

    use rimz::agents::AgentStatus;

    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    let agent_id = "agy-missed-clear";
    let transcript_path = home
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join(agent_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript_path,
        format!(
            "{}\n",
            serde_json::json!({
                "step_index": 523,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-12-12T00:00:05Z",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "echo hi"}},
                    {"name": "run_command", "args": {"CommandLine": "echo next"}}
                ]
            })
        ),
    )
    .unwrap();

    let env =
        std::collections::BTreeMap::from([("HOME".to_owned(), home.path().display().to_string())]);
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();

    start_antigravity_turn(&store, agent_id);
    let base = antigravity_row(&store, agent_id).last_activity;

    let t1 = base + jiff::SignedDuration::from_secs(1);
    feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t1,
    );
    let waiting = antigravity_row(&store, agent_id);
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert_eq!(
        waiting
            .open_ask
            .as_ref()
            .and_then(|ask| ask.native_key.as_deref()),
        Some("agy-missed-clear:step:524")
    );

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript_path)
        .unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({
            "step_index": 524,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "created_at": "2026-12-12T00:00:08Z",
            "content": "approved and done"
        })
    )
    .unwrap();
    drop(file);

    let t2 = base + jiff::SignedDuration::from_secs(2);
    let mut later_sibling = antigravity_payload(agent_id);
    later_sibling["stepIdx"] = serde_json::json!(525);
    later_sibling["toolCall"] = serde_json::json!({"name": "run_command"});
    feed_antigravity_in(
        &store,
        adapter,
        "PostToolUse:mutating",
        later_sibling,
        &env,
        t2,
    );

    let released = antigravity_row(&store, agent_id);
    assert_eq!(released.status, AgentStatus::Running);
    assert_eq!(released.open_ask, None);
}

#[test]
fn antigravity_clear_with_rest_emits_only_rest_so_equal_timestamp_ask_resolved_does_not_block_turn_interrupted()
 {
    use rimz::agents::{AgentStatus, PROVIDER_REST_EVENT};

    let (_dir, store) = hooks_test_store();
    let esc_id = "perm-esc";
    let env = std::collections::BTreeMap::new();
    start_antigravity_turn(&store, esc_id);
    let base = antigravity_row(&store, esc_id).last_activity;
    let open_esc = feed_antigravity_statusline_at(
        &store,
        esc_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        base + jiff::SignedDuration::from_secs(1),
    );
    assert_eq!(open_esc.len(), 1);
    assert_eq!(antigravity_row(&store, esc_id).status, AgentStatus::Waiting);

    let esc_frames = feed_antigravity_statusline_at(
        &store,
        esc_id,
        serde_json::json!({"agent_state": "idle", "cycle_mode": "auto"}),
        &env,
        base + jiff::SignedDuration::from_secs(3),
    );
    assert_eq!(
        esc_frames
            .iter()
            .map(|frame| frame.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_REST_EVENT)],
        "simultaneous clear + idle sends rest report so TurnInterrupted closes both ask and turn"
    );
    let after_esc = antigravity_row(&store, esc_id);
    assert_eq!(after_esc.status, AgentStatus::Idle);
    assert_eq!(after_esc.open_ask, None);
    assert_eq!(
        antigravity_signals(&store, esc_id).last(),
        Some(&LifecycleSignal::TurnInterrupted { turn_id: None })
    );
}

#[test]
fn antigravity_permission_ask_open_after_close_post_tool_or_stop_opens_no_ask() {
    use rimz::agents::{AgentStatus, PROVIDER_PERMISSION_ASK_EVENT};

    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let env = std::collections::BTreeMap::new();

    // 1. Close edge drained before a late open at an earlier instant opens no ask.
    let (_dir, store) = hooks_test_store();
    let close_first_id = "late-open-after-close";
    start_antigravity_turn(&store, close_first_id);
    let base = antigravity_row(&store, close_first_id).last_activity;
    let t1 = base + jiff::SignedDuration::from_secs(1);
    let t2 = base + jiff::SignedDuration::from_secs(2);
    feed_antigravity_in(
        &store,
        adapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        serde_json::json!({
            "conversation_id": close_first_id,
            "agent_state": "working",
            "cycle_mode": "auto",
        }),
        &env,
        t2,
    );
    feed_antigravity_in(
        &store,
        adapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        serde_json::json!({
            "conversation_id": close_first_id,
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t1,
    );
    let row = antigravity_row(&store, close_first_id);
    assert_eq!(row.status, AgentStatus::Running);
    assert_eq!(row.open_ask, None);

    // 2. Late open drained after the tool's PostToolUse (older or equal instant) opens no ask.
    let (_dir2, store2) = hooks_test_store();
    let post_tool_id = "late-open-after-tool";
    start_antigravity_turn(&store2, post_tool_id);
    let base2 = antigravity_row(&store2, post_tool_id).last_activity;
    let t_open = base2 + jiff::SignedDuration::from_secs(1);
    let t_tool = base2 + jiff::SignedDuration::from_secs(2);
    let mut post_tool = antigravity_payload(post_tool_id);
    post_tool["toolCall"] = serde_json::json!({"name": "run_command"});
    feed_antigravity_in(
        &store2,
        adapter,
        "PostToolUse:mutating",
        post_tool,
        &env,
        t_tool,
    );
    for stale_at in [t_open, t_tool] {
        feed_antigravity_in(
            &store2,
            adapter,
            PROVIDER_PERMISSION_ASK_EVENT,
            serde_json::json!({
                "conversation_id": post_tool_id,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
            &env,
            stale_at,
        );
    }
    let after_tool = antigravity_row(&store2, post_tool_id);
    assert_eq!(after_tool.status, AgentStatus::Running);
    assert_eq!(after_tool.open_ask, None);
    assert_eq!(after_tool.last_activity, t_tool);

    // 3. Late open after Stop (even at a newer instant) opens no ask on a finished row.
    let (_dir3, store3) = hooks_test_store();
    let stopped_id = "late-open-after-stop";
    start_antigravity_turn(&store3, stopped_id);
    let base3 = antigravity_row(&store3, stopped_id).last_activity;
    let t_stop = base3 + jiff::SignedDuration::from_secs(2);
    let mut stop = antigravity_payload(stopped_id);
    stop["fullyIdle"] = serde_json::json!(true);
    stop["terminationReason"] = serde_json::json!("STOP");
    feed_antigravity_in(&store3, adapter, "Stop", stop, &env, t_stop);
    for at in [
        base3 + jiff::SignedDuration::from_secs(1),
        base3 + jiff::SignedDuration::from_secs(3),
    ] {
        feed_antigravity_in(
            &store3,
            adapter,
            PROVIDER_PERMISSION_ASK_EVENT,
            serde_json::json!({
                "conversation_id": stopped_id,
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
            &env,
            at,
        );
    }
    let after_stop = antigravity_row(&store3, stopped_id);
    assert_eq!(after_stop.status, AgentStatus::Success);
    assert_eq!(after_stop.open_ask, None);
    assert_eq!(after_stop.last_activity, t_stop);

    // 4. Open for a session with no durable row in a turn opens nothing.
    feed_antigravity_in(
        &store3,
        adapter,
        PROVIDER_PERMISSION_ASK_EVENT,
        serde_json::json!({
            "conversation_id": "unseen-session",
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        base3 + jiff::SignedDuration::from_secs(4),
    );
    assert!(
        store3
            .snapshot()
            .unwrap()
            .agents
            .iter()
            .all(|agent| agent.agent_id != "unseen-session")
    );
}

#[test]
fn antigravity_older_statusline_observation_emits_no_permission_edge_or_flag_change() {
    use rimz::agents::AgentStatus;

    let (_dir, store) = hooks_test_store();
    let agent_id = "older-obs";
    let env = std::collections::BTreeMap::new();
    start_antigravity_turn(&store, agent_id);
    let base = antigravity_row(&store, agent_id).last_activity;
    let t1 = base + jiff::SignedDuration::from_secs(1);
    let t2 = base + jiff::SignedDuration::from_secs(2);
    let t3 = base + jiff::SignedDuration::from_secs(3);

    // Newer clear (t2) lands first; older open (t1) must emit no frame and leave the flag false.
    let newer_clear = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &env,
        t2,
    );
    assert!(newer_clear.is_empty());

    let older_open = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t1,
    );
    assert!(
        older_open.is_empty(),
        "older observation must emit no permission edge"
    );
    let row = antigravity_row(&store, agent_id);
    assert_eq!(row.status, AgentStatus::Running);
    assert_eq!(row.open_ask, None);
    let stored =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", agent_id)
            .unwrap();
    assert_eq!(stored.rich_observed_at, Some(t2));
    assert_eq!(
        serde_json::to_value(&stored)
            .unwrap()
            .get("permission_ask_pending"),
        None,
        "older open must not flip permission_ask_pending true"
    );

    // Newer open (t3) opens the ask; an older clear (t2) must emit no close and keep it open.
    let real_open = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t3,
    );
    assert_eq!(real_open.len(), 1);
    assert_eq!(
        antigravity_row(&store, agent_id).status,
        AgentStatus::Waiting
    );

    let older_clear = feed_antigravity_statusline_at(
        &store,
        agent_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &env,
        t2,
    );
    assert!(
        older_clear.is_empty(),
        "older clear must emit no close edge"
    );
    assert_eq!(
        antigravity_row(&store, agent_id).status,
        AgentStatus::Waiting
    );
    let stored_after =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", agent_id)
            .unwrap();
    assert_eq!(
        serde_json::to_value(&stored_after)
            .unwrap()
            .get("permission_ask_pending"),
        Some(&serde_json::json!(true)),
        "older clear must not clear permission_ask_pending"
    );
}

#[test]
fn antigravity_failed_permission_append_preserves_sidecar_flag_so_next_feed_retries() {
    use rimz::agents::{AgentStatus, PROVIDER_PERMISSION_ASK_EVENT};

    let env = std::collections::BTreeMap::new();
    let failing_env = std::collections::BTreeMap::from([(
        rimz::config::Isolation::ENV.to_owned(),
        "scoped".to_owned(),
    )]);

    // 1. Failed open keeps flag false; next open feed retries and opens the ask.
    let (_dir, store) = hooks_test_store();
    let open_id = "retry-open";
    start_antigravity_turn(&store, open_id);
    let base = antigravity_row(&store, open_id).last_activity;
    let t1 = base + jiff::SignedDuration::from_secs(1);
    let t2 = base + jiff::SignedDuration::from_secs(2);

    std::fs::create_dir_all(&store.paths().hook_ingress_log).unwrap();
    let (payload, mut obs) = observe_antigravity_statusline(
        open_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
    );
    obs.context.observed_at = t1;
    persist_antigravity_statusline(&store, &payload, obs, &env);
    let stored =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", open_id)
            .expect("context stays written on failed append");
    assert_eq!(
        serde_json::to_value(&stored)
            .unwrap()
            .get("permission_ask_pending"),
        None,
        "failed open must leave permission_ask_pending false"
    );

    std::fs::remove_dir(&store.paths().hook_ingress_log).unwrap();
    let retried_open = feed_antigravity_statusline_at(
        &store,
        open_id,
        serde_json::json!({
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t2,
    );
    assert_eq!(retried_open.len(), 1);
    assert_eq!(
        retried_open[0].event.as_deref(),
        Some(PROVIDER_PERMISSION_ASK_EVENT)
    );
    let waiting = antigravity_row(&store, open_id);
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert!(waiting.open_ask.is_some());

    // 2. Failed close keeps flag true; next clear feed retries and closes the ask.
    let t3 = base + jiff::SignedDuration::from_secs(3);
    let t4 = base + jiff::SignedDuration::from_secs(4);
    let failed_close = feed_antigravity_statusline_at(
        &store,
        open_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &failing_env,
        t3,
    );
    assert!(failed_close.is_empty());
    let stored_mid =
        rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", open_id)
            .unwrap();
    assert_eq!(
        serde_json::to_value(&stored_mid)
            .unwrap()
            .get("permission_ask_pending"),
        Some(&serde_json::json!(true)),
        "failed close must keep permission_ask_pending true"
    );
    assert_eq!(
        antigravity_row(&store, open_id).status,
        AgentStatus::Waiting
    );

    let retried_close = feed_antigravity_statusline_at(
        &store,
        open_id,
        serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        &env,
        t4,
    );
    assert_eq!(retried_close.len(), 1);
    assert_eq!(
        retried_close[0].event.as_deref(),
        Some(PROVIDER_PERMISSION_ASK_EVENT)
    );
    let closed = antigravity_row(&store, open_id);
    assert_eq!(closed.status, AgentStatus::Running);
    assert_eq!(closed.open_ask, None);
}

#[test]
fn antigravity_overlapping_permission_feeds_serialize_under_sidecar_lock_in_decision_order() {
    use rimz::agents::{AgentStatus, PROVIDER_PERMISSION_ASK_EVENT};

    let (_dir, store) = hooks_test_store();
    let agent_id = "overlap-feeds";
    start_antigravity_turn(&store, agent_id);
    let base = antigravity_row(&store, agent_id).last_activity;
    let t1 = base + jiff::SignedDuration::from_secs(1);
    let t2 = base + jiff::SignedDuration::from_secs(2);
    let from = ingress_len(&store);

    let ingress_lock =
        rimz::disk::lock::WorkspaceLock::acquire(&store.paths().hook_ingress_lock).unwrap();

    let open_paths = store.paths().clone();
    let open_runtime = store.runtime_paths().clone();
    let open_thread = std::thread::spawn(move || {
        let store = rimz::Store::open(open_paths, open_runtime).unwrap();
        let (payload, mut obs) = observe_antigravity_statusline(
            agent_id,
            serde_json::json!({
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
        );
        obs.context.observed_at = t1;
        persist_antigravity_statusline(&store, &payload, obs, &std::collections::BTreeMap::new());
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut sidecar_lock_held = false;
    let mut sidecar_already_pending = false;
    while std::time::Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&store.runtime_paths().locks_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("ctx.") && name.ends_with(".lock"))
                    && let Ok(file) = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&path)
                {
                    match file.try_lock() {
                        Err(std::fs::TryLockError::WouldBlock) => {
                            sidecar_lock_held = true;
                            break;
                        }
                        Ok(()) => {
                            let _ = file.unlock();
                        }
                        Err(_) => {}
                    }
                }
            }
        }
        if rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", agent_id)
            .is_some_and(|record| {
                serde_json::to_value(&record)
                    .unwrap()
                    .get("permission_ask_pending")
                    == Some(&serde_json::json!(true))
            })
        {
            sidecar_already_pending = true;
            break;
        }
        if sidecar_lock_held {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    let close_paths = store.paths().clone();
    let close_runtime = store.runtime_paths().clone();
    let close_thread = std::thread::spawn(move || {
        let store = rimz::Store::open(close_paths, close_runtime).unwrap();
        let (payload, mut obs) = observe_antigravity_statusline(
            agent_id,
            serde_json::json!({"agent_state": "working", "cycle_mode": "auto"}),
        );
        obs.context.observed_at = t2;
        persist_antigravity_statusline(&store, &payload, obs, &std::collections::BTreeMap::new());
    });

    drop(ingress_lock);
    open_thread.join().unwrap();
    close_thread.join().unwrap();

    assert!(
        sidecar_lock_held && !sidecar_already_pending,
        "permission edge decision and ingress append must run atomically under the sidecar lock (lock_held={sidecar_lock_held}, already_pending={sidecar_already_pending})"
    );
    let frames = apply_antigravity_frames_from(&store, from);
    assert_eq!(
        frames
            .iter()
            .map(|frame| (frame.event.as_deref(), frame.ts))
            .collect::<Vec<_>>(),
        vec![
            (Some(PROVIDER_PERMISSION_ASK_EVENT), t1),
            (Some(PROVIDER_PERMISSION_ASK_EVENT), t2),
        ],
        "overlapping open and close feeds must append in decision order"
    );
    let row = antigravity_row(&store, agent_id);
    assert_eq!(row.status, AgentStatus::Running);
    assert_eq!(row.open_ask, None);
}

#[test]
fn antigravity_1_5_28_relay_active_subagent_and_option_4_two_frame_cancel() {
    use rimz::agents::{
        AgentStatus, AskKind, PROVIDER_PERMISSION_ASK_EVENT, PROVIDER_REST_EVENT, PermissionMode,
        TurnPhase, TurnSettleOutcome,
    };

    let env = std::collections::BTreeMap::new();
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let row_with_context = |store: &rimz::Store, id: &str| {
        let mut row = antigravity_row(store, id);
        row.context =
            rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", id)
                .map(|record| record.context);
        row
    };

    // 1. agy 1.5.28 relayed subagent confirmation on a parked root opens no durable
    // ask, offers no shell answer or delayed press, keeps display-only NativeWait,
    // and the idle clearing frame records no TurnInterrupted on the parked root.
    let (_dir, store) = hooks_test_store();
    let relay_id = "relay-1-5-28";
    start_antigravity_turn(&store, relay_id);
    let mut invoke = antigravity_payload(relay_id);
    invoke["toolCall"] = serde_json::json!({"name": "invoke_subagent"});
    feed_antigravity(&store, adapter, "PostToolUse:observed", invoke);
    let mut parked_stop = antigravity_payload(relay_id);
    parked_stop["fullyIdle"] = serde_json::json!(false);
    parked_stop["terminationReason"] = serde_json::json!("NO_TOOL_CALL");
    feed_antigravity(&store, adapter, "Stop", parked_stop);
    let parked = antigravity_row(&store, relay_id);
    assert_eq!(
        (parked.status, parked.phase),
        (AgentStatus::Running, TurnPhase::Parked)
    );
    let base = parked.last_activity;

    // Root parked idle while child runs.
    let t1 = base + jiff::SignedDuration::from_secs(1);
    let pre_relay = feed_antigravity_statusline_at(
        &store,
        relay_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "run command", "model": "Gemini 4 Neon (Low)", "status": "running"}],
        }),
        &env,
        t1,
    );
    assert_eq!(
        pre_relay
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_REST_EVENT)]
    );
    let after_pre = row_with_context(&store, relay_id);
    assert_eq!(
        (after_pre.status, after_pre.phase),
        (AgentStatus::Running, TurnPhase::Parked)
    );
    assert_eq!(after_pre.effective_status(t1), AgentStatus::Success);

    // Relayed subagent confirmation sets tool_confirmation_pending: true on root.
    let t2 = base + jiff::SignedDuration::from_secs(2);
    let relay_open = feed_antigravity_statusline_at(
        &store,
        relay_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "run command", "model": "Gemini 4 Neon (Low)", "status": "waiting"}],
            "tool_confirmation_pending": true,
        }),
        &env,
        t2,
    );
    assert!(
        relay_open.is_empty(),
        "1.5.28 relay open frame must append no hook ingress frame"
    );
    let mut during_relay = row_with_context(&store, relay_id);
    assert_eq!(
        (during_relay.status, during_relay.phase),
        (AgentStatus::Running, TurnPhase::Parked),
        "durable root stays Running/Parked during relay"
    );
    assert_eq!(during_relay.open_ask, None);
    assert!(
        rimz::agents::read_open_ask(store.paths(), &during_relay, None)
            .unwrap()
            .is_none(),
        "relay offers no shell answer"
    );
    during_relay.mode = Some(PermissionMode::AutoApprove);
    assert_eq!(
        rimz::harness::auto_approve::eligible_permission_ask(&during_relay),
        None,
        "relay is never eligible for delayed auto-approve"
    );
    assert_eq!(
        during_relay
            .context
            .as_ref()
            .and_then(|c| c.settle)
            .map(|s| s.outcome),
        Some(TurnSettleOutcome::NativeWait)
    );
    assert_eq!(during_relay.effective_status(t2), AgentStatus::Waiting);
    assert!(during_relay.is_awaiting_input());

    // Duplicate relay open frame appends nothing (no spurious AskResolved).
    let t3 = base + jiff::SignedDuration::from_secs(3);
    let relay_dup = feed_antigravity_statusline_at(
        &store,
        relay_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "run command", "model": "Gemini 4 Neon (Low)", "status": "waiting"}],
            "tool_confirmation_pending": true,
        }),
        &env,
        t3,
    );
    assert!(
        relay_dup.is_empty(),
        "duplicate relay frame must append nothing"
    );

    // Clearing frame after Ctrl+K approves the child (idle, flag absent, child running).
    let t4 = base + jiff::SignedDuration::from_secs(4);
    let relay_clear = feed_antigravity_statusline_at(
        &store,
        relay_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "run command", "model": "Gemini 4 Neon (Low)", "status": "running"}],
        }),
        &env,
        t4,
    );
    assert_eq!(
        relay_clear
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_REST_EVENT)]
    );
    let after_clear = row_with_context(&store, relay_id);
    assert_eq!(
        (after_clear.status, after_clear.phase),
        (AgentStatus::Running, TurnPhase::Parked),
        "clearing frame must leave parked root Running/Parked without TurnInterrupted"
    );
    assert_eq!(after_clear.open_ask, None);
    assert_eq!(after_clear.context.as_ref().and_then(|c| c.settle), None);
    assert_eq!(after_clear.effective_status(t4), AgentStatus::Success);
    assert!(!after_clear.is_awaiting_input());
    assert!(
        !antigravity_signals(&store, relay_id)
            .iter()
            .any(|sig| matches!(sig, LifecycleSignal::TurnInterrupted { .. })),
        "relay clearing frame must record no TurnInterrupted on the parked root"
    );

    // Child finishes (`completed`), complete rest ends the parked turn cleanly.
    let t5 = base + jiff::SignedDuration::from_secs(5);
    let child_done = feed_antigravity_statusline_at(
        &store,
        relay_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "run command", "model": "Gemini 4 Neon (Low)", "status": "completed"}],
        }),
        &env,
        t5,
    );
    assert_eq!(
        child_done
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_REST_EVENT)]
    );
    let finished = row_with_context(&store, relay_id);
    assert_eq!(finished.status, AgentStatus::Success);
    assert_eq!(finished.phase, TurnPhase::Idle);

    // 2. Root card while a subagent is active opens no durable ask and its working clear
    // appends no spurious AskResolved; once the subagent completes, a root card opens normally.
    let (_dir2, store2) = hooks_test_store();
    let active_sub_id = "root-card-active-sub";
    start_antigravity_turn(&store2, active_sub_id);
    let base2 = antigravity_row(&store2, active_sub_id).last_activity;

    let t_open = base2 + jiff::SignedDuration::from_secs(1);
    let blocked = feed_antigravity_statusline_at(
        &store2,
        active_sub_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "worker", "status": "running"}],
            "tool_confirmation_pending": true,
        }),
        &env,
        t_open,
    );
    assert!(
        blocked.is_empty(),
        "root card with active subagent must append nothing"
    );
    let mut blocked_row = row_with_context(&store2, active_sub_id);
    assert_eq!(blocked_row.status, AgentStatus::Running);
    assert_eq!(blocked_row.open_ask, None);
    blocked_row.mode = Some(PermissionMode::AutoApprove);
    assert_eq!(
        rimz::harness::auto_approve::eligible_permission_ask(&blocked_row),
        None
    );
    assert_eq!(blocked_row.effective_status(t_open), AgentStatus::Waiting);

    let t_clear = base2 + jiff::SignedDuration::from_secs(2);
    let cleared = feed_antigravity_statusline_at(
        &store2,
        active_sub_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "working",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "worker", "status": "running"}],
        }),
        &env,
        t_clear,
    );
    assert!(
        cleared.is_empty(),
        "clearing a non-ask NativeWait must append no AskResolved frame"
    );
    assert_eq!(
        row_with_context(&store2, active_sub_id).effective_status(t_clear),
        AgentStatus::Running
    );

    // After the subagent completes, a root card opens a durable Auto-granted permission ask.
    let t_after = base2 + jiff::SignedDuration::from_secs(3);
    let opened = feed_antigravity_statusline_at(
        &store2,
        active_sub_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "subagents": [{"name": "self", "role": "worker", "status": "completed"}],
            "tool_confirmation_pending": true,
        }),
        &env,
        t_after,
    );
    assert_eq!(
        opened
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_PERMISSION_ASK_EVENT)]
    );
    let waiting = antigravity_row(&store2, active_sub_id);
    assert_eq!(waiting.status, AgentStatus::Waiting);
    let ask = waiting
        .open_ask
        .as_ref()
        .expect("root card after completed subagent opens ask");
    assert_eq!(ask.kind, AskKind::Permission);
    assert_eq!(ask.granted_mode, Some(PermissionMode::Auto));

    // 3. agy 1.5.28 option-4 two-frame cancel:
    // working without the flag closes the ask via AskResolved, then idle ends the turn via
    // TurnInterrupted.
    let (_dir3, store3) = hooks_test_store();
    let opt4_id = "option-4-cancel";
    start_antigravity_turn(&store3, opt4_id);
    let base3 = antigravity_row(&store3, opt4_id).last_activity;

    // Open root card.
    let t_opt_open = base3 + jiff::SignedDuration::from_secs(1);
    let opt_open = feed_antigravity_statusline_at(
        &store3,
        opt4_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "tool_use",
            "cycle_mode": "auto",
            "tool_confirmation_pending": true,
        }),
        &env,
        t_opt_open,
    );
    assert_eq!(
        opt_open
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_PERMISSION_ASK_EVENT)]
    );
    assert_eq!(
        antigravity_row(&store3, opt4_id).status,
        AgentStatus::Waiting
    );

    // Working without the flag closes the ask without ending the turn.
    let t_opt_work = base3 + jiff::SignedDuration::from_secs(2);
    let opt_work = feed_antigravity_statusline_at(
        &store3,
        opt4_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "working",
            "cycle_mode": "auto",
        }),
        &env,
        t_opt_work,
    );
    assert_eq!(
        opt_work
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_PERMISSION_ASK_EVENT)]
    );
    let mid = antigravity_row(&store3, opt4_id);
    assert_eq!(mid.status, AgentStatus::Running);
    assert_eq!(mid.open_ask, None);
    assert_eq!(mid.turn_ended_at, None);
    assert_eq!(
        antigravity_signals(&store3, opt4_id).last(),
        Some(&LifecycleSignal::AskResolved { native_key: None })
    );

    // Idle ends the turn via TurnInterrupted.
    let t_opt_idle = base3 + jiff::SignedDuration::from_secs(3);
    let opt_idle = feed_antigravity_statusline_at(
        &store3,
        opt4_id,
        serde_json::json!({
            "version": "1.5.28",
            "agent_state": "idle",
            "cycle_mode": "auto",
        }),
        &env,
        t_opt_idle,
    );
    assert_eq!(
        opt_idle
            .iter()
            .map(|f| f.event.as_deref())
            .collect::<Vec<_>>(),
        vec![Some(PROVIDER_REST_EVENT)]
    );
    let ended = antigravity_row(&store3, opt4_id);
    assert_eq!(ended.status, AgentStatus::Idle);
    assert_eq!(ended.open_ask, None);
    assert_eq!(
        antigravity_signals(&store3, opt4_id).last(),
        Some(&LifecycleSignal::TurnInterrupted { turn_id: None })
    );
}

#[test]
fn a_scoped_antigravity_rest_report_with_no_host_drainer_is_dropped() {
    for host_paths in [false, true] {
        let (_dir, store) = hooks_test_store();
        start_antigravity_turn(&store, "scoped");
        let env = std::collections::BTreeMap::from([if host_paths {
            (
                rimz::config::Isolation::SCOPED_HOST_PATHS_ENV.to_owned(),
                "[]".to_owned(),
            )
        } else {
            (rimz::config::Isolation::ENV.to_owned(), "scoped".to_owned())
        }]);
        let frames = feed_antigravity_statusline_in(
            &store,
            "scoped",
            serde_json::json!({"agent_state": "idle"}),
            &env,
        );
        assert_eq!(
            (
                frames.len(),
                store.paths().hook_drain_cursor.exists(),
                store.runtime_paths().hook_drainer_spawn_lock().exists(),
            ),
            (0, false, false),
            "host paths: {host_paths}: nothing appended, drained, or spawned"
        );
        assert!(
            rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", "scoped")
                .is_some(),
            "host paths: {host_paths}"
        );
        assert_eq!(
            antigravity_row(&store, "scoped").status,
            rimz::agents::AgentStatus::Running,
            "host paths: {host_paths}"
        );
    }
}

#[test]
fn an_antigravity_parked_turn_reads_success_whichever_of_stop_and_idle_lands_first() {
    let parked_idle = || serde_json::json!({"agent_state": "idle", "task_count": 1});
    for stop_first in [true, false] {
        let (_dir, store) = hooks_test_store();
        let agent_id = "parked";
        start_antigravity_turn(&store, agent_id);
        if stop_first {
            stop_antigravity_turn(&store, agent_id, false);
            feed_antigravity_statusline(&store, agent_id, parked_idle());
        } else {
            feed_antigravity_statusline(&store, agent_id, parked_idle());
            stop_antigravity_turn(&store, agent_id, false);
        }
        assert_eq!(
            stored_settle(&store, agent_id),
            None,
            "stop first: {stop_first}"
        );
        assert_eq!(
            antigravity_row(&store, agent_id).effective_status(jiff::Timestamp::now()),
            rimz::agents::AgentStatus::Success,
            "stop first: {stop_first}"
        );
    }
}

#[test]
fn an_antigravity_rest_report_finishes_a_parked_turn_and_completes_its_run() {
    // Parked with a background shell, a completed native subagent, and a readable transcript.
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    let transcript = write_antigravity_transcript(home.path(), "parked-shell", "parked reply");
    let run = create_antigravity_child_run(&store, "parked-shell");
    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);

    start_antigravity_turn(&store, "parked-shell");
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let mut stop = antigravity_payload("parked-shell");
    stop["fullyIdle"] = serde_json::json!(false);
    stop["terminationReason"] = serde_json::json!("model_stop");
    stop["transcriptPath"] = serde_json::json!(transcript.display().to_string());
    feed_antigravity_in(&store, adapter, "Stop", stop, &env, jiff::Timestamp::now());
    park_antigravity_with_shell(&store, "parked-shell", "task-1", "sleep 60");
    let before = antigravity_row(&store, "parked-shell");
    assert_eq!(
        (before.status, before.phase, before.background_shells.len()),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Parked,
            1
        )
    );

    let frames = feed_antigravity_statusline_at(
        &store,
        "parked-shell",
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": "completed"}],
        }),
        &env,
        before.last_activity + jiff::SignedDuration::from_secs(3),
    );
    assert_eq!(frames.len(), 1);
    let after = antigravity_row(&store, "parked-shell");
    let settled = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    let assistant_entries =
        rimz::transcript::read_since(store.paths(), jiff::Timestamp::from_second(0).unwrap())
            .unwrap()
            .entries
            .into_iter()
            .filter(|entry| {
                entry.entry == rimz::transcript::TranscriptKind::Assistant
                    && entry.agent_id == "parked-shell"
            })
            .count();
    assert_eq!(
        (
            after.status,
            after.phase,
            after.background_shells.is_empty(),
            settled.status,
            settled.interrupted_at,
            settled.last_message.as_deref(),
            assistant_entries,
        ),
        (
            rimz::agents::AgentStatus::Success,
            rimz::agents::TurnPhase::Idle,
            true,
            rimz::store::run::RunStatus::Completed,
            None,
            Some("parked reply"),
            1,
        )
    );
    assert_eq!(
        antigravity_signals(&store, "parked-shell").last(),
        Some(&LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        })
    );

    // A repeat rest report on the finished row records nothing.
    let recorded = antigravity_signals(&store, "parked-shell").len();
    assert_eq!(
        feed_antigravity_statusline_at(
            &store,
            "parked-shell",
            serde_json::json!({"agent_state": "idle"}),
            &env,
            after.last_activity + jiff::SignedDuration::from_secs(4),
        )
        .len(),
        1
    );
    assert_eq!(antigravity_signals(&store, "parked-shell").len(), recorded);
    assert_eq!(
        antigravity_row(&store, "parked-shell").last_activity,
        after.last_activity
    );

    // Parked with no listed shell (natural-finish stuck park), and with an unreadable transcript.
    for (agent_id, write_reply) in [
        ("parked-no-shell", Some("no-shell reply")),
        ("parked-no-transcript", None),
    ] {
        let (_dir, store) = hooks_test_store();
        let home = tempfile::tempdir().unwrap();
        if let Some(reply) = write_reply {
            write_antigravity_transcript(home.path(), agent_id, reply);
        }
        let run = create_antigravity_child_run(&store, agent_id);
        start_antigravity_turn(&store, agent_id);
        stop_antigravity_turn(&store, agent_id, false);
        let parked = antigravity_row(&store, agent_id);
        assert!(parked.background_shells.is_empty());

        let env = std::collections::BTreeMap::from([
            ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
            (
                "HOME".to_owned(),
                home.path().to_string_lossy().into_owned(),
            ),
        ]);
        let frames = feed_antigravity_statusline_at(
            &store,
            agent_id,
            serde_json::json!({"agent_state": "idle"}),
            &env,
            parked.last_activity + jiff::SignedDuration::from_secs(3),
        );
        assert_eq!(frames.len(), 1, "{agent_id}");
        let row = antigravity_row(&store, agent_id);
        let settled = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert_eq!(
            (
                row.status,
                row.phase,
                row.background_shells.is_empty(),
                settled.status,
                settled.interrupted_at,
                settled.last_message.as_deref(),
            ),
            (
                rimz::agents::AgentStatus::Success,
                rimz::agents::TurnPhase::Idle,
                true,
                rimz::store::run::RunStatus::Completed,
                None,
                write_reply,
            ),
            "{agent_id}"
        );
    }

    // Mid-turn `/compact <message>` + `CHECKPOINT` followed by the parked turn's reply,
    // and a bare `/compact` after a parked turn's reply, both harvest through
    // `rest_turn_end_assistant_message`.
    for (agent_id, lines, expected) in [
        (
            "parked-steered-compact",
            include_str!("../../agents/adapters/antigravity/tests/fixtures/compaction/steered-bg-continue-transcript.jsonl")
                .lines()
                .take(22)
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
            "DONE_FG",
        ),
        (
            "parked-bare-compact",
            include_str!("../../agents/adapters/antigravity/tests/fixtures/compaction/parked-transcript.jsonl")
                .lines()
                .take(6)
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
            "STARTED",
        ),
    ] {
        let (_dir, store) = hooks_test_store();
        let home = tempfile::tempdir().unwrap();
        let path = home
            .path()
            .join(".gemini/antigravity-cli/brain")
            .join(agent_id)
            .join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines).unwrap();
        let run = create_antigravity_child_run(&store, agent_id);
        start_antigravity_turn(&store, agent_id);
        stop_antigravity_turn(&store, agent_id, false);
        let parked = antigravity_row(&store, agent_id);
        let env = std::collections::BTreeMap::from([
            ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
            (
                "HOME".to_owned(),
                home.path().to_string_lossy().into_owned(),
            ),
        ]);
        feed_antigravity_statusline_at(
            &store,
            agent_id,
            serde_json::json!({"agent_state": "idle"}),
            &env,
            parked.last_activity + jiff::SignedDuration::from_secs(3),
        );
        let settled = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert_eq!(
            (settled.status, settled.last_message.as_deref()),
            (rimz::store::run::RunStatus::Completed, Some(expected)),
            "{agent_id}"
        );
    }
}

#[test]
fn an_antigravity_rest_report_ends_a_parked_turn_shortly_after_stop_and_after_shell_clear() {
    // Captured natural-finish sequence (probe records 453 -> 456): a parked `Stop`,
    // one Complete report 0.9 s later, and no further payload.
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    write_antigravity_transcript(home.path(), "short-bare", "natural finish");
    let run = create_antigravity_child_run(&store, "short-bare");
    start_antigravity_turn(&store, "short-bare");
    stop_antigravity_turn(&store, "short-bare", false);
    let before = antigravity_row(&store, "short-bare");
    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);

    let frames = feed_antigravity_statusline_at(
        &store,
        "short-bare",
        serde_json::json!({"agent_state": "idle"}),
        &env,
        before.last_activity + jiff::SignedDuration::from_millis(900),
    );
    assert_eq!(frames.len(), 1);
    let done = antigravity_row(&store, "short-bare");
    let done_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            done.status,
            done.phase,
            done_run.status,
            done_run.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Success,
            rimz::agents::TurnPhase::Idle,
            rimz::store::run::RunStatus::Completed,
            Some("natural finish"),
        )
    );

    // An earlier Foreground report clears shells (advancing `last_activity`) while keeping
    // the row parked; a Complete report shortly after it finishes the turn at once.
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    write_antigravity_transcript(home.path(), "after-clear", "after shell clear");
    let run = create_antigravity_child_run(&store, "after-clear");
    start_antigravity_turn(&store, "after-clear");
    park_antigravity_with_shell(&store, "after-clear", "task-1", "sleep 60");
    let before = antigravity_row(&store, "after-clear");
    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);

    feed_antigravity_statusline_at(
        &store,
        "after-clear",
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": "running"}],
        }),
        &env,
        before.last_activity + jiff::SignedDuration::from_millis(500),
    );
    let mid = antigravity_row(&store, "after-clear");
    let mid_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            mid.status,
            mid.phase,
            mid.background_shells.is_empty(),
            mid_run.status,
            mid_run.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Parked,
            true,
            rimz::store::run::RunStatus::Running,
            None,
        )
    );

    feed_antigravity_statusline_at(
        &store,
        "after-clear",
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": "completed"}],
        }),
        &env,
        mid.last_activity + jiff::SignedDuration::from_millis(500),
    );
    let done = antigravity_row(&store, "after-clear");
    let done_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            done.status,
            done.phase,
            done_run.status,
            done_run.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Success,
            rimz::agents::TurnPhase::Idle,
            rimz::store::run::RunStatus::Completed,
            Some("after shell clear"),
        )
    );

    // A bare `/compact` on the parked turn closes with `CompactionEnded`; a Complete report
    // shortly after finishes the turn and preserves the pre-compaction reply as the answer.
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    let fixture = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/compaction/parked-transcript.jsonl"
    );
    let through_compact: String = fixture
        .lines()
        .take(6)
        .map(|line| format!("{line}\n"))
        .collect();
    let transcript = home
        .path()
        .join(".gemini/antigravity-cli/brain")
        .join("after-compact")
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, &through_compact).unwrap();
    let run = create_antigravity_child_run(&store, "after-compact");
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    start_antigravity_turn(&store, "after-compact");
    park_antigravity_with_shell(&store, "after-compact", "task-2", "sleep 150 && echo SLEPT");
    let mut compact = antigravity_payload("after-compact");
    compact["lastUserInput"] = serde_json::json!("/compact");
    compact["invocationNum"] = serde_json::json!(0);
    feed_antigravity(&store, adapter, "PreInvocation", compact.clone());
    compact["fullyIdle"] = serde_json::json!(false);
    compact["terminationReason"] = serde_json::json!("TERMINAL_CUSTOM_HOOK");
    feed_antigravity(&store, adapter, "Stop", compact);
    let compacted = antigravity_row(&store, "after-compact");
    assert_eq!(
        (compacted.status, compacted.phase),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Parked
        )
    );
    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);
    feed_antigravity_statusline_at(
        &store,
        "after-compact",
        serde_json::json!({"agent_state": "idle"}),
        &env,
        compacted.last_activity + jiff::SignedDuration::from_millis(500),
    );
    let done = antigravity_row(&store, "after-compact");
    let done_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            done.status,
            done.phase,
            done.background_shells.is_empty(),
            done_run.status,
            done_run.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Success,
            rimz::agents::TurnPhase::Idle,
            true,
            rimz::store::run::RunStatus::Completed,
            Some("STARTED"),
        )
    );
}

#[test]
fn an_antigravity_rest_interrupt_leaves_supervised_run_last_message_unset() {
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    write_antigravity_transcript(home.path(), "esc-child", "partial reply");
    let run = create_antigravity_child_run(&store, "esc-child");
    start_antigravity_turn(&store, "esc-child");

    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);
    let frames = feed_antigravity_statusline_in(
        &store,
        "esc-child",
        serde_json::json!({"agent_state": "idle"}),
        &env,
    );
    assert_eq!(frames.len(), 1);
    let row = antigravity_row(&store, "esc-child");
    let held = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            row.status,
            held.status,
            held.interrupted_at,
            held.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Idle,
            rimz::store::run::RunStatus::Running,
            Some(frames[0].ts),
            None,
        ),
        "a Complete rest report interrupting an open turn must not store a transcript reply"
    );
}

#[test]
fn an_antigravity_rest_report_keeps_a_parked_turn_open_while_a_native_subagent_is_live() {
    for status in ["running", "pending"] {
        let (_dir, store) = hooks_test_store();
        let run = create_antigravity_child_run(&store, "parked-live-sub");
        start_antigravity_turn(&store, "parked-live-sub");
        park_antigravity_with_shell(&store, "parked-live-sub", "task-1", "sleep 60");
        let before = antigravity_row(&store, "parked-live-sub");
        let env =
            std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
        let payload = serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": status}],
        });

        let frames = feed_antigravity_statusline_at(
            &store,
            "parked-live-sub",
            payload.clone(),
            &env,
            before.last_activity + jiff::SignedDuration::from_secs(4),
        );
        assert_eq!(frames.len(), 1, "{status}");
        let after = antigravity_row(&store, "parked-live-sub");
        let open_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert_eq!(
            (
                after.status,
                after.phase,
                after.background_shells.is_empty(),
                open_run.status,
                open_run.interrupted_at,
            ),
            (
                rimz::agents::AgentStatus::Running,
                rimz::agents::TurnPhase::Parked,
                true,
                rimz::store::run::RunStatus::Running,
                None,
            ),
            "{status}: listed shells clear while parked row and run stay open"
        );

        // Once shells are empty, a repeat payload with a live subagent records nothing.
        let recorded = antigravity_signals(&store, "parked-live-sub").len();
        assert_eq!(
            feed_antigravity_statusline_at(
                &store,
                "parked-live-sub",
                payload,
                &env,
                after.last_activity + jiff::SignedDuration::from_secs(4),
            )
            .len(),
            1,
            "{status}"
        );
        assert_eq!(
            antigravity_signals(&store, "parked-live-sub").len(),
            recorded,
            "{status}"
        );
        assert_eq!(
            antigravity_row(&store, "parked-live-sub").last_activity,
            after.last_activity,
            "{status}"
        );
    }

    // Parked with no shell and a running subagent records nothing at all.
    let (_dir, store) = hooks_test_store();
    let run = create_antigravity_child_run(&store, "parked-only-sub");
    start_antigravity_turn(&store, "parked-only-sub");
    stop_antigravity_turn(&store, "parked-only-sub", false);
    let before = antigravity_row(&store, "parked-only-sub");
    let recorded = antigravity_signals(&store, "parked-only-sub").len();
    let env =
        std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
    feed_antigravity_statusline_at(
        &store,
        "parked-only-sub",
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": "running"}],
        }),
        &env,
        before.last_activity + jiff::SignedDuration::from_secs(4),
    );
    let after = antigravity_row(&store, "parked-only-sub");
    let open_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after.status,
            after.phase,
            open_run.status,
            antigravity_signals(&store, "parked-only-sub").len(),
        ),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Parked,
            rimz::store::run::RunStatus::Running,
            recorded,
        )
    );
}

#[test]
fn an_antigravity_rest_report_keeps_an_owed_continue_owed_when_finishing_a_parked_turn() {
    let (_dir, store) = hooks_test_store();
    let home = tempfile::tempdir().unwrap();
    write_antigravity_transcript(home.path(), "parked-owed", "before compact");
    let run = create_antigravity_child_run(&store, "parked-owed");

    start_antigravity_turn(&store, "parked-owed");
    queue_antigravity_continue(&store, "parked-owed", false);
    park_antigravity_with_shell(&store, "parked-owed", "task-1", "sleep 60");
    let before = antigravity_row(&store, "parked-owed");
    assert!(antigravity_continue_owed(&store, "parked-owed"));

    let env = std::collections::BTreeMap::from([
        ("RIMZ_RUN_ID".to_owned(), run.run_id.to_string()),
        (
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        ),
    ]);
    let frames = feed_antigravity_statusline_at(
        &store,
        "parked-owed",
        serde_json::json!({"agent_state": "idle"}),
        &env,
        before.last_activity + jiff::SignedDuration::from_secs(4),
    );
    assert_eq!(frames.len(), 1);
    let after = antigravity_row(&store, "parked-owed");
    let parked_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (
            after.status,
            after.phase,
            after.background_shells.is_empty(),
            antigravity_continue_owed(&store, "parked-owed"),
            parked_run.status,
            parked_run.parked_on,
            parked_run.interrupted_at,
            parked_run.last_message.as_deref(),
        ),
        (
            rimz::agents::AgentStatus::Success,
            rimz::agents::TurnPhase::Idle,
            true,
            true,
            rimz::store::run::RunStatus::Running,
            Some(rimz::store::run::ParkCause::SoftCompact),
            None,
            Some("before compact"),
        )
    );
    assert!(
        !antigravity_signals(&store, "parked-owed")
            .iter()
            .any(|signal| matches!(signal, LifecycleSignal::TurnInterrupted { .. })),
        "parked rest records no TurnInterrupted"
    );
}

#[test]
fn an_antigravity_rest_report_interrupts_an_open_turn_even_with_a_running_subagent() {
    let (_dir, store) = hooks_test_store();
    let run = create_antigravity_child_run(&store, "open-sub");
    start_antigravity_turn(&store, "open-sub");

    let env =
        std::collections::BTreeMap::from([("RIMZ_RUN_ID".to_owned(), run.run_id.to_string())]);
    let frames = feed_antigravity_statusline_in(
        &store,
        "open-sub",
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "self", "role": "worker", "status": "running"}],
        }),
        &env,
    );
    assert_eq!(frames.len(), 1);
    let row = antigravity_row(&store, "open-sub");
    let held = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(
        (row.status, held.status, held.interrupted_at),
        (
            rimz::agents::AgentStatus::Idle,
            rimz::store::run::RunStatus::Running,
            Some(frames[0].ts),
        )
    );
}

#[test]
fn an_antigravity_rest_report_for_a_newer_conversation_leaves_an_older_parked_turn_alone() {
    let (_dir, store) = hooks_test_store();
    let run = create_antigravity_child_run(&store, "older-parked");
    start_antigravity_turn(&store, "older-parked");
    park_antigravity_with_shell(&store, "older-parked", "task-1", "sleep 60");
    let before = antigravity_row(&store, "older-parked");

    // A newer conversation in the same pane (first unseen, then started) receives idle.
    for started in [false, true] {
        let newer = if started {
            "newer-started"
        } else {
            "newer-unseen"
        };
        if started {
            start_antigravity_turn(&store, newer);
        }
        feed_antigravity_statusline_at(
            &store,
            newer,
            serde_json::json!({"agent_state": "idle"}),
            &std::collections::BTreeMap::new(),
            before.last_activity + jiff::SignedDuration::from_secs(4),
        );
        let older = store
            .agent_with_context(
                &rimz::ids::AgentKind::new_unchecked("antigravity"),
                &AgentSessionId::from("older-parked"),
                rimz::RuntimeScope::Audit,
            )
            .unwrap()
            .unwrap();
        let open_run = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
        assert_eq!(
            (
                older.status,
                older.phase,
                older.background_shells.len(),
                older.last_activity,
                open_run.status,
            ),
            (
                rimz::agents::AgentStatus::Running,
                rimz::agents::TurnPhase::Parked,
                1,
                before.last_activity,
                rimz::store::run::RunStatus::Running,
            ),
            "started: {started}"
        );
    }
}

#[test]
fn a_stale_antigravity_rest_report_leaves_background_shells_intact() {
    let (_dir, store) = hooks_test_store();
    start_antigravity_turn(&store, "stale-shell");
    let (payload, observation) =
        observe_antigravity_statusline("stale-shell", serde_json::json!({"agent_state": "idle"}));
    std::thread::sleep(std::time::Duration::from_millis(2));
    park_antigravity_with_shell(&store, "stale-shell", "task-1", "sleep 60");
    let before = antigravity_row(&store, "stale-shell");
    let signals = antigravity_signals(&store, "stale-shell");

    let from = ingress_len(&store);
    persist_antigravity_statusline(
        &store,
        &payload,
        observation,
        &std::collections::BTreeMap::new(),
    );
    assert_eq!(apply_antigravity_frames_from(&store, from).len(), 1);
    let after = antigravity_row(&store, "stale-shell");
    assert_eq!(after.background_shells, before.background_shells);
    assert_eq!(antigravity_signals(&store, "stale-shell"), signals);
    assert_eq!(
        (after.status, after.phase, after.last_activity),
        (before.status, before.phase, before.last_activity)
    );
}

#[test]
fn an_antigravity_rest_report_interrupts_an_open_turn_and_empties_its_background_shells() {
    let (_dir, store) = hooks_test_store();
    start_antigravity_turn(&store, "open-with-shell");
    park_antigravity_with_shell(&store, "open-with-shell", "task-1", "sleep 60");
    start_antigravity_turn(&store, "open-with-shell");
    let before = antigravity_row(&store, "open-with-shell");
    assert_eq!(
        (before.status, before.phase, before.background_shells.len()),
        (
            rimz::agents::AgentStatus::Running,
            rimz::agents::TurnPhase::Reasoning,
            1
        )
    );

    let frames = feed_antigravity_statusline(
        &store,
        "open-with-shell",
        serde_json::json!({"agent_state": "idle"}),
    );
    assert_eq!(frames.len(), 1);
    let after = antigravity_row(&store, "open-with-shell");
    assert_eq!(after.status, rimz::agents::AgentStatus::Idle);
    assert!(
        after.background_shells.is_empty(),
        "interrupting rest also empties listed background shells"
    );
    assert_eq!(
        antigravity_signals(&store, "open-with-shell").last(),
        Some(&LifecycleSignal::TurnInterrupted { turn_id: None })
    );
}

fn feed_antigravity_in(
    store: &rimz::Store,
    adapter: &rimz::agents::AgentDefinition,
    event_name: &str,
    payload: serde_json::Value,
    env: &std::collections::BTreeMap<String, String>,
    ts: jiff::Timestamp,
) {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};

    let workspace = hooks_test_workspace(Some("main"));
    let frame = rimz::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: rimz::EventId::new(),
        ts,
        source: adapter.spec().kind_id(),
        event: Some(event_name.to_owned()),
        payload: serde_json::to_string(&payload).unwrap(),
        cwd: workspace.project_root.clone(),
        hook_pid: std::process::id(),
        env: env.clone(),
    };
    with_frame_env(&frame, FrameAttempt::First, || {
        let mut decoded = adapter.decode_hook(event_name, &payload, env).unwrap();
        handle_lifecycle_hook(
            &workspace,
            &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
            adapter,
            &mut decoded,
            &payload,
            rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
        )
        .unwrap();
    });
}

#[test]
fn antigravity_1_5_parked_parent_adopts_running_child_and_stays_live_through_rest_report() {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};

    const PARENT_ID: &str = "7a15efc9-8932-49d0-94bd-570987788652";
    const CHILD_ID: &str = "e3853508-d326-4994-8c58-ac0eaa585583";
    const FIXTURE: &str = include_str!(
        "../../agents/adapters/antigravity/tests/fixtures/subagent_flat_one_child.jsonl"
    );

    let write_agy_fixture =
        |home: &std::path::Path, workspace: &std::path::Path, session_id: &str, fixture: &str| {
            let agy_home = home.join(".gemini/antigravity-cli");
            let path = agy_home
                .join("brain")
                .join(session_id)
                .join(".system_generated/logs/transcript_full.jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let home_uri = url::Url::from_directory_path(&agy_home)
                .unwrap()
                .to_string();
            let workspace_uri = url::Url::from_directory_path(workspace)
                .unwrap()
                .to_string();
            std::fs::write(
                &path,
                fixture
                    .replace("__HOME_URI__", home_uri.trim_end_matches('/'))
                    .replace("__WORKSPACE__", &workspace.display().to_string())
                    .replace("__WORKSPACE_URI__", workspace_uri.trim_end_matches('/')),
            )
            .unwrap();
            path
        };

    let feed_in_env = |store: &rimz::Store,
                       workspace: &std::path::Path,
                       pane: &PaneId,
                       env: &std::collections::BTreeMap<String, String>,
                       event_name: &str,
                       payload: serde_json::Value| {
        let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
        let frame = rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some(event_name.to_owned()),
            payload: payload.to_string(),
            cwd: workspace.to_path_buf(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event_name, &payload, env).unwrap();
            decoded.update_lifecycle(|obs| {
                obs.pane_id = Some(pane.clone());
            });
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap();
        });
    };

    // Case 1: parent parks first (events 64 -> 70), then child runs and settles, then rest report.
    {
        let (dir, store) = hooks_test_store();
        let home = dir.path().join("home");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let parent_transcript = write_agy_fixture(&home, &workspace, PARENT_ID, FIXTURE);
        let child_transcript = write_antigravity_transcript(&home, CHILD_ID, "child-done");
        let pane = PaneId::parse("tmux:%11").unwrap();

        let launch = store
            .begin_agent_launch_batch(
                &[rimz::store::writer::AgentLaunchRequest {
                    login: rimz::store::writer::LaunchLogin::RoomDefault,
                    kind: rimz::ids::AgentKind::new_unchecked("antigravity"),
                    agent_id: AgentSessionId::from("launch_parent"),
                    name: rimz::store::writer::AgentLaunchName::Explicit("coder".into()),
                    launch: rimz::agents::LaunchParams {
                        role: Some("implementer".into()),
                        ..Default::default()
                    },
                    run_id: None,
                    prompt: None,
                }],
                rimz::store::writer::AgentLaunchScope {
                    session_name: "main".into(),
                    cwd: workspace.clone(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap();
        store
            .bind_agent_launch(
                launch.single_identity().unwrap(),
                "main",
                &workspace,
                &pane,
                None,
            )
            .unwrap();

        let env = std::collections::BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("RIMZ_AGENT_ID".into(), "launch_parent".into()),
            ("RIMZ_AGENT_NAME".into(), "coder".into()),
            ("RIMZ_AGENT_ROLE".into(), "implementer".into()),
            ("TMUX_PANE".into(), "%11".into()),
            ("TMUX".into(), "/tmp/tmux-test,1,0".into()),
        ]);
        let payload = |id: &str, transcript: &std::path::Path| {
            serde_json::json!({
                "conversationId": id,
                "workspacePaths": [workspace.display().to_string()],
                "transcriptPath": transcript.display().to_string(),
            })
        };

        // 1. Parent PreInvocation.
        let mut p_start = payload(PARENT_ID, &parent_transcript);
        p_start["invocationNum"] = serde_json::json!(0);
        feed_in_env(&store, &workspace, &pane, &env, "PreInvocation", p_start);

        // 2. Parent Stop (fullyIdle: false) -> adopts child as Running.
        let mut p_park = payload(PARENT_ID, &parent_transcript);
        p_park["fullyIdle"] = serde_json::json!(false);
        p_park["terminationReason"] = serde_json::json!("model_stop");
        feed_in_env(&store, &workspace, &pane, &env, "Stop", p_park);

        let child = antigravity_row(&store, CHILD_ID);
        assert_eq!(child.parent_agent_id.as_deref(), Some(PARENT_ID));
        assert_eq!(child.status, rimz::agents::AgentStatus::Running);
        assert_eq!(child.name.as_deref(), Some("self"));
        assert_eq!(child.role.as_deref(), Some("Command Runner"));
        assert_eq!(child.launch_id, None);

        // 3. Child PreInvocation & parked Stop with parent's inherited env.
        let mut c_start = payload(CHILD_ID, &child_transcript);
        c_start["invocationNum"] = serde_json::json!(0);
        feed_in_env(&store, &workspace, &pane, &env, "PreInvocation", c_start);

        let mut c_park = payload(CHILD_ID, &child_transcript);
        c_park["fullyIdle"] = serde_json::json!(false);
        c_park["terminationReason"] = serde_json::json!("model_stop");
        feed_in_env(&store, &workspace, &pane, &env, "Stop", c_park);

        let parent_mid = antigravity_row(&store, PARENT_ID);
        assert_eq!(parent_mid.status, rimz::agents::AgentStatus::Running);
        assert_eq!(parent_mid.phase, rimz::agents::lifecycle::TurnPhase::Parked);
        assert_eq!(parent_mid.name.as_deref(), Some("coder"));
        let child_mid = antigravity_row(&store, CHILD_ID);
        assert_eq!(child_mid.parent_agent_id.as_deref(), Some(PARENT_ID));
        assert_eq!(child_mid.status, rimz::agents::AgentStatus::Running);
        assert_eq!(child_mid.phase, rimz::agents::lifecycle::TurnPhase::Parked);

        // 4. Child unparked Stop -> settles child to Success.
        let mut c_stop = payload(CHILD_ID, &child_transcript);
        c_stop["fullyIdle"] = serde_json::json!(true);
        c_stop["terminationReason"] = serde_json::json!("model_stop");
        feed_in_env(&store, &workspace, &pane, &env, "Stop", c_stop);
        let child_done = antigravity_row(&store, CHILD_ID);
        assert_eq!(child_done.status, rimz::agents::AgentStatus::Success);
        assert_eq!(child_done.parent_agent_id.as_deref(), Some(PARENT_ID));

        // 5. Parent statusline rest report -> ends parent cleanly, no ReapedSuperseded.
        feed_antigravity_statusline_in(
            &store,
            PARENT_ID,
            serde_json::json!({
                "agent_state": "idle",
                "task_count": 0,
                "active_subagents": 0,
            }),
            &env,
        );
        let parent_end = antigravity_row(&store, PARENT_ID);
        assert_eq!(parent_end.status, rimz::agents::AgentStatus::Success);
        assert_eq!(parent_end.name.as_deref(), Some("coder"));
        assert!(
            store.read_events().unwrap().iter().all(|event| !matches!(
                event.kind(),
                rimz::store::event::EventKind::AgentLifecycle(p)
                    if p.event_name.as_deref() == Some("ReapedSuperseded")
            )),
            "parent must not be superseded by its own subagent"
        );
    }

    // Case 2: child fires BEFORE parent transcript flushes (child-first race),
    // and never sends an unparked Stop -> parent rest report closes the transcript-named child.
    {
        let (dir, store) = hooks_test_store();
        let home = dir.path().join("home");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let parent_transcript = write_antigravity_transcript(&home, PARENT_ID, "working");
        let child_transcript = write_antigravity_transcript(&home, CHILD_ID, "child-done");
        let pane = PaneId::parse("tmux:%12").unwrap();

        let env = std::collections::BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("RIMZ_AGENT_ID".into(), "launch_parent_2".into()),
            ("RIMZ_AGENT_NAME".into(), "coder".into()),
            ("RIMZ_AGENT_ROLE".into(), "implementer".into()),
            ("TMUX_PANE".into(), "%12".into()),
            ("TMUX".into(), "/tmp/tmux-test,1,0".into()),
        ]);
        let payload = |id: &str, transcript: &std::path::Path| {
            serde_json::json!({
                "conversationId": id,
                "workspacePaths": [workspace.display().to_string()],
                "transcriptPath": transcript.display().to_string(),
            })
        };

        let mut p_start = payload(PARENT_ID, &parent_transcript);
        p_start["invocationNum"] = serde_json::json!(0);
        feed_in_env(&store, &workspace, &pane, &env, "PreInvocation", p_start);

        // Child fires before parent's transcript has the invoke_subagent ack.
        let mut c_start = payload(CHILD_ID, &child_transcript);
        c_start["invocationNum"] = serde_json::json!(0);
        feed_in_env(&store, &workspace, &pane, &env, "PreInvocation", c_start);

        // Now parent transcript flushes and parent parks.
        let parent_transcript = write_agy_fixture(&home, &workspace, PARENT_ID, FIXTURE);
        let mut p_park = payload(PARENT_ID, &parent_transcript);
        p_park["fullyIdle"] = serde_json::json!(false);
        p_park["terminationReason"] = serde_json::json!("model_stop");
        feed_in_env(&store, &workspace, &pane, &env, "Stop", p_park);

        let child_adopted = antigravity_row(&store, CHILD_ID);
        assert_eq!(child_adopted.parent_agent_id.as_deref(), Some(PARENT_ID));
        assert_eq!(child_adopted.status, rimz::agents::AgentStatus::Running);
        assert_eq!(child_adopted.launch_id, None);
        assert_eq!(child_adopted.role.as_deref(), Some("Command Runner"));

        // Child never sends an unparked Stop; parent's rest report closes the transcript-named
        // child.
        feed_antigravity_statusline_in(
            &store,
            PARENT_ID,
            serde_json::json!({
                "agent_state": "idle",
                "task_count": 0,
                "active_subagents": 0,
            }),
            &env,
        );
        assert_eq!(
            antigravity_row(&store, PARENT_ID).status,
            rimz::agents::AgentStatus::Success
        );
        assert_eq!(
            antigravity_row(&store, CHILD_ID).status,
            rimz::agents::AgentStatus::Success
        );
    }
}

#[test]
fn antigravity_1_5_killed_parked_child_rests_with_no_shells_after_parent_rest_report() {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};

    const PARENT_ID: &str = "96f57d1b-763b-41a9-9810-81de0eb36c58";
    const CHILD_ID: &str = "cd31b7f8-acde-4fb9-8034-3bcc0d7d9b7e";

    let (dir, store) = hooks_test_store();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let agy_home = home.join(".gemini/antigravity-cli");
    let home_uri = url::Url::from_directory_path(&agy_home)
        .unwrap()
        .to_string();
    let workspace_uri = url::Url::from_directory_path(&workspace)
        .unwrap()
        .to_string();

    // Parent transcript from case-c: spawns CHILD_ID and replies PARENT WAITING.
    let parent_transcript = agy_home
        .join("brain")
        .join(PARENT_ID)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(parent_transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &parent_transcript,
        [
            serde_json::json!({
                "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
                "created_at": "2026-11-25T16:09:56Z", "content": "<USER_REQUEST>\ninvoke worker\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": "2026-11-25T16:09:56Z",
                "tool_calls": [{"name": "invoke_subagent", "args": {"Prompt": "sleep 90", "Role": "worker", "TypeName": "rimz-control-e9002e0d677a", "Workspace": "inherit"}}]
            }),
            serde_json::json!({
                "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE",
                "created_at": "2026-11-25T16:09:58Z",
                "content": format!(
                    "Created At: 2026-11-25T10:09:58-06:00\nCompleted At: 2026-11-25T10:09:58-06:00\nCreated the following subagent:\n{{\n  \"conversationId\":  \"{CHILD_ID}\",\n  \"logAbsoluteUri\":  \"{}/brain/{CHILD_ID}/.system_generated/logs/transcript.jsonl\",\n  \"workspaceUris\":  [\"{}\"]\n}}\n",
                    home_uri.trim_end_matches('/'),
                    workspace_uri.trim_end_matches('/')
                )
            }),
            serde_json::json!({
                "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                "created_at": "2026-11-25T16:09:59Z", "content": "PARENT WAITING"
            }),
        ]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n"),
    )
    .unwrap();

    // Child transcript from case-c: running background command `sleep 90` at step 2.
    let child_logs = agy_home
        .join("brain")
        .join(CHILD_ID)
        .join(".system_generated/logs");
    std::fs::create_dir_all(&child_logs).unwrap();
    let child_body = [
        serde_json::json!({
            "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-25T16:09:59Z",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "sleep 90", "WaitMsBeforeAsync": 100000}}]
        }),
        serde_json::json!({
            "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "RUNNING",
            "created_at": "2026-11-25T16:10:00Z",
            "content": format!(
                "Created At: 2026-11-25T10:10:00-06:00\nTool is running as a background task with task id: {CHILD_ID}/task-2\nTask Description: sleep 90\nTask logs are available at: {}/brain/{CHILD_ID}/.system_generated/tasks/task-2.log",
                home_uri.trim_end_matches('/')
            )
        }),
        serde_json::json!({
            "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "created_at": "2026-11-25T16:10:11Z", "content": "Waiting for sleep 90."
        }),
    ]
    .iter()
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let child_transcript = child_logs.join("transcript_full.jsonl");
    std::fs::write(&child_transcript, &child_body).unwrap();
    std::fs::write(child_logs.join("transcript.jsonl"), &child_body).unwrap();

    let pane = PaneId::parse("tmux:%12").unwrap();
    let env = std::collections::BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let adapter = rimz::agents::definition_by_kind("antigravity").unwrap();
    let feed = |event_name: &str, payload: serde_json::Value| {
        let frame = rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some(event_name.to_owned()),
            payload: payload.to_string(),
            cwd: workspace.clone(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            let mut decoded = adapter.decode_hook(event_name, &payload, &env).unwrap();
            decoded.update_lifecycle(|obs| {
                obs.pane_id = Some(pane.clone());
            });
            handle_lifecycle_hook(
                &hooks_test_workspace(Some("main")),
                &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                adapter,
                &mut decoded,
                &payload,
                rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
                None,
            )
            .unwrap();
        });
    };

    // 1. Parent starts, child starts, parent parks (adopts child), child parks with task-2.
    feed(
        "PreInvocation",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "invocationNum": 0,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );
    feed(
        "PreInvocation",
        serde_json::json!({
            "conversationId": CHILD_ID,
            "invocationNum": 0,
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": child_transcript.display().to_string(),
        }),
    );
    feed(
        "Stop",
        serde_json::json!({
            "conversationId": PARENT_ID,
            "fullyIdle": false,
            "terminationReason": "NO_TOOL_CALL",
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": parent_transcript.display().to_string(),
        }),
    );
    feed(
        "Stop",
        serde_json::json!({
            "conversationId": CHILD_ID,
            "fullyIdle": false,
            "terminationReason": "NO_TOOL_CALL",
            "workspacePaths": [workspace.display().to_string()],
            "transcriptPath": child_transcript.display().to_string(),
        }),
    );
    let parked_child = antigravity_row(&store, CHILD_ID);
    assert_eq!(parked_child.parent_agent_id.as_deref(), Some(PARENT_ID));
    assert_eq!(parked_child.status, rimz::agents::AgentStatus::Running);
    assert_eq!(parked_child.background_shells.len(), 1);

    // 2. Child is killed in /agents (no child hook). Parent's statusline reports idle
    // with the child completed -> RimzProviderRest closes both parent and child.
    feed_antigravity_statusline_in(
        &store,
        PARENT_ID,
        serde_json::json!({
            "agent_state": "idle",
            "subagents": [{"name": "rimz-control-e9002e0d677a", "role": "worker", "status": "completed"}],
        }),
        &env,
    );

    let child_after = antigravity_row(&store, CHILD_ID);
    assert_eq!(child_after.status, rimz::agents::AgentStatus::Success);
    assert_eq!(child_after.phase, rimz::agents::lifecycle::TurnPhase::Idle);
    assert!(
        child_after.background_shells.is_empty(),
        "reconciled child must hold no background shell: {:?}",
        child_after.background_shells
    );

    // Verify projected view too: parent must read Success with no running subagent.
    let rollup = store.snapshot_cached().unwrap();
    let now = jiff::Timestamp::now();
    let mut pane_ref = rimz::pane::PaneRef::from_id(pane);
    pane_ref.command = Some("agy".to_owned());
    pane_ref.cwd = Some(workspace.display().to_string());
    let view = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        rollup.agents.as_ref().clone(),
        now,
    )
    .with_live_panes(vec![pane_ref], None);
    let parent_row = view
        .rows()
        .find(|row| row.id == PARENT_ID)
        .expect("parent row in projected view");
    assert_eq!(
        parent_row.status(),
        Some(rimz::agents::AgentStatus::Success),
        "parent must rest at Success with no running subagent"
    );
    assert_eq!(parent_row.sub_agents().len(), 1);
    assert_eq!(
        parent_row.sub_agents()[0].status,
        rimz::agents::AgentStatus::Success
    );
    assert!(!parent_row.sub_agents()[0].holds_parent_turn());
}

// Capabilities this test double has no behavior for.
impl rimz::agents::capabilities::InstallationCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::LaunchCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::SessionCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::TranscriptCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::ContextCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::AccountCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::SpendingCapability for CorrelationTestAdapter {}

impl rimz::agents::capabilities::RuntimeControlCapability for CorrelationTestAdapter {}

#[test]
fn a_result_file_turn_end_with_no_result_parks_and_queues_one_reminder_until_a_turn_spends_it() {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};
    use rimz::store::message::{DeliveryGate, MessageSender};
    use rimz::store::run::{ParkCause, RunStatus};

    for write_after_reminder in [false, true] {
        let (_dir, store) = hooks_test_store();
        let adapter = rimz::agents::definition_by_kind("claude").unwrap();
        // A scoped child of `lead`, whose file lies in lead's unit as the launch writes it.
        let path = store
            .paths()
            .temp_unit_dir(Some("lead"))
            .join("rf-child.output");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let session = hooks_test_workspace(Some("main")).session_name;
        let mut lead = AgentLifecycleObservation::new(
            Some("lead-session".into()),
            LifecycleSignal::Registered,
        );
        lead.agent_name = Some("lead".into());
        let mut child =
            AgentLifecycleObservation::new(Some("rf-child".into()), LifecycleSignal::Registered);
        child.agent_name = Some("rf-child".into());
        child.launch.parent_agent_id = Some("lead-session".into());
        child.launch.parent_agent_kind = Some(adapter.spec().kind_id());
        child.launch.launch_depth = Some(1);
        for observation in [&lead, &child] {
            store
                .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                    session_name: &session,
                    agent_kind: adapter.spec().kind_id(),
                    event_name: "seed",
                    observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        }
        store
            .attach_agent_pane(
                &adapter.spec().kind_id(),
                &"rf-child".into(),
                None,
                &rimz::ids::LoginName::default(),
                &session,
                &rimz::ids::PaneId::parse("tmux:%7").unwrap(),
                rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "rf-child",
                    std::process::id(),
                    None,
                ),
                None,
                Some(rimz::config::Isolation::Scoped),
                None,
            )
            .unwrap();
        let seen = std::path::Path::new("/tmp/rf-child.output");
        let mut run = rimz::store::run::RunRecord::new(
            store.paths().workspace_id.clone(),
            adapter.spec().kind_id(),
            rimz::agents::PermissionMode::Auto,
            "task".into(),
            "/tmp/hooks-test".into(),
        );
        run.subagent = true;
        run.status = RunStatus::Running;
        run.agent_id = Some("rf-child".into());
        run.result_file = Some(path.clone());
        rimz::harness::run::create(store.paths(), &run).unwrap();
        let env = std::collections::BTreeMap::from([(
            rimz::harness::launch::ENV_RUN_ID.to_owned(),
            run.run_id.to_string(),
        )]);
        let feed = |event: &str, extra: serde_json::Value| {
            let mut payload =
                serde_json::json!({"session_id": "rf-child", "cwd": "/tmp/hooks-test"});
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let workspace = hooks_test_workspace(Some("main"));
            let frame = rimz::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: rimz::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: adapter.spec().kind_id(),
                event: Some(event.to_owned()),
                payload: serde_json::to_string(&payload).unwrap(),
                cwd: workspace.project_root.clone(),
                hook_pid: std::process::id(),
                env: env.clone(),
            };
            with_frame_env(&frame, FrameAttempt::First, || {
                let mut decoded = adapter.decode_hook(event, &payload, &env).unwrap();
                handle_lifecycle_hook(
                    &workspace,
                    &store.for_hook_ingress(frame.event_id.clone(), frame.ts),
                    adapter,
                    &mut decoded,
                    &payload,
                    rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
                    None,
                )
                .unwrap();
            });
            rimz::harness::run::load(store.paths(), &run.run_id).unwrap()
        };
        let stop = || {
            feed(
                "Stop",
                serde_json::json!({"last_assistant_message": "a reply"}),
            )
        };
        feed("SessionStart", serde_json::json!({"source": "startup"}));
        feed("UserPromptSubmit", serde_json::json!({"prompt": "task"}));

        let parked = stop();
        assert_eq!(
            (parked.status, parked.parked_on),
            (RunStatus::Running, Some(ParkCause::Message))
        );
        let reminder = parked
            .result_reminder
            .clone()
            .expect("the reminder is issued");
        assert!(!reminder.spent);
        let notices = || store.list_messages().unwrap();
        let queued = notices();
        assert_eq!(queued.len(), 1, "one reminder notice");
        let notice = &queued[0];
        assert_eq!(notice.message_id, reminder.message_id);
        assert_eq!(notice.sender, MessageSender::System);
        assert_eq!(notice.gate, DeliveryGate::Done, "delivered only at rest");
        assert_eq!(notice.about_run.as_ref(), Some(&run.run_id));
        assert_eq!(
            notice.text,
            format!(
                "Your launcher has no result for this task yet: `{}` has not been written since \
                 the task arrived. It reads only that file. Write your whole result there now, \
                 then end your turn. If the task is not finished, write what you have and what \
                 is left.",
                seen.display()
            )
        );
        assert_eq!(stop(), parked, "a replayed Stop changes nothing");
        assert_eq!(notices().len(), 1, "a replayed Stop queues nothing more");
        if !write_after_reminder {
            let mut timed = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
            timed.timeout = Some(std::time::Duration::from_secs(1800));
            timed.warn = vec![std::time::Duration::from_secs(180)];
            timed.grace = Some(std::time::Duration::from_secs(180));
            timed.deadline_at = Some(jiff::Timestamp::now() + std::time::Duration::from_secs(150));
            rimz::harness::run::create(store.paths(), &timed).unwrap();
            let payload = serde_json::json!({"session_id":"rf-child", "cwd":"/tmp/hooks-test", "tool_name":"Read", "tool_input":{}, "tool_response":{}});
            let frame = rimz::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: rimz::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: adapter.spec().kind_id(),
                event: Some("PostToolUse".to_owned()),
                payload: serde_json::to_string(&payload).unwrap(),
                cwd: "/tmp/hooks-test".into(),
                hook_pid: std::process::id(),
                env: env.clone(),
            };
            let reply = with_frame_env(&frame, FrameAttempt::First, || {
                super::attach_context(
                    &store,
                    adapter,
                    rimz::RuntimeOwnerKind::Agent,
                    "PostToolUse",
                    &payload,
                    None,
                )
            });
            assert_eq!(
                reply,
                rimz::agents::HookReply::Json(serde_json::json!({"hookSpecificOutput":{
                    "hookEventName":"PostToolUse",
                    "additionalContext":format!(
                        "<system_reminder>\n2m left. Wrap up now: finish only what is in flight, then write what is done, what is unverified, and what remains to `{}`.\n</system_reminder>",
                        seen.display()
                    )
                }})),
                "the deadline text names the file W4 and the launch text name"
            );
        }

        let woke = feed(
            "UserPromptSubmit",
            serde_json::json!({"prompt": notice.text}),
        );
        assert!(woke.result_reminder.unwrap().spent);
        if write_after_reminder {
            std::fs::write(&path, "the result").unwrap();
        }
        let settled = stop();
        assert_eq!(settled.status, RunStatus::Completed);
        assert_eq!(
            settled.last_message.as_deref(),
            write_after_reminder.then_some("the result")
        );
    }
}

#[test]
fn a_result_file_runs_deadline_context_names_its_file() {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};
    use std::time::Duration;

    let (dir, store) = hooks_test_store();
    let adapter = rimz::agents::definition_by_kind("claude").unwrap();
    let path = dir.path().join("elsewhere").join("dl-rf.output");
    let mut record = rimz::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        adapter.spec().kind_id(),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        "/tmp/hooks-test".into(),
    );
    record.agent_id = Some("dl-rf".into());
    record.subagent = true;
    record.status = rimz::store::run::RunStatus::Running;
    record.timeout = Some(Duration::from_secs(1800));
    record.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    record.grace = Some(Duration::from_secs(180));
    record.deadline_at = Some(jiff::Timestamp::now() + Duration::from_secs(150));
    record.result_file = Some(path.clone());
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let env = std::collections::BTreeMap::from([(
        rimz::harness::launch::ENV_RUN_ID.to_owned(),
        record.run_id.to_string(),
    )]);
    let payload = serde_json::json!({"session_id":"dl-rf", "cwd":"/tmp/hooks-test", "tool_name":"Read", "tool_input":{}, "tool_response":{}});
    let feed = || {
        let frame = rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: adapter.spec().kind_id(),
            event: Some("PostToolUse".to_owned()),
            payload: serde_json::to_string(&payload).unwrap(),
            cwd: "/tmp/hooks-test".into(),
            hook_pid: std::process::id(),
            env: env.clone(),
        };
        with_frame_env(&frame, FrameAttempt::First, || {
            super::attach_context(
                &store,
                adapter,
                rimz::RuntimeOwnerKind::Agent,
                "PostToolUse",
                &payload,
                None,
            )
        })
    };
    let reply = |text: String| {
        rimz::agents::HookReply::Json(
            serde_json::json!({"hookSpecificOutput":{"hookEventName":"PostToolUse", "additionalContext":format!("<system_reminder>\n{text}\n</system_reminder>")}}),
        )
    };
    assert_eq!(
        feed(),
        reply(format!(
            "2m left. Wrap up now: finish only what is in flight, then write what is done, what is unverified, and what remains to `{}`.",
            path.display()
        ))
    );
    record = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    record.deadline_at = Some(jiff::Timestamp::now() - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    assert_eq!(
        feed(),
        reply(format!(
            "Time is up. Stop now and write what is done, what is unverified, and what remains to `{}`. End your turn.",
            path.display()
        ))
    );
}

#[test]
fn mid_turn_harness_prompt_preserves_open_turn_and_shows_final_reply_in_all_text_views() {
    use rimz::hook_drain::{FrameAttempt, with_frame_env};
    use rimz::store::message::{
        DeliveryGate, MessageBody, MessageRecord, MessageSender, MessageStatus, SoftCompactStep,
    };

    let agent = rimz::agents::definition_by_kind("antigravity").unwrap();
    let workspace = hooks_test_workspace(None);
    let workspace_id = || workspace.workspace_id.clone();
    let apply =
        |store: &rimz::Store, event_name: &str, payload: &serde_json::Value, mut decoded| {
            let frame = rimz::store::ingress::HookIngress {
                soft_compact_claim: None,
                boot_id: None,
                schema_version: "1".into(),
                event_id: rimz::ids::EventId::new(),
                ts: jiff::Timestamp::now(),
                source: rimz::ids::AgentKind::new_unchecked("antigravity"),
                event: Some(event_name.into()),
                payload: payload.to_string(),
                cwd: workspace.project_root.clone(),
                hook_pid: std::process::id(),
                env: Default::default(),
            };
            let recovered = store.read_events().unwrap();
            with_frame_env(&frame, FrameAttempt::First, || {
                rimz::hook_drain::testkit::handle_lifecycle_frame(
                    &workspace,
                    &frame.cwd,
                    store,
                    agent,
                    &mut decoded,
                    payload,
                    rimz::agents::HookIngressOwner::agent(Some(std::process::id())),
                    None,
                    &recovered,
                )
                .unwrap();
            });
        };

    #[derive(Clone, Copy)]
    enum MidTurnCase {
        CompactionContinue,
        ReminderSnapshot,
    }

    for recorded_opener in [false, true] {
        for case in [
            MidTurnCase::CompactionContinue,
            MidTurnCase::ReminderSnapshot,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let paths = rimz::disk::paths::StatePaths::under(workspace_id(), dir.path()).unwrap();
            let runtime =
                rimz::disk::paths::RuntimePaths::under(workspace_id(), dir.path()).unwrap();
            let store = rimz::Store::open(paths, runtime).unwrap();
            let session_id = "20f06582-0fde-4cc2-9245-18a4bfd509f0";
            let state =
                rimz::testkit::agent_state("antigravity", session_id, jiff::Timestamp::now());
            let opener_text = "Run all steps and reply ALL_STEPS_DONE.";
            let opener_msg = recorded_opener.then(|| {
                let mut msg = MessageRecord::new(
                    workspace_id(),
                    &state,
                    opener_text.to_owned(),
                    DeliveryGate::Done,
                )
                .with_sender(MessageSender::Human);
                store.queue_message(&msg, &workspace.session_name).unwrap();
                msg.status = MessageStatus::Sent;
                msg.last_sent_at = Some(jiff::Timestamp::now());
                store
                    .record_sent_batch(std::slice::from_ref(&msg), &workspace.session_name)
                    .unwrap();
                msg
            });

            let agy_home = dir.path().join("agy-home");
            let transcript_dir = agy_home
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs");
            std::fs::create_dir_all(&transcript_dir).unwrap();
            let transcript_path = transcript_dir.join("transcript_full.jsonl");
            let login_env = std::collections::BTreeMap::from([(
                "RIMZ_ANTIGRAVITY_HOME".to_owned(),
                agy_home.to_string_lossy().into_owned(),
            )]);

            // Step 1: Turn opens via PreInvocation(inv=0) with either typed or recorded opener.
            let open_transcript = serde_json::json!({
                "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": "2026-11-25T09:30:01Z",
                "content": format!("<USER_REQUEST>\n{opener_text}\n</USER_REQUEST>")
            })
            .to_string();
            std::fs::write(&transcript_path, &open_transcript).unwrap();
            let pre_payload = serde_json::json!({
                "conversationId": session_id,
                "workspacePaths": [workspace.project_root],
                "transcriptPath": transcript_path,
                "invocationNum": 0,
                "initialNumSteps": 1,
                "lastUserInput": opener_text
            });
            let pre_decoded = agent
                .decode_hook("PreInvocation", &pre_payload, &login_env)
                .unwrap();
            apply(&store, "PreInvocation", &pre_payload, pre_decoded);

            let expected_opener: Vec<_> = opener_msg
                .as_ref()
                .map(|msg| msg.message_id.clone())
                .into_iter()
                .collect();
            assert_eq!(
                rimz::store::agent_context::read_one(
                    store.runtime_paths(),
                    "antigravity",
                    session_id
                )
                .map(|record| record.context.turn_opened_by)
                .unwrap_or_default(),
                expected_opener
            );

            // Step 2: Mid-turn harness text arrives (either CompactionEnded continue or reminder
            // snapshot).
            let (mid_text, mid_id) = match case {
                MidTurnCase::CompactionContinue => {
                    let mut command = MessageRecord::new(
                        workspace_id(),
                        &state,
                        "/compact".to_owned(),
                        DeliveryGate::Done,
                    )
                    .with_body(MessageBody::Command)
                    .with_sender(MessageSender::System)
                    .with_automated(true);
                    let mut tail = MessageRecord::new(
                        workspace_id(),
                        &state,
                        "continue".to_owned(),
                        DeliveryGate::Done,
                    )
                    .with_sender(MessageSender::System)
                    .with_automated(true);
                    tail.follows_command = Some(command.message_id.clone());
                    tail.soft_compact = Some(SoftCompactStep::Continue);
                    let mut tail = store
                        .queue_message_with_tail(&command, &tail, &workspace.session_name)
                        .unwrap();
                    command.status = MessageStatus::Sent;
                    command.last_sent_at = Some(jiff::Timestamp::now());
                    tail.status = MessageStatus::Sent;
                    tail.last_sent_at = Some(jiff::Timestamp::now());
                    store
                        .record_sent_batch(&[command, tail.clone()], &workspace.session_name)
                        .unwrap();
                    let mid_transcript = [
                        open_transcript.clone(),
                        serde_json::json!({
                            "step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                            "status": "DONE", "created_at": "2026-11-25T09:30:13Z",
                            "content": "<USER_REQUEST>\n/compact continue\n</USER_REQUEST>"
                        })
                        .to_string(),
                        serde_json::json!({
                            "step_index": 2, "source": "SYSTEM", "type": "CHECKPOINT",
                            "status": "DONE", "created_at": "2026-11-25T09:30:20Z",
                            "content": "# Resuming from a compaction"
                        })
                        .to_string(),
                        serde_json::json!({
                            "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE",
                            "status": "DONE", "created_at": "2026-11-25T09:30:25Z",
                            "content": "ALL_STEPS_DONE"
                        })
                        .to_string(),
                    ]
                    .join("\n");
                    std::fs::write(&transcript_path, &mid_transcript).unwrap();
                    let post_payload = serde_json::json!({
                        "conversationId": session_id,
                        "workspacePaths": [workspace.project_root],
                        "transcriptPath": transcript_path,
                        "invocationNum": 1,
                        "initialNumSteps": 1,
                        "lastUserInput": "/compact continue"
                    });
                    let post_decoded = agent
                        .decode_hook("PostInvocation", &post_payload, &login_env)
                        .unwrap();
                    apply(&store, "PostInvocation", &post_payload, post_decoded);
                    ("continue", tail.message_id)
                }
                MidTurnCase::ReminderSnapshot => {
                    let reminder_text = "Your context is getting high. Wrap up and compact.";
                    let mut reminder = MessageRecord::new(
                        workspace_id(),
                        &state,
                        reminder_text.to_owned(),
                        DeliveryGate::Any,
                    )
                    .with_sender(MessageSender::System)
                    .with_automated(true);
                    reminder.soft_compact = Some(SoftCompactStep::WrapUp);
                    store
                        .queue_message(&reminder, &workspace.session_name)
                        .unwrap();
                    reminder.status = MessageStatus::Sent;
                    reminder.last_sent_at = Some(jiff::Timestamp::now());
                    store
                        .record_sent_batch(std::slice::from_ref(&reminder), &workspace.session_name)
                        .unwrap();
                    let mid_transcript = [
                        open_transcript.clone(),
                        serde_json::json!({
                            "step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                            "status": "DONE", "created_at": "2026-11-25T09:30:13Z",
                            "content": format!("<USER_REQUEST>\n{reminder_text}\n</USER_REQUEST>")
                        })
                        .to_string(),
                        serde_json::json!({
                            "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE",
                            "status": "DONE", "created_at": "2026-11-25T09:30:20Z",
                            "content": "ALL_STEPS_DONE"
                        })
                        .to_string(),
                    ]
                    .join("\n");
                    std::fs::write(&transcript_path, &mid_transcript).unwrap();
                    let post_payload = serde_json::json!({
                        "conversationId": session_id,
                        "workspacePaths": [workspace.project_root],
                        "transcriptPath": transcript_path,
                        "invocationNum": 1,
                        "initialNumSteps": 1,
                        "lastUserInput": reminder_text
                    });
                    let post_decoded = agent
                        .decode_hook("PostInvocation", &post_payload, &login_env)
                        .unwrap();
                    apply(&store, "PostInvocation", &post_payload, post_decoded);
                    (reminder_text, reminder.message_id)
                }
            };

            // Harness mid-turn text must NOT overwrite turn_opened_by.
            assert_eq!(
                rimz::store::agent_context::read_one(
                    store.runtime_paths(),
                    "antigravity",
                    session_id
                )
                .map(|record| record.context.turn_opened_by)
                .unwrap_or_default(),
                expected_opener,
                "recorded_opener={recorded_opener}: mid-turn harness text must keep open turn opener"
            );

            // Step 3: Turn finishes with final reply ALL_STEPS_DONE.
            let stop_payload = serde_json::json!({
                "conversationId": session_id,
                "workspacePaths": [workspace.project_root],
                "transcriptPath": transcript_path,
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL"
            });
            let stop_decoded = agent
                .decode_hook("Stop", &stop_payload, &login_env)
                .unwrap();
            apply(&store, "Stop", &stop_payload, stop_decoded);

            // Verify raw log keeps both the harness entry (with its id) and ALL_STEPS_DONE with
            // original reply_to.
            let raw = rimz::transcript::read_all(store.paths()).unwrap();
            let reply = raw
                .iter()
                .find(|entry| entry.text == "ALL_STEPS_DONE")
                .expect("ALL_STEPS_DONE recorded");
            assert_eq!(reply.reply_to, expected_opener);
            assert!(
                raw.iter().any(|entry| entry.text == mid_text
                    && entry.message_id.as_ref() == Some(&mid_id)
                    && entry.origin() == rimz::transcript::EntryOrigin::Harness),
                "mid-turn harness entry must remain recorded in log for --json"
            );

            // Verify all three human text views show ALL_STEPS_DONE and hide the harness text.
            for (label, flat, last) in [
                ("transcript", false, None),
                ("transcript --flat", true, None),
                ("transcript -n 6", false, Some(6)),
            ] {
                let rendered = crate::cli::transcript::render_text_view_in_paths(
                    &workspace,
                    store.paths(),
                    Some("@all"),
                    last,
                    flat,
                    crate::cli::transcript::Hidden::Skip,
                )
                .unwrap();
                assert!(
                    rendered.contains("ALL_STEPS_DONE"),
                    "recorded_opener={recorded_opener} view={label}: reply missing:\n{rendered}"
                );
                assert!(
                    rendered.contains(opener_text),
                    "recorded_opener={recorded_opener} view={label}: opener missing:\n{rendered}"
                );
                assert!(
                    !rendered.contains(mid_text),
                    "recorded_opener={recorded_opener} view={label}: harness text leaked:\n{rendered}"
                );
            }
        }
    }

    // Also verify a person's steer and a mixed [harness, person] mid-turn report keep replacing
    // turn_opened_by with the person's id only, and a turn-end continue still owns its own
    // turn.
    {
        let dir = tempfile::tempdir().unwrap();
        let paths = rimz::disk::paths::StatePaths::under(workspace_id(), dir.path()).unwrap();
        let runtime = rimz::disk::paths::RuntimePaths::under(workspace_id(), dir.path()).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let session_id = "0f251024-d1db-4c68-8a51-3ea03faa87d7";
        let state = rimz::testkit::agent_state("antigravity", session_id, jiff::Timestamp::now());
        let agy_home = dir.path().join("agy-home");
        let transcript_dir = agy_home
            .join("brain")
            .join(session_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&transcript_dir).unwrap();
        let transcript_path = transcript_dir.join("transcript_full.jsonl");
        let login_env = std::collections::BTreeMap::from([(
            "RIMZ_ANTIGRAVITY_HOME".to_owned(),
            agy_home.to_string_lossy().into_owned(),
        )]);

        let mut opener_msg = MessageRecord::new(
            workspace_id(),
            &state,
            "initial task".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Human);
        store
            .queue_message(&opener_msg, &workspace.session_name)
            .unwrap();
        opener_msg.status = MessageStatus::Sent;
        opener_msg.last_sent_at = Some(jiff::Timestamp::now());
        store
            .record_sent_batch(std::slice::from_ref(&opener_msg), &workspace.session_name)
            .unwrap();

        let open_row = serde_json::json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": "2026-11-25T09:42:00Z",
            "content": "<USER_REQUEST>\ninitial task\n</USER_REQUEST>"
        })
        .to_string();
        std::fs::write(&transcript_path, &open_row).unwrap();
        let pre_payload = serde_json::json!({
            "conversationId": session_id,
            "workspacePaths": [workspace.project_root],
            "transcriptPath": transcript_path,
            "invocationNum": 0,
            "initialNumSteps": 1,
            "lastUserInput": "initial task"
        });
        let pre_decoded = agent
            .decode_hook("PreInvocation", &pre_payload, &login_env)
            .unwrap();
        apply(&store, "PreInvocation", &pre_payload, pre_decoded);

        // Mixed mid-turn report: harness reminder + human steer in one invocation.
        let mut reminder = MessageRecord::new(
            workspace_id(),
            &state,
            "wrap up soon".to_owned(),
            DeliveryGate::Any,
        )
        .with_sender(MessageSender::System)
        .with_automated(true);
        store
            .queue_message(&reminder, &workspace.session_name)
            .unwrap();
        reminder.status = MessageStatus::Sent;
        reminder.last_sent_at = Some(jiff::Timestamp::now());
        store
            .record_sent_batch(std::slice::from_ref(&reminder), &workspace.session_name)
            .unwrap();

        let mut human_steer = MessageRecord::new(
            workspace_id(),
            &state,
            "also check tests".to_owned(),
            DeliveryGate::Any,
        )
        .with_sender(MessageSender::Human);
        store
            .queue_message(&human_steer, &workspace.session_name)
            .unwrap();
        human_steer.status = MessageStatus::Sent;
        human_steer.last_sent_at = Some(jiff::Timestamp::now());
        store
            .record_sent_batch(std::slice::from_ref(&human_steer), &workspace.session_name)
            .unwrap();

        let mixed_transcript = [
            open_row,
            serde_json::json!({
                "step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": "2026-11-25T09:42:10Z",
                "content": "<USER_REQUEST>\nwrap up soon\n</USER_REQUEST>"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 2, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": "2026-11-25T09:42:11Z",
                "content": "<USER_REQUEST>\nalso check tests\n</USER_REQUEST>"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE",
                "status": "DONE", "created_at": "2026-11-25T09:42:15Z",
                "content": ""
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&transcript_path, &mixed_transcript).unwrap();
        let mixed_payload = serde_json::json!({
            "conversationId": session_id,
            "workspacePaths": [workspace.project_root],
            "transcriptPath": transcript_path,
            "invocationNum": 1,
            "initialNumSteps": 1,
            "lastUserInput": "also check tests"
        });
        let mixed_decoded = agent
            .decode_hook("PostInvocation", &mixed_payload, &login_env)
            .unwrap();
        apply(&store, "PostInvocation", &mixed_payload, mixed_decoded);

        assert_eq!(
            rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", session_id)
                .map(|record| record.context.turn_opened_by)
                .unwrap_or_default(),
            vec![human_steer.message_id.clone()],
            "mixed mid-turn report must replace turn_opened_by with non-harness section ids only"
        );

        // A standalone person's steer in mid-turn replaces turn_opened_by unchanged.
        let mut solo_steer = MessageRecord::new(
            workspace_id(),
            &state,
            "focus on unit tests".to_owned(),
            DeliveryGate::Any,
        )
        .with_sender(MessageSender::Human);
        store
            .queue_message(&solo_steer, &workspace.session_name)
            .unwrap();
        solo_steer.status = MessageStatus::Sent;
        solo_steer.last_sent_at = Some(jiff::Timestamp::now());
        store
            .record_sent_batch(std::slice::from_ref(&solo_steer), &workspace.session_name)
            .unwrap();
        let solo_transcript = [
            mixed_transcript,
            serde_json::json!({
                "step_index": 4, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": "2026-11-25T09:42:20Z",
                "content": "<USER_REQUEST>\nfocus on unit tests\n</USER_REQUEST>"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE",
                "status": "DONE", "created_at": "2026-11-25T09:42:25Z",
                "content": ""
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&transcript_path, &solo_transcript).unwrap();
        let solo_payload = serde_json::json!({
            "conversationId": session_id,
            "workspacePaths": [workspace.project_root],
            "transcriptPath": transcript_path,
            "invocationNum": 2,
            "initialNumSteps": 4,
            "lastUserInput": "focus on unit tests"
        });
        let solo_decoded = agent
            .decode_hook("PostInvocation", &solo_payload, &login_env)
            .unwrap();
        apply(&store, "PostInvocation", &solo_payload, solo_decoded);
        assert_eq!(
            rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", session_id)
                .map(|record| record.context.turn_opened_by)
                .unwrap_or_default(),
            vec![solo_steer.message_id],
            "a person's steer keeps replacing turn_opened_by"
        );

        // Turn-end continue opening its own turn still records its id on turn_opened_by and hides
        // its reply.
        let mut turn_end_continue = MessageRecord::new(
            workspace_id(),
            &state,
            "continue".to_owned(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::System)
        .with_automated(true);
        turn_end_continue.soft_compact = Some(SoftCompactStep::Continue);
        store
            .queue_message(&turn_end_continue, &workspace.session_name)
            .unwrap();
        turn_end_continue.status = MessageStatus::Sent;
        turn_end_continue.last_sent_at = Some(jiff::Timestamp::now());
        store
            .record_sent_batch(
                std::slice::from_ref(&turn_end_continue),
                &workspace.session_name,
            )
            .unwrap();
        let turn_end_transcript = [
            solo_transcript,
            serde_json::json!({
                "step_index": 6, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "status": "DONE", "created_at": "2026-11-25T09:42:40Z",
                "content": "<USER_REQUEST>\n/compact continue\n</USER_REQUEST>"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 7, "source": "MODEL", "type": "PLANNER_RESPONSE",
                "status": "DONE", "created_at": "2026-11-25T09:42:45Z",
                "content": "READY_FOR_NEXT_TASK"
            })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(&transcript_path, &turn_end_transcript).unwrap();
        let continue_pre = serde_json::json!({
            "conversationId": session_id,
            "workspacePaths": [workspace.project_root],
            "transcriptPath": transcript_path,
            "invocationNum": 0,
            "initialNumSteps": 7,
            "lastUserInput": "/compact continue"
        });
        let continue_decoded = agent
            .decode_hook("PreInvocation", &continue_pre, &login_env)
            .unwrap();
        apply(&store, "PreInvocation", &continue_pre, continue_decoded);
        assert_eq!(
            rimz::store::agent_context::read_one(store.runtime_paths(), "antigravity", session_id)
                .map(|record| record.context.turn_opened_by)
                .unwrap_or_default(),
            vec![turn_end_continue.message_id],
            "a continue opening its own turn still replaces turn_opened_by"
        );
        let continue_stop = serde_json::json!({
            "conversationId": session_id,
            "workspacePaths": [workspace.project_root],
            "transcriptPath": transcript_path,
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL"
        });
        let continue_stop_decoded = agent
            .decode_hook("Stop", &continue_stop, &login_env)
            .unwrap();
        apply(&store, "Stop", &continue_stop, continue_stop_decoded);
        let rendered = crate::cli::transcript::render_text_view_in_paths(
            &workspace,
            store.paths(),
            Some("@all"),
            None,
            false,
            crate::cli::transcript::Hidden::Skip,
        )
        .unwrap();
        assert!(
            !rendered.contains("READY_FOR_NEXT_TASK"),
            "turn-end continue's own reply must stay hidden:\n{rendered}"
        );
    }
}

#[test]
fn testkit_lifecycle_entries_write_user_input_to_fixture_root() {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let paths = rimz::StatePaths::for_project_root_under(&repo, dir.path()).unwrap();
    let runtime =
        rimz::disk::paths::RuntimePaths::under(paths.workspace_id.clone(), dir.path()).unwrap();
    let store = rimz::Store::open(paths.clone(), runtime).unwrap();
    let workspace = rimz::ResolvedWorkspace {
        workspace_id: paths.workspace_id.clone(),
        project_root: repo.clone(),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: repo.clone(),
        worktree_branch: Some("main".to_owned()),
        session_name: "hooks-test".to_owned(),
        mux_hint: None,
    };
    store.record_workspace(&workspace).unwrap();
    let adapter = rimz::agents::definition_by_kind("claude").unwrap();
    let owner = rimz::agents::HookIngressOwner::agent(Some(std::process::id()));

    let hook_payload =
        serde_json::json!({"session_id": "s-hook", "cwd": repo, "prompt": "from hook"});
    let mut hook_decoded = decode_hook(adapter, "UserPromptSubmit", &hook_payload);
    handle_lifecycle_hook(
        &workspace,
        &store,
        adapter,
        &mut hook_decoded,
        &hook_payload,
        owner,
        None,
    )
    .unwrap();
    let records = rimz::agents::spending::user_input::load_in(dir.path());
    assert_eq!(
        records.len(),
        1,
        "handle_lifecycle_hook must write user-input records to the store fixture root"
    );
    assert_eq!(records[0].kind.as_str(), "claude");
    assert_eq!(records[0].origin.as_deref(), Some(repo.as_path()));

    let frame_payload =
        serde_json::json!({"session_id": "s-frame", "cwd": repo, "prompt": "from frame"});
    let mut frame_decoded = decode_hook(adapter, "UserPromptSubmit", &frame_payload);
    rimz::hook_drain::testkit::handle_lifecycle_frame(
        &workspace,
        &repo,
        &store,
        adapter,
        &mut frame_decoded,
        &frame_payload,
        owner,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(
        rimz::agents::spending::user_input::load_in(dir.path()).len(),
        2,
        "handle_lifecycle_frame must write user-input records to the store fixture root"
    );

    let mut env = rimz::workspace::pin_env(&paths.workspace_id, &repo);
    env.insert("RIMZ_AGENT_PID".into(), std::process::id().to_string());
    let ingress = rimz::store::ingress::HookIngress {
        soft_compact_claim: None,
        boot_id: None,
        schema_version: "1".into(),
        event_id: rimz::ids::EventId::new(),
        ts: jiff::Timestamp::now(),
        source: rimz::ids::AgentKind::new_unchecked("claude"),
        event: Some("UserPromptSubmit".into()),
        payload: serde_json::json!({"session_id": "s-drain", "cwd": repo, "prompt": "from drain"})
            .to_string(),
        cwd: repo.clone(),
        hook_pid: std::process::id(),
        env,
    };
    let lock = rimz::disk::lock::SharedAppendLock::acquire(&paths.hook_ingress_lock).unwrap();
    let end = rimz::store::ingress::append(&paths, &ingress, &lock).unwrap();
    drop(lock);
    rimz::hook_drain::testkit::with_in_process_apply(|| {
        rimz::hook_drain::drain_through(
            &store,
            end,
            Some(ingress.event_id),
            std::time::Duration::from_secs(5),
        )
    })
    .unwrap();
    assert_eq!(
        rimz::agents::spending::user_input::load_in(dir.path()).len(),
        3,
        "InProcessApplier must write user-input records to the store fixture root"
    );
}
