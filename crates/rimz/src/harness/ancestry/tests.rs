use super::*;
use crate::agents::AgentStatus;

#[test]
fn launch_focus_preserves_agent_and_background_callers() {
    let caller = CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: None,
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    for (background, caller, expected) in [
        (false, None, LaunchFocus::Take),
        (true, None, LaunchFocus::Keep),
        (false, Some(&caller), LaunchFocus::Keep),
        (true, Some(&caller), LaunchFocus::Keep),
    ] {
        assert_eq!(LaunchFocus::resolve(background, caller), expected);
    }
}

#[test]
fn launch_room_refuses_only_a_different_room() {
    use crate::ids::{WorkspaceDirName, WorkspaceId};
    let root = std::path::Path::new("/tmp/x");
    let pinned_id = WorkspaceId::from_project_root(std::path::Path::new("/agents"));
    let target_id = WorkspaceId::from_project_root(root);
    let pinned_name = WorkspaceDirName::mint("agents", &pinned_id, 4);
    let target_name = WorkspaceDirName::mint("x", &target_id, 4);
    let pinned = (&pinned_id, &pinned_name);
    let target = (&target_id, &target_name);
    let mut caller = CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: None,
        pane_id: None,
        name: Some("prompter".to_owned()),
        profile: None,
        role: None,
    };
    for handle in ["prompter", "claude"] {
        let error = check_launch_room(&caller, pinned, target, root)
            .expect_err("different room must refuse");
        assert_eq!(
            error.to_string(),
            format!(
                "launch refused: `--root /tmp/x` resolves to room `{target_name}`, but the caller `@{handle}` lives in room `{pinned_name}`; a child launches in its parent's room. Drop `--root`, and pass `--cwd /tmp/x` to run it there."
            )
        );
        caller.name = None;
    }
    assert!(check_launch_room(&caller, pinned, pinned, root).is_ok());
}

#[test]
fn distinguishes_peers_subagents_and_chain_limits() {
    assert_eq!(resolve_launch_ancestry(None, false, 3).unwrap(), None);

    let root = crate::agents::AgentState::stub("claude", "root", AgentStatus::Running);
    assert_eq!(
        resolve_launch_ancestry(Some(&root), false, 3).unwrap(),
        Some(LaunchAncestry::Peer {
            launch_generation: 1,
            launched_by: Some(crate::agents::LaunchedBy {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: AgentSessionId::from("root"),
            }),
        })
    );
    assert_eq!(
        resolve_launch_ancestry(Some(&root), true, 0).unwrap(),
        Some(LaunchAncestry::Subagent {
            parent_agent_id: AgentSessionId::from("root"),
            parent_agent_kind: AgentKind::new_unchecked("claude"),
            launch_generation: 1,
        })
    );

    let mut peer = crate::agents::AgentState::stub("codex", "peer", AgentStatus::Running);
    peer.launch_depth = Some(3);
    let error = resolve_launch_ancestry(Some(&peer), false, 3).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("3 launches deep"));
    assert!(message.contains("maximum chain length of 3"));
    assert!(message.contains("do not retry"));

    assert_eq!(
        resolve_launch_ancestry(Some(&peer), true, 3).unwrap(),
        Some(LaunchAncestry::Subagent {
            parent_agent_id: AgentSessionId::from("peer"),
            parent_agent_kind: AgentKind::new_unchecked("codex"),
            launch_generation: 4,
        })
    );

    let mut child = crate::agents::AgentState::stub("codex", "child", AgentStatus::Running);
    child.parent_agent_id = Some(AgentSessionId::from("root"));
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.launch_depth = Some(1);
    for subagent in [false, true] {
        assert_eq!(
            resolve_launch_ancestry(Some(&child), subagent, 3).unwrap_err(),
            LaunchAncestryError::SubagentCaller
        );
    }
}

