//! Caller attribution and current-lane facts shared by launch and message paths.

use crate::agents::AgentState;
use crate::ids::LaneName;
use crate::store::message::MessageSender;
use anyhow::{Context, Result};
use std::path::Path;

pub enum CurrentChannel {
    Named(LaneName),
    Derived(LaneName),
    Root(LaneName),
    Unscoped,
}

impl CurrentChannel {
    pub fn as_deref(&self) -> Option<&LaneName> {
        match self {
            Self::Named(name) | Self::Derived(name) | Self::Root(name) => Some(name),
            Self::Unscoped => None,
        }
    }

    pub fn into_name(self) -> Option<LaneName> {
        match self {
            Self::Named(name) | Self::Derived(name) | Self::Root(name) => Some(name),
            Self::Unscoped => None,
        }
    }

    pub fn address_context(&self) -> crate::address::AddressContext {
        crate::address::AddressContext {
            channel: self.as_deref().cloned(),
            origin: match self {
                Self::Derived(_) => crate::address::ChannelOrigin::Directory,
                Self::Root(_) => crate::address::ChannelOrigin::Root,
                Self::Named(_) | Self::Unscoped => crate::address::ChannelOrigin::Stamped,
            },
        }
    }
}

/// The current channel a command runs in: the lane `RIMZ_CHANNEL` names, read
/// as typed input so `root` means trunk, else the caller's stored card
/// channel, else the worktree rule. A human shell at the project root has no
/// current channel. The value keeps its provenance, so create-on-miss launches
/// in place on a derived one.
pub fn current_channel(
    workspace: &crate::ResolvedWorkspace,
    store: Option<&crate::Store>,
) -> CurrentChannel {
    current_channel_with(
        workspace,
        crate::utils::env::var(crate::workspace::ENV_CHANNEL).ok(),
        || {
            let store = store?;
            let caller = resolve_caller(store).ok()??;
            let rows = store
                .runtime_projection(crate::RuntimeScope::Audit)
                .ok()?
                .agents;
            Some((caller, rows))
        },
    )
}

pub fn current_channel_with(
    workspace: &crate::ResolvedWorkspace,
    explicit: Option<String>,
    caller: impl FnOnce() -> Option<(crate::harness::ancestry::CallerIdentity, Vec<AgentState>)>,
) -> CurrentChannel {
    if let Some(channel) = explicit.filter(|channel| !channel.is_empty()) {
        let lane = crate::address::LaneSelector::parse(Some(&channel));
        return match lane.name() {
            None => CurrentChannel::Root(LaneName::trunk()),
            Some(name) => CurrentChannel::Named(name.clone()),
        };
    }
    if let Some((caller, rows)) = caller()
        && let Ok(agent) = crate::harness::ancestry::resolve_launch_caller(&rows, &caller)
        && let Some(channel) = agent.lane_name()
    {
        return if agent.in_trunk() {
            CurrentChannel::Root(channel)
        } else if agent
            .lane
            .as_ref()
            .is_some_and(|lane| lane.name().is_none())
        {
            CurrentChannel::Derived(channel)
        } else {
            CurrentChannel::Named(channel)
        };
    }
    directory_channel(workspace, &workspace.worktree_root)
        .map_or(CurrentChannel::Unscoped, CurrentChannel::Derived)
}

pub fn directory_channel(workspace: &crate::ResolvedWorkspace, cwd: &Path) -> Option<LaneName> {
    crate::harness::lanes::directory_channel(&workspace.project_root, cwd)
}

/// The lane a fresh launch's caller is in: the calling agent's row lane, else
/// a caller-less pane's pin (`RIMZ_CHANNEL` homed at `RIMZ_WORKTREE_PATH`). A
/// harness-owned launch has neither.
pub fn caller_lane(
    project_root: &Path,
    caller: Option<&AgentState>,
    harness_owned: bool,
) -> Option<crate::harness::lanes::CallerLane> {
    use crate::harness::lanes::CallerLane;
    if let Some(caller) = caller {
        return caller.lane.clone().map(CallerLane::Agent);
    }
    if harness_owned {
        return None;
    }
    let pin = pane_pin(project_root)?;
    pin.name().is_some().then_some(CallerLane::Pin(pin))
}

