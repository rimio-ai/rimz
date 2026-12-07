use super::*;
use crate::sidebar::produce::ProduceErr;

fn held(id: &str, session: &str) -> Option<AgentPane> {
    Some(AgentPane {
        pane_id: PaneId::from_parts(MuxName::Zellij, id),
        session_name: "room".to_owned(),
        holder: (
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from(session),
        ),
    })
}

fn pane(id: &str) -> Option<AgentPane> {
    held(id, "planner")
}

fn failed() -> HostingErr {
    HostingErr {
        notices: vec!["skipped tmux".to_owned()],
        source: ProduceErr::PaneDiscovery(crate::mux::MuxErr::SessionNotFound {
            session: "room".to_owned(),
        }),
    }
}

/// Run `find_with` over `answers`, one per read, recording the backend each read
/// was pinned to and the panes woken.
fn run(
    answers: Vec<Result<Option<AgentPane>, HostingErr>>,
) -> (
    Result<AgentPane, FindErr>,
    Vec<Option<MuxName>>,
    Vec<PaneId>,
) {
    let mut answers = answers.into_iter();
    let mut pins = Vec::new();
    let mut woken = Vec::new();
    let found = find_with(
        None,
        |mux| {
            pins.push(mux);
            answers
                .next()
                .expect("no read past the answers")
                .map(|pane| (MuxName::Tmux, pane))
        },
        |pane| {
            woken.push(pane.clone());
            Ok(())
        },
        |_| Ok(()),
    )
    .map(|(pane, ())| pane);
    (found, pins, woken)
}

/// What one `find_with` run under a writer's hold did, in order.
#[derive(Debug, Default, PartialEq)]
struct Steps {
    reads: usize,
    woken: usize,
    locked: usize,
    released: usize,
}

/// A pane lock stand-in that counts its release.
struct Held<'a>(&'a std::cell::RefCell<Steps>);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().released += 1;
    }
}

/// Run `find_with` as `open_writer` does, the wake and the lock failing when told to,
/// over `answers`, one per read.
fn run_writer(
    answers: Vec<Result<Option<AgentPane>, HostingErr>>,
    wake_fails: bool,
    lock_fails: bool,
) -> (Result<AgentPane, FindErr>, Steps) {
    let steps = std::cell::RefCell::new(Steps::default());
    let mut answers = answers.into_iter();
    let found = find_with(
        None,
        |_| {
            steps.borrow_mut().reads += 1;
            answers
                .next()
                .expect("no read past the answers")
                .map(|pane| (MuxName::Tmux, pane))
        },
        |pane| {
            steps.borrow_mut().woken += 1;
            if wake_fails {
                return Err(FindErr::Wake {
                    pane: pane.clone(),
                    source: crate::harness::hibernate::HibernateErr::Store(
                        crate::store::StoreErr::AgentTune("thaw failed".to_owned()),
                    ),
                });
            }
            Ok(())
        },
        |_| {
            if lock_fails {
                return Err(crate::mux::MuxErr::SessionNotFound {
                    session: "room".to_owned(),
                });
            }
            steps.borrow_mut().locked += 1;
            Ok(Held(&steps))
        },
    )
    .map(|(pane, held)| {
        assert_eq!(steps.borrow().released, 0, "the writer comes back held");
        drop(held);
        pane
    });
    (found, steps.into_inner())
}

#[test]
fn a_pane_both_reads_answer_is_found_after_its_wake_on_the_first_reads_backend() {
    let (found, pins, woken) = run(vec![Ok(pane("terminal_1")), Ok(pane("terminal_1"))]);
    assert_eq!(found.unwrap(), pane("terminal_1").unwrap());
    assert_eq!(pins, [None, Some(MuxName::Tmux)]);
    assert_eq!(woken, [PaneId::from_parts(MuxName::Zellij, "terminal_1")]);
}

#[test]
fn the_holder_found_is_the_one_the_second_read_answers_in_the_pane() {
    let (found, _, _) = run(vec![
        Ok(held("terminal_1", "planner")),
        Ok(held("terminal_1", "revived")),
    ]);
    assert_eq!(found.unwrap(), held("terminal_1", "revived").unwrap());
}