#[test]
fn caller_uses_durable_identity_and_only_legacy_missing_ids_use_the_pane() {
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%7");
    let mut caller =
        crate::agents::AgentState::stub("claude", "provider-session", AgentStatus::Running);
    caller.launch_id = Some(AgentSessionId::from("launch-stable"));
    caller.pane = Some(crate::pane::PaneRef::from_id(pane_id.clone()));
    let agents = vec![caller];
    let durable = CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: Some(AgentSessionId::from("launch-stable")),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let legacy = CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: None,
        pane_id: Some(pane_id.clone()),
        name: None,
        profile: None,
        role: None,
    };

    assert_eq!(
        resolve_launch_caller(&agents, &durable).unwrap().agent_id,
        "provider-session"
    );
    assert_eq!(
        resolve_launch_caller(&agents, &legacy).unwrap().agent_id,
        "provider-session"
    );
    let stale = CallerIdentity {
        launch_id: Some(AgentSessionId::from("stale-launch")),
        pane_id: Some(pane_id.clone()),
        ..legacy.clone()
    };
    assert!(resolve_launch_caller(&agents, &stale).is_err());

    let wrong_kind = CallerIdentity {
        kind: AgentKind::new_unchecked("codex"),
        ..legacy.clone()
    };
    assert!(resolve_launch_caller(&agents, &wrong_kind).is_err());

    let mut duplicate = agents[0].clone();
    duplicate.agent_id = AgentSessionId::from("duplicate");
    assert!(resolve_launch_caller(&[agents[0].clone(), duplicate], &legacy).is_err());
}

#[test]
fn caller_identity_matches_live_agent_owner_and_start_token() {
    let mut agent = owned_agent("claude", "provider-session", 42, Some("start-42"));
    agent.launch_id = Some(AgentSessionId::from("launch-stable"));
    agent.name = Some("architect".to_owned());
    agent.profile = Some("planner".to_owned());
    agent.role = Some("lead".to_owned());

    let identity = from_ancestors(&[agent], &[42], None, |pid| Some(format!("start-{pid}")))
        .expect("matching owner");

    assert_eq!(identity.kind, AgentKind::new_unchecked("claude"));
    assert_eq!(
        identity.launch_id,
        Some(AgentSessionId::from("launch-stable"))
    );
    assert_eq!(identity.name.as_deref(), Some("architect"));
    assert_eq!(identity.profile.as_deref(), Some("planner"));
    assert_eq!(identity.role.as_deref(), Some("lead"));
}

#[test]
fn caller_identity_matches_compatible_start_tokens_and_rejects_cross_ns() {
    let bare = owned_agent("claude", "bare-session", 42, Some("12345"));
    assert!(
        from_ancestors(&[bare], &[42], None, |_| {
            Some("ns:4026531836:12345".to_owned())
        })
        .is_some()
    );

    let tagged = owned_agent("claude", "tagged-session", 42, Some("ns:4026531836:12345"));
    assert!(
        from_ancestors(std::slice::from_ref(&tagged), &[42], None, |_| {
            Some("12345".to_owned())
        })
        .is_some()
    );
    assert!(
        from_ancestors(&[tagged], &[42], None, |_| {
            Some("ns:4026539999:12345".to_owned())
        })
        .is_none()
    );
}