/// The lane name a pane split at `dir` carries on: the calling pane's pin name
/// when `dir` is in the pin's checkout, else none.
pub fn pin_channel_at(project_root: &Path, dir: &Path) -> Option<String> {
    let pin = pane_pin(project_root)?;
    let same_checkout = crate::worktree::own_lane(project_root, dir).path() == pin.path();
    same_checkout.then(|| pin.pin_name())?.map(Into::into)
}

/// The calling pane's pin: its `RIMZ_CHANNEL` adopted at the checkout its
/// `RIMZ_WORKTREE_PATH` classifies into.
fn pane_pin(project_root: &Path) -> Option<crate::ids::Lane> {
    let name = crate::utils::env::var(crate::workspace::ENV_CHANNEL).ok()?;
    let home = crate::utils::env::var_os(crate::workspace::ENV_WORKTREE_PATH)?;
    Some(crate::worktree::own_lane(project_root, Path::new(&home)).adopt(Some(&name)))
}

/// The caller identity for `message`. `--no-from` is deliberately unattributed
/// system text so delivery stays verbatim. RimZ-launched agents carry their
/// identity in the environment; a bare-resumed provider is recognised through
/// its live durable owner in the process ancestry. A workflow step command sends
/// as [`MessageSender::System`]; ordinary shells stay human.
pub fn sender_for(
    caller: Option<&crate::harness::ancestry::CallerIdentity>,
    channel: Option<&LaneName>,
    no_from: bool,
) -> MessageSender {
    if no_from {
        return MessageSender::System;
    }
    let Some(caller) = caller else {
        return if crate::harness::ancestry::workflow_run_env().is_some() {
            MessageSender::System
        } else {
            MessageSender::Human
        };
    };
    MessageSender::Agent {
        agent_id: caller.launch_id.clone(),
        kind: caller.kind.clone(),
        name: caller.name.clone(),
        profile: caller.profile.clone(),
        role: caller.role.clone(),
        channel: channel.cloned(),
    }
}

pub fn resolve_caller(
    store: &crate::Store,
) -> Result<Option<crate::harness::ancestry::CallerIdentity>> {
    let caller = crate::harness::ancestry::CallerIdentity::from_env();
    if caller
        .as_ref()
        .is_some_and(|caller| caller.launch_id.is_some())
    {
        return Ok(caller);
    }
    if caller.is_none() && crate::harness::ancestry::workflow_run_env().is_some() {
        return Ok(None);
    }
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    Ok(resolve_caller_from(&projection.agents, caller))
}

/// The live calling agent `store` resolves in `snapshot`, a starting agent on a
/// provisional launch id included. Refuses an unidentified caller and any
/// session that is over (ended, or a provisional launch that failed).
pub(crate) fn resolve_live_caller<'a>(
    store: &crate::Store,
    snapshot: &'a crate::store::snapshot::SidebarSnapshot,
) -> anyhow::Result<&'a AgentState> {
    let caller = resolve_caller(store)?.ok_or_else(me_unidentified)?;
    let resolved = crate::harness::ancestry::resolve_launch_caller(&snapshot.agents, &caller);
    if resolved.is_err() {
        let audit = store.runtime_projection(crate::RuntimeScope::Audit)?;
        if let Ok(agent) = crate::harness::ancestry::resolve_launch_caller(&audit.agents, &caller)
            && agent.session_over()
        {
            anyhow::bail!("@me requires a live agent; the calling agent has ended");
        }
    }
    let agent = resolved.map_err(|_| me_unidentified())?;
    if agent.session_over() {
        anyhow::bail!("@me requires a live agent; the calling agent has ended");
    }
    Ok(agent)
}