#[test]
fn an_agent_hosted_nowhere_refuses_without_a_wake_or_a_second_read() {
    let (found, pins, woken) = run(vec![Ok(None)]);
    assert!(matches!(found, Err(FindErr::Nowhere)), "{found:?}");
    assert_eq!(pins.len(), 1);
    assert!(woken.is_empty());
}

#[test]
fn an_agent_that_moves_or_leaves_during_the_wake_refuses_naming_the_pane_it_left() {
    for after in [pane("terminal_2"), None] {
        let (found, _, woken) = run(vec![Ok(pane("terminal_1")), Ok(after)]);
        assert_eq!(woken.len(), 1);
        match found {
            Err(err @ FindErr::Moved { .. }) => assert_eq!(
                err.to_string(),
                "the agent left pane zellij:terminal_1 while it was woken"
            ),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_failed_read_refuses_before_or_after_the_wake() {
    let (found, _, woken) = run(vec![Err(failed())]);
    assert!(matches!(found, Err(FindErr::Read(_))), "{found:?}");
    assert!(woken.is_empty());
    let (found, _, woken) = run(vec![Ok(pane("terminal_1")), Err(failed())]);
    assert!(matches!(found, Err(FindErr::Read(_))), "{found:?}");
    assert_eq!(woken.len(), 1);
}

#[test]
fn a_writer_both_reads_agree_on_comes_back_locked_after_the_wake() {
    let (found, steps) = run_writer(
        vec![Ok(pane("terminal_1")), Ok(pane("terminal_1"))],
        false,
        false,
    );
    assert_eq!(found.unwrap(), pane("terminal_1").unwrap());
    assert_eq!(
        steps,
        Steps {
            reads: 2,
            woken: 1,
            locked: 1,
            released: 1,
        }
    );
}

#[test]
fn a_writer_for_an_agent_hosted_nowhere_wakes_and_locks_nothing() {
    let (found, steps) = run_writer(vec![Ok(None)], false, false);
    assert!(matches!(found, Err(FindErr::Nowhere)), "{found:?}");
    assert_eq!(
        steps,
        Steps {
            reads: 1,
            ..Steps::default()
        }
    );
}

#[test]
fn a_writer_whose_agent_moves_or_leaves_before_the_second_read_is_released() {
    for after in [pane("terminal_2"), None] {
        let (found, steps) = run_writer(vec![Ok(pane("terminal_1")), Ok(after)], false, false);
        assert!(
            matches!(&found, Err(FindErr::Moved { pane }) if pane.to_string() == "zellij:terminal_1"),
            "{found:?}"
        );
        assert_eq!((steps.locked, steps.released), (1, 1), "{steps:?}");
    }
}

#[test]
fn a_writer_refuses_on_a_failed_read_wake_or_lock_and_holds_nothing() {
    let (found, steps) = run_writer(vec![Err(failed())], false, false);
    assert!(matches!(found, Err(FindErr::Read(_))), "{found:?}");
    assert_eq!((steps.woken, steps.locked), (0, 0));
    let (found, steps) = run_writer(vec![Ok(pane("terminal_1")), Err(failed())], false, false);
    assert!(matches!(found, Err(FindErr::Read(_))), "{found:?}");
    assert_eq!((steps.locked, steps.released), (1, 1));
    let (found, steps) = run_writer(vec![Ok(pane("terminal_1"))], true, false);
    assert!(matches!(found, Err(FindErr::Wake { .. })), "{found:?}");
    assert_eq!((steps.reads, steps.locked), (1, 0));
    let (found, steps) = run_writer(vec![Ok(pane("terminal_1"))], false, true);
    match found {
        Err(err @ FindErr::Lock { .. }) => assert!(
            err.to_string()
                .starts_with("locking pane zellij:terminal_1 for writing: "),
            "{err}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!((steps.reads, steps.woken, steps.locked), (1, 1, 0));
}

#[test]
fn a_pane_lock_a_moved_agent_left_can_be_taken_again() {
    let root = tempfile::tempdir().unwrap();
    let runtime = crate::RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/room")),
        root.path(),
    )
    .unwrap();
    let mut answers = vec![Ok(pane("terminal_1")), Ok(pane("terminal_2"))].into_iter();
    let found = find_with(
        None,
        |_| answers.next().unwrap().map(|pane| (MuxName::Tmux, pane)),
        |_| Ok(()),
        |pane| PaneWriter::open(Some(&runtime), &pane.pane_id, &pane.session_name),
    );
    assert!(matches!(found, Err(FindErr::Moved { .. })));
    let lock = runtime.pane_write_lock(&PaneId::from_parts(MuxName::Zellij, "terminal_1"));
    assert!(
        crate::disk::lock::WorkspaceLock::try_acquire(&lock)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_lazy_kinds_wait_outlasts_the_delivery_window_after_its_resume_stamp() {
    let started = jiff::Timestamp::from_second(1_000).unwrap();
    let timeout = std::time::Duration::from_secs(30);
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%5");
    let pending = |kind: &AgentKind, stamped_at| crate::harness::hibernate::UnloadWakePending {
        kind: kind.clone(),
        agent_id: AgentSessionId::from("sess-1"),
        pane_id: pane_id.clone(),
        requested_at: started,
        stamped_at,
        wrapper_pid: None,
        wrapper_start: None,
    };
    let stamped_at = started + std::time::Duration::from_secs(5);
    let ready_at = stamped_at + crate::store::message::MessageBody::Prompt.delivery_window();
    let codex = AgentKind::new_unchecked("codex");
    assert!(
        wake_ready_deadline(
            started,
            timeout,
            &codex,
            Some(&pending(&codex, Some(stamped_at)))
        ) > ready_at,
        "a kind that reports no start reads ready only after its window"
    );
    assert_eq!(
        wake_ready_deadline(started, timeout, &codex, Some(&pending(&codex, None))),
        started + timeout,
        "an unstamped wake keeps the timeout"
    );
    let claude = AgentKind::new_unchecked("claude");
    assert_eq!(
        wake_ready_deadline(
            started,
            timeout,
            &claude,
            Some(&pending(&claude, Some(stamped_at)))
        ),
        started + timeout,
        "a reporting kind waits for its start hook within the timeout"
    );
}

#[test]
fn evaluate_wake_readiness_tracks_pending_stamp_provider_start_and_failures() {
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%5");
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-1");
    let t0 = jiff::Timestamp::from_second(1_000).unwrap();
    let t1 = jiff::Timestamp::from_second(1_001).unwrap();
    let t2 = jiff::Timestamp::from_second(1_002).unwrap();
    let t3 = jiff::Timestamp::from_second(1_005).unwrap();

    let mut agent = crate::testkit::agent_state("claude", "sess-1", t0);
    agent.last_seen = t0;

    let mut pending = crate::harness::hibernate::UnloadWakePending {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        requested_at: t1,
        stamped_at: None,
        wrapper_pid: Some(4242),
        wrapper_start: Some("tok".to_owned()),
    };

    // Between withdrawal (t1) and resume stamp (t2), agent.resumed_at is still None,
    // so readiness MUST keep Waiting while the wrapper is live.
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&agent),
            &pane_id,
            &kind,
            &agent_id,
            t1,
            |_, _| true,
        ),
        WakeReadiness::Waiting,
        "unstamped wake must wait even while resumed_at is None"
    );

    // Once the wrapper stamps rimz.agent-resumed (t2), a reporting provider keeps waiting
    // past the 3s delivery window until SessionStart clears resumed_at.
    pending.stamped_at = Some(t2);
    agent.resumed_at = Some(t2);
    agent.last_seen = t2;
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&agent),
            &pane_id,
            &kind,
            &agent_id,
            t2 + std::time::Duration::from_secs(10),
            |_, _| true,
        ),
        WakeReadiness::Waiting,
        "reporting provider must wait for SessionStart even past delivery_window"
    );

    // Stale snapshot (resumed_at == None, last_seen < stamped_at) must still wait.
    let mut stale = agent.clone();
    stale.resumed_at = None;
    stale.last_seen = t0;
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&stale),
            &pane_id,
            &kind,
            &agent_id,
            t2,
            |_, _| true,
        ),
        WakeReadiness::Waiting,
        "stale snapshot predating stamped_at must not report ready"
    );

    // Provider SessionStart clears resumed_at and advances last_seen >= stamped_at -> Ready.
    agent.resumed_at = None;
    agent.last_seen = t3;
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&agent),
            &pane_id,
            &kind,
            &agent_id,
            t3,
            |_, _| true,
        ),
        WakeReadiness::Ready
    );

    // Failed resume returning to Stage::Unloaded with wake_error fails fast with the reason.
    let failed_entry = crate::store::hibernate::Entry {
        kind: kind.clone(),
        agent_id: agent_id.clone(),
        pane_id: pane_id.clone(),
        scope: std::path::PathBuf::new(),
        provider_pid: 0,
        frozen_at: t0,
        reclaimed_bytes: 0,
        anon_at_freeze: 0,
        step: 0,
        wake_error: Some("provider exited with code 1 before resuming".to_owned()),
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(t0),
        wrapper_pid: Some(4242),
        wrapper_start: Some("tok".to_owned()),
    };
    // An unload the wake found draining waits, then reads Unloaded once it lands with no
    // failed wake on it, so the wait can request the resume it never got.
    let draining = crate::store::hibernate::Entry {
        stage: crate::store::hibernate::Stage::Unloading,
        wake_error: None,
        unloaded_at: None,
        ..failed_entry.clone()
    };
    let landed = crate::store::hibernate::Entry {
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(t0),
        ..draining.clone()
    };
    for (entry, readiness) in [
        (draining, WakeReadiness::Waiting),
        (landed, WakeReadiness::Unloaded),
    ] {
        assert_eq!(
            evaluate_wake_readiness(
                &[entry],
                None,
                Some(&agent),
                &pane_id,
                &kind,
                &agent_id,
                t3,
                |_, _| true,
            ),
            readiness
        );
    }
    assert!(matches!(
        evaluate_wake_readiness(
            &[failed_entry],
            None,
            Some(&agent),
            &pane_id,
            &kind,
            &agent_id,
            t3,
            |_, _| true,
        ),
        WakeReadiness::Failed(reason) if reason.contains("exited with code 1")
    ));

    // Dead wrapper while still waiting fails fast.
    pending.stamped_at = None;
    assert!(matches!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&stale),
            &pane_id,
            &kind,
            &agent_id,
            t2,
            |_, _| false,
        ),
        WakeReadiness::Failed(reason) if reason.contains("wrapper")
    ));

    // Ended agent fails fast.
    let mut ended = stale;
    ended.ended_at = Some(t2);
    assert!(matches!(
        evaluate_wake_readiness(
            &[],
            Some(&pending),
            Some(&ended),
            &pane_id,
            &kind,
            &agent_id,
            t2,
            |_, _| true,
        ),
        WakeReadiness::Failed(reason) if reason.contains("ended")
    ));

    // Lazy provider (codex, reports_start_on_resume == false) waits one delivery_window after
    // stamped_at.
    let lazy_kind = AgentKind::new_unchecked("codex");
    let mut lazy_agent = crate::testkit::agent_state("codex", "sess-lazy", t0);
    lazy_agent.resumed_at = Some(t2);
    lazy_agent.last_seen = t2;
    let lazy_pending = crate::harness::hibernate::UnloadWakePending {
        kind: lazy_kind.clone(),
        agent_id: lazy_agent.agent_id.clone(),
        pane_id: pane_id.clone(),
        requested_at: t1,
        stamped_at: Some(t2),
        wrapper_pid: Some(4242),
        wrapper_start: Some("tok".to_owned()),
    };
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&lazy_pending),
            Some(&lazy_agent),
            &pane_id,
            &lazy_kind,
            &lazy_agent.agent_id,
            t2,
            |_, _| true,
        ),
        WakeReadiness::Waiting
    );
    assert_eq!(
        evaluate_wake_readiness(
            &[],
            Some(&lazy_pending),
            Some(&lazy_agent),
            &pane_id,
            &lazy_kind,
            &lazy_agent.agent_id,
            t2 + crate::store::message::MessageBody::Prompt.delivery_window(),
            |_, _| true,
        ),
        WakeReadiness::Ready
    );
}