#[test]
fn launch_id_resolves_to_the_live_row_and_stamps_the_launch() {
    let mut old = crate::agents::AgentState::stub("codex", "a-old", AgentStatus::Idle);
    old.launch_id = Some(AgentSessionId::from("launch-parent"));
    old.ended_at = Some(jiff::Timestamp::from_second(100).unwrap());
    let mut new = old.clone();
    new.agent_id = AgentSessionId::from("z-new");
    new.ended_at = None;
    let identity = CallerIdentity {
        kind: old.kind.clone(),
        launch_id: old.launch_id.clone(),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let agents = [old, new];
    for id in ["launch-parent", "a-old"] {
        let caller = resolve_launch_caller(
            &agents,
            &CallerIdentity {
                launch_id: Some(AgentSessionId::from(id)),
                ..identity.clone()
            },
        )
        .unwrap();
        assert_eq!(caller.agent_id, "z-new");
        assert_eq!(
            resolve_launch_ancestry(Some(caller), true, 3).unwrap(),
            Some(LaunchAncestry::Subagent {
                parent_agent_id: AgentSessionId::from("launch-parent"),
                parent_agent_kind: identity.kind.clone(),
                launch_generation: 1,
            })
        );
    }

    let mut molted_old = crate::agents::AgentState::stub("claude", "m-old", AgentStatus::Idle);
    molted_old.launch_id = Some(AgentSessionId::from("launch-molted"));
    molted_old.ended_at = Some(jiff::Timestamp::from_second(100).unwrap());
    let mut molted_new = crate::agents::AgentState::stub("codex", "m-new", AgentStatus::Idle);
    molted_new.launch_id = Some(AgentSessionId::from("launch-molted"));
    let molted = [molted_old, molted_new];
    let claude_caller = CallerIdentity {
        kind: AgentKind::new_unchecked("claude"),
        launch_id: Some(AgentSessionId::from("launch-molted")),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let codex_caller = CallerIdentity {
        kind: AgentKind::new_unchecked("codex"),
        ..claude_caller.clone()
    };
    assert_eq!(
        resolve_launch_caller(&molted, &claude_caller),
        Err(LaunchAncestryError::UnresolvedCaller)
    );
    assert_eq!(
        resolve_launch_caller(&molted, &codex_caller)
            .unwrap()
            .agent_id,
        "m-new"
    );
}

#[test]
fn caller_identity_rejects_non_agent_and_stale_owners() {
    let mut ended = owned_agent("claude", "ended", 10, None);
    ended.ended_at = Some(jiff::Timestamp::now());

    let mut provider_subagent = owned_agent("claude", "child", 11, None);
    provider_subagent.parent_agent_id = Some(AgentSessionId::from("parent"));

    let mut daemon = owned_agent("codex", "daemon", 12, None);
    daemon.runtime_owner.as_mut().unwrap().kind = crate::pane::RuntimeOwnerKind::Daemon;

    let mismatched = owned_agent("claude", "reused", 13, Some("old-start"));
    let agents = [ended, provider_subagent, daemon, mismatched];

    assert!(from_ancestors(&agents, &[99], None, |_| None).is_none());
    assert!(
        from_ancestors(&agents, &[10, 11, 12, 13], None, |pid| {
            (pid == 13).then(|| "new-start".to_owned())
        })
        .is_none()
    );
}

#[test]
fn caller_identity_prefers_the_nearest_matching_ancestor() {
    let farther = owned_agent("claude", "farther", 20, None);
    let nearest = owned_agent("codex", "nearest", 10, None);

    let identity =
        from_ancestors(&[farther, nearest], &[10, 20], None, |_| None).expect("matching ancestor");

    assert_eq!(identity.kind, AgentKind::new_unchecked("codex"));
}

#[test]
fn caller_identity_prefers_the_ambient_pane_for_a_shared_owner() {
    let first_pane = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%1");
    let ambient_pane = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%2");
    let mut first = owned_agent("claude", "first", 42, None);
    first.name = Some("first".to_owned());
    first.pane = Some(crate::pane::PaneRef::from_id(first_pane));
    let mut ambient = owned_agent("claude", "ambient", 42, None);
    ambient.name = Some("ambient".to_owned());
    ambient.pane = Some(crate::pane::PaneRef::from_id(ambient_pane.clone()));

    let identity = from_ancestors(&[first, ambient], &[42], Some(&ambient_pane), |_| None)
        .expect("shared owner");

    assert_eq!(identity.name.as_deref(), Some("ambient"));
    assert_eq!(identity.pane_id.as_ref(), Some(&ambient_pane));
}

fn link(id: &str) -> crate::agents::LaunchedBy {
    crate::agents::LaunchedBy {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from(id),
    }
}

fn launched(id: &str, by: &str) -> crate::agents::AgentState {
    let mut agent = crate::agents::AgentState::stub("claude", id, AgentStatus::Idle);
    agent.launched_by = Some(link(by));
    agent
}

#[test]
fn booking_chain_walks_launchers_and_parents_into_a_booked_chain() {
    let booker = launched("booker", "lead");
    let mut lead = crate::agents::AgentState::stub("claude", "lead", AgentStatus::Idle);
    lead.parent_agent_id = Some(AgentSessionId::from("leader"));
    lead.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    lead.launch_depth = Some(1);
    lead.ended_at = Some(jiff::Timestamp::now());
    let mut leader = launched("leader", "unbooked-launcher");
    leader.loop_task = Some("booked".to_owned());
    leader.loop_booked_by = vec![link("first-booker"), link("its-launcher")];
    let mut unbooked = launched("unbooked-launcher", "never-read");
    unbooked.loop_task = Some("unbooked".to_owned());
    let mut member = crate::agents::AgentState::stub("claude", "member", AgentStatus::Idle);
    member.loop_booked_by = vec![link("first-booker")];
    let ids = |chain: Vec<crate::agents::LaunchedBy>| {
        chain
            .into_iter()
            .map(|link| link.agent_id.to_string())
            .collect::<Vec<_>>()
    };
    let agents = [booker.clone(), lead, leader.clone(), unbooked.clone()];

    assert_eq!(
        ids(booking_chain(&agents, &booker)),
        ["booker", "lead", "leader", "first-booker", "its-launcher"],
        "an ended parent is read, and a fired row's stamped chain ends the walk"
    );
    assert_eq!(
        ids(booking_chain(&agents, &unbooked)),
        ["unbooked-launcher", "never-read"],
        "a row with no stamped chain walks on, and an unreadable row ends the walk"
    );
    assert_eq!(
        ids(booking_chain(&agents, &member)),
        ["member", "first-booker"]
    );
    let cycle = [launched("a", "b"), launched("b", "a")];
    assert_eq!(ids(booking_chain(&cycle, &cycle[0])), ["a", "b"]);
    let long = (0..40)
        .map(|n| launched(&n.to_string(), &(n + 1).to_string()))
        .collect::<Vec<_>>();
    assert_eq!(
        ids(booking_chain(&long, &long[0])),
        (0..16).map(|n| n.to_string()).collect::<Vec<_>>()
    );
}

fn owned_agent(
    kind: &str,
    id: &str,
    pid: u32,
    process_start: Option<&str>,
) -> crate::agents::AgentState {
    let mut agent = crate::agents::AgentState::stub(kind, id, AgentStatus::Running);
    agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        id,
        pid,
        process_start.map(ToOwned::to_owned),
    ));
    agent
}