/// The live, registered agent `@me` names: the live caller `store` resolves in
/// `snapshot`, refusing a starting agent whose session has not yet registered.
pub fn resolve_me<'a>(
    store: &crate::Store,
    snapshot: &'a crate::store::snapshot::SidebarSnapshot,
) -> anyhow::Result<&'a AgentState> {
    let agent = resolve_live_caller(store, snapshot)?;
    if agent.agent_id.is_provisional() {
        anyhow::bail!("@me requires a registered session; the calling agent is still starting");
    }
    Ok(agent)
}

/// Why `@me` names no agent: the caller is none RimZ can identify.
pub fn me_unidentified() -> anyhow::Error {
    anyhow::anyhow!("@me requires an agent RimZ can identify; run this command from an agent pane")
}

pub fn resolve_caller_from(
    agents: &[crate::agents::AgentState],
    caller: Option<crate::harness::ancestry::CallerIdentity>,
) -> Option<crate::harness::ancestry::CallerIdentity> {
    let mut caller = caller.or_else(|| {
        if crate::harness::ancestry::workflow_run_env().is_some() {
            None
        } else {
            crate::harness::ancestry::CallerIdentity::from_process_ancestry(agents)
        }
    })?;
    if caller.launch_id.is_none()
        && let Ok(agent) = crate::harness::ancestry::resolve_launch_caller(agents, &caller)
    {
        caller.launch_id = Some(
            agent
                .launch_id
                .clone()
                .unwrap_or_else(|| agent.agent_id.clone()),
        );
    }
    Some(caller)
}

/// The automation stamp a fresh launch carries: an explicit workflow-step stamp first, else a
/// shell step command's workflow run (`RIMZ_WORKFLOW_RUN` without `RIMZ_AGENT_KIND`, except a
/// shell loop task's built-in command wrapper, which keeps loop standing), else a loop fire's
/// `Loop` stamp when requested, else the calling agent's inherited stamp.
///
/// Fails fast when `RIMZ_WORKFLOW_RUN` is malformed or names no readable run in this room or any
/// other recorded room, so a step command never launches unstamped.
pub fn launch_automation(
    state: &crate::StatePaths,
    explicit: Option<crate::agents::Automation>,
    caller: Option<&AgentState>,
    loop_fire: bool,
) -> Result<Option<crate::agents::Automation>> {
    if let Some(stamp) = explicit {
        return Ok(Some(stamp));
    }
    if let Some(stamp) = step_command_automation(state)? {
        return Ok(Some(stamp));
    }
    if loop_fire {
        return Ok(Some(crate::agents::Automation::Loop));
    }
    Ok(caller.and_then(|caller| match caller.automation.clone()? {
        crate::agents::Automation::Workflow {
            workflow,
            step,
            depth,
            ..
        } => Some(crate::agents::Automation::Workflow {
            workflow,
            step,
            depth,
            tier: Some(crate::agents::WorkflowTier::Doorway),
        }),
        other => Some(other),
    }))
}

