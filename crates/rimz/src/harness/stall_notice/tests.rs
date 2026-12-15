use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::time::Duration;

use super::*;
use crate::agents::context::PermissionSettle;
use crate::agents::state::StallInterruptMark;
use crate::agents::{
    AgentContext, AgentStatus, AgentTurnError, AskKind, FieldPatch, LocalContextPatch,
    LocalContextRefresh, OpenAsk, PendingWait, PendingWaitTrigger, PermissionMode,
    ProviderCapacity, RateLimitWindow, TurnErrorClass, TurnSettle, TurnSettleOutcome, spec_by_kind,
};
use crate::config::MachineConfig;
use crate::ids::{AskId, MessageId};
use crate::store::run::{ReportTo, RunStatus};

fn now() -> Timestamp {
    "2026-01-01T01:00:00Z".parse().unwrap()
}

fn silent() -> (Vec<AgentState>, RunRecord) {
    let parent = AgentState::stub("claude", "parent", AgentStatus::Idle);
    let mut child = AgentState::stub("codex", "child", AgentStatus::Running);
    child.name = Some("still-silver".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.prompt = Some("gate".to_owned());
    child.last_activity = now() - Duration::from_secs(1_920);
    let mut run = RunRecord::new(
        WorkspaceId::from_project_root(std::path::Path::new("/tmp/stall-notice")),
        child.kind.clone(),
        PermissionMode::Auto,
        "gate".to_owned(),
        "/tmp/stall-notice".into(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.agent_id = Some(child.agent_id.clone());
    run.agent_name = Some("still-silver".to_owned());
    (vec![parent, child], run)
}

fn no_demotion() -> ParkDemotion {
    ParkDemotion::default()
}

fn eligible(run: &RunRecord, agents: &[AgentState]) -> bool {
    unnoticed_stall(run, agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .is_some()
}

#[test]
fn only_a_silent_live_child_run_with_a_live_launcher_is_owed_a_notice() {
    let (agents, run) = silent();
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("silent child owes a notice");
    assert_eq!(stall.child.agent_id.as_str(), "child");
    assert_eq!(stall.parent.agent_id.as_str(), "parent");
    assert_eq!(stall.silent_secs, 1_920);
    assert!(
        unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_921, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    for status in [
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::Canceled,
        RunStatus::TimedOut,
    ] {
        let mut run = run.clone();
        run.status = status;
        assert!(!eligible(&run, &agents), "{status:?}");
    }
    for change in 0..6 {
        let mut run = run.clone();
        match change {
            0 => run.subagent = false,
            1 => run.report_to = ReportTo::Nobody,
            2 => {
                run.agent_id = None;
                run.agent_name = None;
            }
            3 => run.agent_id = Some("missing".into()),
            4 => run.kind = crate::ids::AgentKind::new_unchecked("pi"),
            _ => run.stall_noticed_at = Some(now()),
        }
        assert!(!eligible(&run, &agents), "run condition {change}");
    }
    for change in 0..6 {
        let mut agents = agents.clone();
        match change {
            0 => agents[1].ended_at = Some(now()),
            1 => agents[1].last_activity = now() - Duration::from_secs(1_799),
            2 => agents[1].launch_depth = None,
            3 => agents[0].ended_at = Some(now()),
            4 => agents[1].parent_agent_id = None,
            _ => {
                agents.remove(0);
            }
        }
        assert!(!eligible(&run, &agents), "agent condition {change}");
    }
    for status in [
        AgentStatus::Success,
        AgentStatus::Paused,
        AgentStatus::Failed,
        AgentStatus::Waiting,
    ] {
        let mut agents = agents.clone();
        agents[1].status = status;
        assert!(!eligible(&run, &agents), "{status:?}");
    }
    let mut interrupted = agents.clone();
    interrupted[1].status = AgentStatus::Idle;
    interrupted[1].turn_ended_at = Some(now());
    assert!(!eligible(&run, &interrupted));
    let mut sleeping = agents.clone();
    sleeping[1].status = AgentStatus::Idle;
    sleeping[1].pending_waits.push(PendingWait {
        class: crate::agents::PendingWaitClass::Working,
        name: "wait-command".to_owned(),
        trigger: PendingWaitTrigger::Command {
            command: "cargo test".to_owned(),
            label: None,
        },
        armed_at: Some(now()),
    });
    assert!(!eligible(&run, &sleeping), "an armed wait is not a stall");
    // A displayed error is never silence: a limit pause belongs to the
    // park notice, and an overload pause with retries left to
    // auto-continue.
    for class in [
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedSpendLimit,
    ] {
        let errored = with_turn_error(&agents, class);
        assert!(!eligible(&run, &errored), "{class:?}");
    }
    let overloaded = with_turn_error(&agents, TurnErrorClass::PausedOverloaded);
    assert!(
        unnoticed_stall(&run, &overloaded, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::On
        })
        .is_none()
    );
}

fn with_turn_error(agents: &[AgentState], class: TurnErrorClass) -> Vec<AgentState> {
    let mut errored = agents.to_vec();
    let mut context = AgentContext::new("codex", now());
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: false,
        class,
        at: now() - Duration::from_secs(1_919),
        label: Some("Auto mode is unavailable".to_owned()),
        refill_at: None,
    });
    errored[1].context = Some(context);
    errored
}

#[test]
fn a_stopped_child_nothing_will_retry_is_owed_a_notice() {
    let (agents, run) = silent();
    let owed = |class, continuation| {
        let agents = with_turn_error(&agents, class);
        let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
            continuation
        })?;
        assert_eq!(stall.silent_secs, 1_920);
        Some(stall.cause)
    };
    for class in [
        TurnErrorClass::Failed,
        TurnErrorClass::Unknown,
        TurnErrorClass::NotEntitled,
    ] {
        assert_eq!(
            owed(class, Continuation::On),
            Some(Cause::Stopped),
            "{class:?}"
        );
    }
    let overloaded = TurnErrorClass::PausedOverloaded;
    assert_eq!(owed(overloaded, Continuation::Off), Some(Cause::Stopped));
    assert_eq!(owed(overloaded, Continuation::Spent), Some(Cause::Stopped));
    assert_eq!(
        owed(overloaded, Continuation::On),
        None,
        "auto-continue retries it"
    );
    for class in [
        TurnErrorClass::PausedRateLimit,
        TurnErrorClass::PausedSpendLimit,
    ] {
        for continuation in [Continuation::Off, Continuation::On, Continuation::Spent] {
            assert_eq!(
                owed(class, continuation),
                None,
                "{class:?} {continuation:?}"
            );
        }
    }

    let failed = with_turn_error(&agents, TurnErrorClass::Failed);
    assert!(
        unnoticed_stall(&run, &failed, &no_demotion(), now(), 1_921, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    let mut told = run.clone();
    told.stall_noticed_at = Some(now());
    assert!(
        unnoticed_stall(&told, &failed, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    let mut orphaned = failed.clone();
    orphaned[0].ended_at = Some(now());
    assert!(
        unnoticed_stall(&run, &orphaned, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    // A newer hook clears the marker, and with it the stop.
    let mut resumed = failed;
    resumed[1].last_activity = now();
    assert!(
        unnoticed_stall(&run, &resumed, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
}

#[test]
fn text_names_the_stop_reason_deadline_and_the_parents_moves() {
    let (agents, mut run) = silent();
    run.deadline_at = Some(now() + Duration::from_secs(24 * 60 + 5));
    let agents = with_turn_error(&agents, TurnErrorClass::PausedOverloaded);
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("a stopped child owes a notice");
    assert_eq!(
        text(&stall, &run, now()),
        "@still-silver stopped on a turn error 32m ago: \"Auto mode is unavailable\"; its pane is open. Its run stays open until its deadline in 24m. RimZ will not continue it: look with `rimz pane capture @still-silver`, continue it with `rimz message @still-silver \"continue\"`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
}

fn config_with_window(stalled_after_secs: u32, stall_nudge: bool) -> MachineConfig {
    let mut config = MachineConfig::default();
    config.agents.attention.stalled_after_secs = NonZeroU32::new(stalled_after_secs).unwrap();
    config.harness.stall_nudge = stall_nudge;
    config
}

#[test]
fn detector_carries_the_continuation_it_read_for_a_stopped_child() {
    let (agents, run) = silent();
    let agents = with_turn_error(&agents, TurnErrorClass::PausedOverloaded);
    let config = config_with_window(1_800, true);
    let mut asked = Vec::new();
    notify_parents_with(
        std::slice::from_ref(&run),
        &agents,
        &no_demotion(),
        &run.workspace_id,
        now(),
        &config,
        |_| Continuation::Spent,
        |request| asked.push(request.continuation),
    );
    assert_eq!(asked, [Continuation::Spent]);
}

#[test]
fn a_prompted_child_resting_before_its_first_turn_owes_a_notice() {
    let (mut agents, run) = silent();
    agents[1].status = AgentStatus::Idle;
    agents[1].turn_started_at = Some(agents[1].last_activity);
    assert!(
        unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_921, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("first turn never started");
    assert_eq!(stall.cause, Cause::Silent(ChildStall::NeverStarted));
    assert_eq!(stall.silent_secs, 1_920);
}

#[test]
fn an_unbound_run_finds_its_silent_provisional_child_by_kind_and_name() {
    let (mut agents, mut run) = silent();
    agents[1].agent_id = "launch_child".into();
    run.agent_id = None;
    assert!(
        unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_921, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("provisional child");
    assert_eq!(stall.cause, Cause::Silent(ChildStall::NeverStarted));
    assert_eq!(stall.child.agent_id.as_str(), "launch_child");
    assert_eq!(stall.silent_secs, 1_920);
}

#[test]
fn an_unbound_run_keeps_a_registered_childs_mid_turn_verdict() {
    let (agents, mut run) = silent();
    run.agent_id = None;
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("registered child");
    assert_eq!(stall.child.agent_id.as_str(), "child");
    assert_eq!(stall.cause, Cause::Silent(ChildStall::MidTurn));
}

#[test]
fn provisional_lookup_requires_the_launched_childs_kind_name_and_open_lifetime() {
    let (agents, mut run) = silent();
    run.agent_id = None;
    for change in 0..5 {
        let mut agents = agents.clone();
        let mut run = run.clone();
        match change {
            0 => run.agent_name = Some("missing".to_owned()),
            1 => run.kind = crate::ids::AgentKind::new_unchecked("pi"),
            2 => agents[1].launch_depth = None,
            3 => agents[1].ended_at = Some(now()),
            _ => run.agent_id = Some("missing".into()),
        }
        assert!(!eligible(&run, &agents), "condition {change}");
    }
}

#[test]
fn text_names_the_first_turn_silence_deadline_and_the_parents_moves() {
    let (agents, mut run) = silent();
    run.deadline_at = Some(now() + Duration::from_secs(24 * 60 + 5));
    let stall = UnnoticedStall {
        child: &agents[1],
        parent: &agents[0],
        silent_secs: 1_920,
        cause: Cause::Silent(ChildStall::NeverStarted),
    };
    assert_eq!(
        text(&stall, &run, now()),
        "@still-silver has not started its first turn for 32m; its pane is open. Its run stays open until its deadline in 24m. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
}

#[test]
fn detector_asks_for_one_helper_per_unnoticed_stall() {
    let (agents, run) = silent();
    let mut told = run.clone();
    told.stall_noticed_at = Some(now());
    let mut settled = run.clone();
    settled.status = RunStatus::Completed;
    let config = config_with_window(1_800, true);
    let mut asked = Vec::new();
    notify_parents_with(
        &[told, run.clone(), settled],
        &agents,
        &no_demotion(),
        &run.workspace_id,
        now(),
        &config,
        |_| Continuation::Off,
        |request| asked.push(request.clone()),
    );
    assert_eq!(
        asked,
        [StallNoticeRequest {
            workspace_id: run.workspace_id,
            run_id: run.run_id,
            stalled_after_secs: 1_800,
            no_request_after_secs: 60,
            continuation: Continuation::Off,
        }]
    );
}

#[test]
fn detector_skips_every_parent_notice_when_stall_nudge_is_off() {
    let (mid_turn_agents, run) = silent();
    let mut never_started_agents = mid_turn_agents.clone();
    never_started_agents[1].status = AgentStatus::Idle;
    never_started_agents[1].turn_started_at = Some(never_started_agents[1].last_activity);
    let stopped_agents = with_turn_error(&mid_turn_agents, TurnErrorClass::Failed);
    let off = config_with_window(1_800, false);
    for (label, agents) in [
        ("mid-turn", mid_turn_agents),
        ("never-started", never_started_agents),
        ("stopped", stopped_agents),
    ] {
        let mut asked = Vec::new();
        notify_parents_with(
            std::slice::from_ref(&run),
            &agents,
            &no_demotion(),
            &run.workspace_id,
            now(),
            &off,
            |_| Continuation::Off,
            |request| asked.push(request.clone()),
        );
        assert!(
            asked.is_empty(),
            "{label} child must spawn no parent notice when stall_nudge = false: {asked:?}"
        );
    }
}

#[test]
fn text_names_the_silence_deadline_and_the_parents_moves() {
    let (mut agents, mut run) = silent();
    run.deadline_at = Some(now() + Duration::from_secs(24 * 60 + 5));
    assert_eq!(
        text(
            &unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
                Continuation::Off
            })
            .unwrap(),
            &run,
            now()
        ),
        "@still-silver has been silent for 32m and is still running; its pane is open. Its run stays open until its deadline in 24m. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
    run.deadline_at = Some(now());
    assert!(
        text(
            &unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
                Continuation::Off
            })
            .unwrap(),
            &run,
            now()
        )
        .contains("Its run stays open, past its deadline, until it is stopped.")
    );
    run.deadline_at = None;
    agents[1].name = None;
    agents[1].last_activity = now() - Duration::from_secs(9 * 3_600);
    assert!(
        text(
            &unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
                Continuation::Off
            })
            .unwrap(),
            &run,
            now()
        )
        .starts_with("@child has been silent for 9h")
    );
    assert!(
        text(
            &unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
                Continuation::Off
            })
            .unwrap(),
            &run,
            now()
        )
        .contains("Its run stays open. RimZ will not stop it:")
    );
}

fn codex_auto_permission_wait() -> (Vec<AgentState>, RunRecord, Timestamp) {
    let (mut agents, run) = silent();
    let ask_at = agents[1].last_activity;
    agents[1].status = AgentStatus::Waiting;
    agents[1].mode = Some(PermissionMode::Auto);
    agents[1].waiting_since = Some(ask_at);
    agents[1].open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: AskId::parse("ask_0123456789abcdef").unwrap(),
        kind: AskKind::Permission,
        detail: Some("Run command?".to_owned()),
        native_key: None,
        since: ask_at,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    (agents, run, ask_at)
}

fn assert_window_restarts_from(
    run: &RunRecord,
    agents: &[AgentState],
    release_at: Timestamp,
    first_check_at: Timestamp,
    expected_cause: Cause,
) {
    let due_secs = match expected_cause {
        Cause::Silent(ChildStall::MidTurn) => 1_860,
        Cause::Silent(ChildStall::NeverStarted) | Cause::Stopped => 1_800,
    };
    for at in [
        first_check_at,
        release_at + Duration::from_secs(due_secs - 1),
    ] {
        let notice = unnoticed_stall(run, agents, &no_demotion(), at, 1_800, 60, |_| {
            Continuation::Off
        });
        assert!(
            notice.is_none(),
            "false stall notice at {at} ({:?}s silent)",
            notice.map(|stall| stall.silent_secs)
        );
    }
    let stall = unnoticed_stall(
        run,
        agents,
        &no_demotion(),
        release_at + Duration::from_secs(due_secs),
        1_800,
        60,
        |_| Continuation::Off,
    )
    .expect("full window after release owes a notice");
    assert_eq!(stall.cause, expected_cause);
    assert_eq!(stall.silent_secs, due_secs);
}

#[test]
fn codex_auto_permission_proof_restarts_the_stall_clock() {
    let (mut agents, run, ask_at) = codex_auto_permission_wait();
    assert!(
        unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );

    let release_at = now();
    let mut context = AgentContext::new("codex", release_at);
    context.permission_settle = Some(PermissionSettle {
        ask_since: ask_at,
        at: release_at,
    });
    agents[1].attach_context(Some(context));
    assert_window_restarts_from(
        &run,
        &agents,
        release_at,
        release_at,
        Cause::Silent(ChildStall::MidTurn),
    );
}

#[test]
fn codex_auto_permission_proof_restarts_the_stopped_notice_clock() {
    let (mut agents, run, ask_at) = codex_auto_permission_wait();
    let release_at = now();
    let error_at = release_at + Duration::from_secs(5);
    let mut context = AgentContext::new("codex", error_at);
    context.permission_settle = Some(PermissionSettle {
        ask_since: ask_at,
        at: release_at,
    });
    context.turn_error = Some(AgentTurnError {
        model: None,
        ended_turn: true,
        class: TurnErrorClass::PausedOverloaded,
        at: error_at,
        label: Some("server_overloaded".to_owned()),
        refill_at: None,
    });
    agents[1].attach_context(Some(context));
    assert_window_restarts_from(&run, &agents, release_at, error_at, Cause::Stopped);
}

#[test]
fn cleared_native_wait_marker_restarts_the_stall_clock() {
    let dir = tempfile::tempdir().unwrap();
    let (mut agents, mut run) = silent();
    let runtime = RuntimePaths::under(run.workspace_id.clone(), dir.path()).unwrap();
    agents[1].kind = crate::ids::AgentKind::new_unchecked("droid");
    run.kind = agents[1].kind.clone();
    let ask_at = agents[1].last_activity + Duration::from_secs(5);
    let droid = spec_by_kind("droid").unwrap();

    let wait = LocalContextRefresh {
        context: LocalContextPatch {
            settle: FieldPatch::Set(TurnSettle::new(ask_at, TurnSettleOutcome::NativeWait)),
            ..LocalContextPatch::authoritative_current()
        },
        ..LocalContextRefresh::default()
    };
    crate::store::agent_context::merge_local_context(&runtime, droid, "child", wait, ask_at)
        .unwrap();
    crate::store::agent_context::attach_rest_certificates(&runtime, agents.iter_mut());
    assert!(
        unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none()
    );

    let release_at = now();
    let clear = LocalContextRefresh {
        context: LocalContextPatch::authoritative_current(),
        ..LocalContextRefresh::default()
    };
    crate::store::agent_context::merge_local_context(&runtime, droid, "child", clear, release_at)
        .unwrap();
    crate::store::agent_context::attach_rest_certificates(&runtime, agents.iter_mut());
    assert_window_restarts_from(
        &run,
        &agents,
        release_at,
        release_at,
        Cause::Silent(ChildStall::MidTurn),
    );
}

#[test]
fn delegating_child_owes_no_notice_until_its_own_child_stalls_or_ends() {
    let cases = [
        ("native working", false, 30, None, false),
        ("launched working", true, 30, None, false),
        ("native silent", false, 1_900, None, true),
        ("launched silent", true, 1_900, None, true),
        ("ended grandchild", true, 30, Some(now()), true),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(name, launched, age_secs, ended_at, _)| {
            let (mut agents, run) = silent();
            let mut grandchild = AgentState::stub("codex", "grandchild", AgentStatus::Running);
            grandchild.parent_agent_id = Some(agents[1].agent_id.clone());
            grandchild.parent_agent_kind = Some(agents[1].kind.clone());
            grandchild.launch_depth = launched.then_some(2);
            grandchild.last_activity = now() - Duration::from_secs(age_secs);
            grandchild.ended_at = ended_at;
            agents.push(grandchild);
            (name, eligible(&run, &agents))
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|&(name, _, _, _, expect)| (name, expect))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn child_on_spent_login_window_is_not_owed_a_stall_notice() {
    let (agents, run) = silent();
    let mut capacity = ProviderCapacity::default();
    capacity.windows = vec![RateLimitWindow {
        used_percentage: Some(100),
        duration_mins: Some(300),
        resets_at: Some(now() + Duration::from_secs(3_600)),
        ..Default::default()
    }];
    let demotion = ParkDemotion::new(
        &BTreeMap::from([(agents[1].login_key(), capacity)]),
        BTreeSet::new(),
        now(),
    );
    assert!(
        unnoticed_stall(&run, &agents, &demotion, now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none(),
        "a child paused on a spent login window is not stalled"
    );
}

#[test]
fn mid_turn_notice_waits_for_the_settle_period_while_never_started_and_stopped_do_not() {
    let (mut agents, run) = silent();

    // Mid-turn silence waits for window + 60s, not the bare stall window.
    for silent_secs in [1_800, 1_859] {
        agents[1].last_activity = now() - Duration::from_secs(silent_secs);
        assert!(
            unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
                Continuation::Off
            })
            .is_none(),
            "mid-turn child silent for {silent_secs}s must wait for the 60s settle period"
        );
    }
    agents[1].last_activity = now() - Duration::from_secs(1_860);
    let mid_turn = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("mid-turn child owes a parent notice at window + 60s");
    assert_eq!(mid_turn.cause, Cause::Silent(ChildStall::MidTurn));
    assert_eq!(mid_turn.silent_secs, 1_860);

    // Resuming resets the clock and suppresses the notice.
    let mut resumed = agents.clone();
    resumed[1].last_activity = now() - Duration::from_secs(30);
    assert!(
        unnoticed_stall(&run, &resumed, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none(),
        "a child that resumed owes no parent notice"
    );

    // A delegating child whose grandchild went silent also waits 60s past the window.
    let mut delegating = agents.clone();
    delegating[1].last_activity = now() - Duration::from_secs(2_400);
    let mut grandchild = AgentState::stub("codex", "grandchild", AgentStatus::Running);
    grandchild.parent_agent_id = Some(delegating[1].agent_id.clone());
    grandchild.parent_agent_kind = Some(delegating[1].kind.clone());
    grandchild.launch_depth = Some(2);
    grandchild.last_activity = now() - Duration::from_secs(1_859);
    delegating.push(grandchild);
    assert!(
        unnoticed_stall(&run, &delegating, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_none(),
        "grandchild inside the 60s settle period must hold off the parent notice"
    );
    delegating[2].last_activity = now() - Duration::from_secs(1_860);
    assert!(
        unnoticed_stall(&run, &delegating, &no_demotion(), now(), 1_800, 60, |_| {
            Continuation::Off
        })
        .is_some(),
        "grandchild silent for window + 60s owes the parent notice"
    );

    // Never-started (registered and provisional) is still due at the bare window.
    let mut never_started = agents.clone();
    never_started[1].status = AgentStatus::Idle;
    never_started[1].last_activity = now() - Duration::from_secs(1_800);
    never_started[1].turn_started_at = Some(never_started[1].last_activity);
    let stall = unnoticed_stall(
        &run,
        &never_started,
        &no_demotion(),
        now(),
        1_800,
        60,
        |_| Continuation::Off,
    )
    .expect("registered never-started child is due at the window");
    assert_eq!(stall.cause, Cause::Silent(ChildStall::NeverStarted));
    assert_eq!(stall.silent_secs, 1_800);

    let mut provisional_agents = agents.clone();
    provisional_agents[1].agent_id = "launch_child".into();
    provisional_agents[1].last_activity = now() - Duration::from_secs(1_800);
    let mut provisional_run = run.clone();
    provisional_run.agent_id = None;
    let stall = unnoticed_stall(
        &provisional_run,
        &provisional_agents,
        &no_demotion(),
        now(),
        1_800,
        60,
        |_| Continuation::Off,
    )
    .expect("provisional never-started child is due at the window");
    assert_eq!(stall.cause, Cause::Silent(ChildStall::NeverStarted));
    assert_eq!(stall.silent_secs, 1_800);

    // Stopped-on-error is still due at the bare window.
    let mut stopped = with_turn_error(&agents, TurnErrorClass::Failed);
    stopped[1].last_activity = now() - Duration::from_secs(1_800);
    stopped[1]
        .context
        .as_mut()
        .unwrap()
        .turn_error
        .as_mut()
        .unwrap()
        .at = now() - Duration::from_secs(1_799);
    let stall = unnoticed_stall(&run, &stopped, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .expect("stopped-on-error child is due at the window");
    assert_eq!(stall.cause, Cause::Stopped);
    assert_eq!(stall.silent_secs, 1_800);
}

#[test]
fn text_reports_the_stall_interrupt_mark_only_for_mid_turn_silence() {
    let (mut agents, mut run) = silent();
    run.deadline_at = Some(now() + Duration::from_secs(24 * 60 + 5));

    // Mid-turn with typed mark reports the typed instant.
    agents[1].stall_interrupt = Some(StallInterruptMark {
        message_id: MessageId::new(),
        queued_at: now() - Duration::from_secs(130),
        typed_at: Some(now() - Duration::from_secs(125)),
        settled_at: None,
    });
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .unwrap();
    assert_eq!(
        text(&stall, &run, now()),
        "@still-silver is still silent (32m) after RimZ interrupted it once 2m ago; its pane is open. Its run stays open until its deadline in 24m. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );

    // Mid-turn with queued-only mark falls back to `queued_at`.
    agents[1].stall_interrupt = Some(StallInterruptMark {
        message_id: MessageId::new(),
        queued_at: now() - Duration::from_secs(75),
        typed_at: None,
        settled_at: None,
    });
    let stall = unnoticed_stall(&run, &agents, &no_demotion(), now(), 1_800, 60, |_| {
        Continuation::Off
    })
    .unwrap();
    run.deadline_at = None;
    assert_eq!(
        text(&stall, &run, now()),
        "@still-silver is still silent (32m) after RimZ interrupted it once 1m ago; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );

    // Never-started and stopped-on-error keep their existing sentences even if a mark is present.
    let never_started = UnnoticedStall {
        child: &agents[1],
        parent: &agents[0],
        silent_secs: 1_920,
        cause: Cause::Silent(ChildStall::NeverStarted),
    };
    assert_eq!(
        text(&never_started, &run, now()),
        "@still-silver has not started its first turn for 32m; its pane is open. Its run stays open. RimZ will not stop it: look with `rimz pane capture @still-silver`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
    let stopped_agents = with_turn_error(&agents, TurnErrorClass::Failed);
    let stopped = UnnoticedStall {
        child: &stopped_agents[1],
        parent: &stopped_agents[0],
        silent_secs: 1_920,
        cause: Cause::Stopped,
    };
    assert_eq!(
        text(&stopped, &run, now()),
        "@still-silver stopped on a turn error 32m ago: \"Auto mode is unavailable\"; its pane is open. Its run stays open. RimZ will not continue it: look with `rimz pane capture @still-silver`, continue it with `rimz message @still-silver \"continue\"`, stop it with `rimz subagents stop @still-silver`, or relaunch the task elsewhere."
    );
}