#[test]
#[cfg(unix)]
fn a_step_command_resolves_no_caller_under_a_live_agent_owner_while_a_step_agent_resolves_itself() {
    const CASE_ENV: &str = "RIMZ_TEST_ANCESTRY_STEP_CASE";
    let test_name = concat!(
        "harness::ancestry::tests::",
        "a_step_command_resolves_no_caller_under_a_live_agent_owner_while_a_step_agent_resolves_itself"
    );
    if let Ok(case) = std::env::var(CASE_ENV) {
        let ppid = std::os::unix::process::parent_id();
        let mut owner = owned_agent("claude", "owner-session", ppid, None);
        owner.launch_id = Some(AgentSessionId::from("owner-launch"));
        let agents = [owner];
        match case.as_str() {
            "step-command" | "step-command-empty-kind" => {
                assert_eq!(
                    resolve_caller(&agents),
                    None,
                    "case {case}: step command must not fall through to live agent ancestry"
                );
                assert_eq!(
                    LaunchFocus::resolve(false, None),
                    LaunchFocus::Keep,
                    "case {case}: step command launches must keep focus"
                );
            }
            "step-agent" => {
                let resolved = resolve_caller(&agents)
                    .expect("step agent carrying both variables resolves itself");
                assert_eq!(resolved.kind, AgentKind::new_unchecked("claude"));
                assert_eq!(
                    resolved.launch_id,
                    Some(AgentSessionId::from("step-agent-launch"))
                );
            }
            "blanked-both" => {
                let resolved = resolve_caller(&agents)
                    .expect("blanked variables must still walk process ancestry");
                assert_eq!(
                    resolved.launch_id,
                    Some(AgentSessionId::from("owner-launch"))
                );
                assert_eq!(
                    LaunchFocus::resolve(false, None),
                    LaunchFocus::Take,
                    "blanked RIMZ_WORKFLOW_RUN is not a step command"
                );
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
        (
            "blanked-both",
            &[
                ("RIMZ_WORKFLOW_RUN", Some("")),
                ("RIMZ_AGENT_KIND", Some("")),
                ("RIMZ_AGENT_ID", None),
            ],
        ),
    ];
    let mut failures = Vec::new();
    for (case, envs) in cases {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test_name, "--nocapture"])
            .env(CASE_ENV, case)
            .env_remove("RIMZ_LOOP_FIRE")
            .env_remove("RIMZ_SANDBOX_HOST_PATHS")
            .env_remove("RIMZ_HOST_RELAY");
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
        "step standing ancestry/focus failures:\n{}",
        failures.join("\n")
    );
}