/// The workflow automation stamp for a `shell` step command (`RIMZ_WORKFLOW_RUN` without
/// `RIMZ_AGENT_KIND`): the calling run's workflow, `shell`, and depth. A shell loop task's
/// built-in command wrapper (`runs_task_command`) returns `None` so it keeps loop standing; a
/// malformed or unreadable `RIMZ_WORKFLOW_RUN` fails fast.
fn step_command_automation(state: &crate::StatePaths) -> Result<Option<crate::agents::Automation>> {
    let Some(raw) = crate::harness::ancestry::workflow_run_env() else {
        return Ok(None);
    };
    let run: crate::ids::WorkflowRunId = raw
        .parse()
        .with_context(|| format!("invalid RIMZ_WORKFLOW_RUN `{raw}`; nothing was launched"))?;
    let record = super::workflow_start::calling_run(state, &run)?;
    if record.runs_task_command() {
        return Ok(None);
    }
    Ok(Some(crate::agents::Automation::Workflow {
        workflow: record.origin.label(),
        step: crate::harness::block::BlockName::Shell.as_str().to_owned(),
        depth: Some(record.depth),
        tier: Some(crate::agents::WorkflowTier::Doorway),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentState, AgentStatus};
    use crate::ids::{AgentKind, AgentSessionId};

    #[test]
    #[cfg(unix)]
    fn a_step_command_suppresses_ancestry_and_sends_as_system() {
        const CASE_ENV: &str = "RIMZ_TEST_CONTEXT_STEP_CASE";
        let test_name = concat!(
            "launcher::context::tests::",
            "a_step_command_suppresses_ancestry_and_sends_as_system"
        );
        if let Ok(case) = std::env::var(CASE_ENV) {
            let ppid = std::os::unix::process::parent_id();
            let mut owner = AgentState::stub("claude", "owner-session", AgentStatus::Running);
            owner.launch_id = Some(AgentSessionId::from("owner-launch"));
            owner.runtime_owner = Some(crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "owner-session",
                ppid,
                None,
            ));
            let agents = [owner];
            match case.as_str() {
                "step-command" | "step-command-empty-kind" => {
                    assert_eq!(
                        resolve_caller_from(&agents, None),
                        None,
                        "case {case}: resolve_caller_from must not walk ancestry in a step command"
                    );
                    assert_eq!(
                        sender_for(None, None, false),
                        MessageSender::System,
                        "case {case}: step command message sender must be System"
                    );
                }
                "blanked-both" => {
                    let resolved = resolve_caller_from(&agents, None)
                        .expect("blanked variables must still walk ancestry");
                    assert_eq!(
                        resolved.launch_id,
                        Some(AgentSessionId::from("owner-launch"))
                    );
                    assert_eq!(
                        sender_for(None, None, false),
                        MessageSender::Human,
                        "blanked RIMZ_WORKFLOW_RUN stays Human when caller is None"
                    );
                }
                "step-agent" => {
                    let caller = crate::harness::ancestry::CallerIdentity {
                        kind: AgentKind::new_unchecked("claude"),
                        launch_id: Some(AgentSessionId::from("step-agent-launch")),
                        pane_id: None,
                        name: Some("worker".to_owned()),
                        profile: None,
                        role: None,
                    };
                    assert!(matches!(
                        sender_for(Some(&caller), None, false),
                        MessageSender::Agent { ref agent_id, .. }
                            if agent_id.as_ref().map(AgentSessionId::as_str)
                                == Some("step-agent-launch")
                    ));
                }
                other => panic!("unknown case {other}"),
            }
            return;
        }

        type EnvCase<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)]);
        let cases: [EnvCase<'_>; 4] = [
            (
                "step-command",
                &[
                    (
                        "RIMZ_WORKFLOW_RUN",
                        Some("wf_0190b8172c0070008000000000000001"),
                    ),
                    ("RIMZ_AGENT_KIND", None),
                    ("RIMZ_AGENT_ID", None),
                ],
            ),
            (
                "step-command-empty-kind",
                &[
                    (
                        "RIMZ_WORKFLOW_RUN",
                        Some("wf_0190b8172c0070008000000000000001"),
                    ),
                    ("RIMZ_AGENT_KIND", Some("")),
                    ("RIMZ_AGENT_ID", Some("")),
                ],
            ),
            (
                "blanked-both",
                &[
                    ("RIMZ_WORKFLOW_RUN", Some("")),
                    ("RIMZ_AGENT_KIND", Some("")),
                    ("RIMZ_AGENT_ID", None),
                ],
            ),
            (
                "step-agent",
                &[
                    (
                        "RIMZ_WORKFLOW_RUN",
                        Some("wf_0190b8172c0070008000000000000001"),
                    ),
                    ("RIMZ_AGENT_KIND", Some("claude")),
                    ("RIMZ_AGENT_ID", Some("step-agent-launch")),
                ],
            ),
        ];
        let mut failures = Vec::new();
        for (case, envs) in cases {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", test_name, "--nocapture"])
                .env(CASE_ENV, case);
            for (key, value) in envs {
                match value {
                    Some(value) => {
                        cmd.env(key, value);
                    }
                    None => {
                        cmd.env_remove(key);
                    }
                }
            }
            let output = cmd.output().unwrap();
            if !output.status.success() {
                failures.push(format!(
                    "{case}: stdout={} stderr={}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "context step standing failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    #[cfg(unix)]
    fn launch_automation_stamps_step_commands_and_fails_fast_on_unreadable_run() {
        use crate::agents::{Automation, WorkflowTier};
        use crate::ids::WorkflowRunId;
        use crate::store::workflow_run::{self, Bounds, LogCursor, Origin, Record, Starter};

        const CASE_ENV: &str = "RIMZ_TEST_LAUNCH_AUTOMATION_CASE";
        const ROOM_A_ENV: &str = "RIMZ_TEST_LAUNCH_AUTOMATION_ROOM_A";
        const ROOM_B_ENV: &str = "RIMZ_TEST_LAUNCH_AUTOMATION_ROOM_B";
        let test_name = concat!(
            "launcher::context::tests::",
            "launch_automation_stamps_step_commands_and_fails_fast_on_unreadable_run"
        );

        let write_run = |state: &crate::StatePaths,
                         id: &WorkflowRunId,
                         origin: Origin,
                         starter: Starter,
                         depth: u32| {
            let paths = state.workflow_run(id);
            std::fs::create_dir_all(&paths.home).unwrap();
            let record = Record {
                version: workflow_run::VERSION,
                id: id.clone(),
                origin,
                checkout: state.root.clone(),
                args: None,
                engine: 1,
                bounds: Bounds {
                    launches: 10,
                    steps: 100,
                    parallel: 4,
                    timeout: None,
                    expires: None,
                    paused: None,
                },
                give_up: None,
                skip_capacity: false,
                launches: 0,
                files: 0,
                log: LogCursor::default(),
                display_log: 0,
                journal: 0,
                covered: None,
                open: Default::default(),
                owed: Vec::new(),
                ended: None,
                created_at: jiff::Timestamp::UNIX_EPOCH,
                starter,
                booked_tier: None,
                parent_run: None,
                depth,
                report: false,
            };
            std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
        };

        if let Ok(case) = std::env::var(CASE_ENV) {
            let room_a = std::path::PathBuf::from(std::env::var(ROOM_A_ENV).unwrap());
            let room_b = std::path::PathBuf::from(std::env::var(ROOM_B_ENV).unwrap());
            let state_a = crate::StatePaths::for_project_root(&room_a).unwrap();
            let state_b = crate::StatePaths::for_project_root(&room_b).unwrap();
            let mut caller = AgentState::stub("claude", "caller-sess", AgentStatus::Running);
            caller.automation = Some(Automation::Workflow {
                workflow: "caller-flow".to_owned(),
                step: "claude".to_owned(),
                depth: Some(1),
                tier: Some(WorkflowTier::Machine),
            });
            let expected_inherited = Some(Automation::Workflow {
                workflow: "caller-flow".to_owned(),
                step: "claude".to_owned(),
                depth: Some(1),
                tier: Some(WorkflowTier::Doorway),
            });
            let explicit = Automation::Workflow {
                workflow: "explicit-flow".to_owned(),
                step: "coder".to_owned(),
                depth: Some(3),
                tier: Some(WorkflowTier::Machine),
            };
            match case.as_str() {
                "explicit-wins-over-bad-env" => {
                    let got = launch_automation(&state_a, Some(explicit.clone()), None, true)
                        .expect("explicit stamp must win before reading RIMZ_WORKFLOW_RUN");
                    assert_eq!(got, Some(explicit));
                }
                "workflow-step-plain" => {
                    let got = launch_automation(&state_a, None, None, false)
                        .expect("readable workflow run must stamp");
                    assert_eq!(
                        got,
                        Some(Automation::Workflow {
                            workflow: "nightly".to_owned(),
                            step: "shell".to_owned(),
                            depth: Some(2),
                            tier: Some(WorkflowTier::Doorway),
                        })
                    );
                }
                "workflow-step-path-origin" => {
                    let got = launch_automation(&state_a, None, None, false)
                        .expect("path-origin workflow run must stamp doorway tier");
                    assert_eq!(
                        got,
                        Some(Automation::Workflow {
                            workflow: room_a.join("doorway/workflow.js").display().to_string(),
                            step: "shell".to_owned(),
                            depth: Some(1),
                            tier: Some(WorkflowTier::Doorway),
                        })
                    );
                }
                "workflow-step-beats-loop-fire" => {
                    let got = launch_automation(&state_a, None, None, true)
                        .expect("task-started workflow step must stamp Workflow, not Loop");
                    assert_eq!(
                        got,
                        Some(Automation::Workflow {
                            workflow: "nightly".to_owned(),
                            step: "shell".to_owned(),
                            depth: Some(2),
                            tier: Some(WorkflowTier::Doorway),
                        })
                    );
                }
                "workflow-step-cross-room" => {
                    let got = launch_automation(&state_b, None, None, false)
                        .expect("cross-room step must locate calling run in room A");
                    assert_eq!(
                        got,
                        Some(Automation::Workflow {
                            workflow: "nightly".to_owned(),
                            step: "shell".to_owned(),
                            depth: Some(2),
                            tier: Some(WorkflowTier::Doorway),
                        })
                    );
                }
                "shell-loop-task-with-fire" => {
                    let got = launch_automation(&state_a, None, None, true)
                        .expect("shell loop task with fire keeps Loop stamp");
                    assert_eq!(got, Some(Automation::Loop));
                }
                "shell-loop-task-handed-off" => {
                    let got = launch_automation(&state_a, None, None, false)
                        .expect("handed-off shell loop task stays unstamped");
                    assert_eq!(got, None);
                }
                "malformed-run-id" => {
                    let err = launch_automation(&state_a, None, None, false)
                        .expect_err("malformed RIMZ_WORKFLOW_RUN must fail fast");
                    let text = format!("{err:#}");
                    assert!(
                        text.contains("RIMZ_WORKFLOW_RUN") && text.contains("not-a-run-id"),
                        "unexpected malformed error: {text}"
                    );
                }
                "unknown-run-id" => {
                    let err = launch_automation(&state_a, None, None, false)
                        .expect_err("unknown RIMZ_WORKFLOW_RUN must fail fast");
                    let text = format!("{err:#}");
                    assert!(
                        text.contains("wf_0190b8172c0070008000000000000099"),
                        "unexpected unknown error: {text}"
                    );
                }
                "corrupt-record" => {
                    let err = launch_automation(&state_a, None, None, false)
                        .expect_err("corrupt record.json must fail fast");
                    let text = format!("{err:#}");
                    assert!(
                        text.contains("reading calling workflow run")
                            && text.contains("RIMZ_WORKFLOW_RUN"),
                        "unexpected corrupt error: {text}"
                    );
                }
                "step-agent-inherits-caller" => {
                    let got = launch_automation(&state_a, None, Some(&caller), false)
                        .expect("step agent must inherit caller automation at doorway tier");
                    assert_eq!(got, expected_inherited);
                }
                "outside-workflow" => {
                    assert_eq!(
                        launch_automation(&state_a, None, None, true).unwrap(),
                        Some(Automation::Loop)
                    );
                    assert_eq!(
                        launch_automation(&state_a, None, Some(&caller), false).unwrap(),
                        expected_inherited
                    );
                    let mut loop_caller =
                        AgentState::stub("claude", "loop-sess", AgentStatus::Running);
                    loop_caller.automation = Some(Automation::Loop);
                    assert_eq!(
                        launch_automation(&state_a, None, Some(&loop_caller), false).unwrap(),
                        Some(Automation::Loop)
                    );
                    assert_eq!(
                        launch_automation(&state_a, None, None, false).unwrap(),
                        None
                    );
                }
                other => panic!("unknown case {other}"),
            }
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let rimz_home = tmp.path().join("rimz-home");
        let room_a = tmp.path().join("room-a");
        let room_b = tmp.path().join("room-b");
        std::fs::create_dir_all(&rimz_home).unwrap();
        std::fs::create_dir_all(&room_a).unwrap();
        std::fs::create_dir_all(&room_b).unwrap();
        let state_a = crate::StatePaths::for_project_root_under(&room_a, &rimz_home).unwrap();
        let state_b = crate::StatePaths::for_project_root_under(&room_b, &rimz_home).unwrap();
        for (state, root) in [(&state_a, &room_a), (&state_b, &room_b)] {
            std::fs::create_dir_all(&state.root).unwrap();
            let resolved =
                crate::WorkspaceResolver::resolve_participant(root, Some(root.clone())).unwrap();
            crate::workspace::record::write(
                state,
                &crate::workspace::record::WorkspaceRecord::from_resolved(&resolved),
            )
            .unwrap();
        }
        let wf_id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000011").unwrap();
        write_run(
            &state_a,
            &wf_id,
            Origin::Name("nightly".to_owned()),
            Starter::Hand,
            2,
        );
        let path_id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000014").unwrap();
        write_run(
            &state_a,
            &path_id,
            Origin::Path(room_a.join("doorway/workflow.js")),
            Starter::Hand,
            1,
        );
        let task_id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000012").unwrap();
        let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
        write_run(
            &state_a,
            &task_id,
            Origin::Script("await shell({ command: 'true' })".to_owned()),
            Starter::Task {
                task: "shell-loop".to_owned(),
                fire,
                evidence: None,
                facts: serde_json::Value::Null,
                manual: false,
                booked_by: Vec::new(),
                booked_tier: None,
                on: None,
            },
            0,
        );
        let corrupt_id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000013").unwrap();
        let corrupt_paths = state_a.workflow_run(&corrupt_id);
        std::fs::create_dir_all(&corrupt_paths.home).unwrap();
        std::fs::write(&corrupt_paths.record, b"{corrupt").unwrap();

        let cases: &[(&str, Option<&str>, Option<&str>)] = &[
            ("explicit-wins-over-bad-env", Some("not-a-run-id"), None),
            ("workflow-step-plain", Some(wf_id.as_str()), None),
            ("workflow-step-path-origin", Some(path_id.as_str()), None),
            ("workflow-step-beats-loop-fire", Some(wf_id.as_str()), None),
            ("workflow-step-cross-room", Some(wf_id.as_str()), None),
            ("shell-loop-task-with-fire", Some(task_id.as_str()), None),
            ("shell-loop-task-handed-off", Some(task_id.as_str()), None),
            ("malformed-run-id", Some("not-a-run-id"), None),
            (
                "unknown-run-id",
                Some("wf_0190b8172c0070008000000000000099"),
                None,
            ),
            ("corrupt-record", Some(corrupt_id.as_str()), None),
            (
                "step-agent-inherits-caller",
                Some("not-a-run-id"),
                Some("claude"),
            ),
            ("outside-workflow", None, None),
        ];
        let mut failures = Vec::new();
        for &(case, wf_run, agent_kind) in cases {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", test_name, "--nocapture"])
                .env(CASE_ENV, case)
                .env(ROOM_A_ENV, &room_a)
                .env(ROOM_B_ENV, &room_b)
                .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_home)
                .env_remove("RIMZ_HOME");
            match wf_run {
                Some(value) => {
                    cmd.env("RIMZ_WORKFLOW_RUN", value);
                }
                None => {
                    cmd.env_remove("RIMZ_WORKFLOW_RUN");
                }
            }
            match agent_kind {
                Some(value) => {
                    cmd.env("RIMZ_AGENT_KIND", value);
                }
                None => {
                    cmd.env_remove("RIMZ_AGENT_KIND");
                }
            }
            let output = cmd.output().unwrap();
            if !output.status.success() {
                failures.push(format!(
                    "{case}: stdout={} stderr={}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "launch_automation failures:\n{}",
            failures.join("\n")
        );
    }
}
