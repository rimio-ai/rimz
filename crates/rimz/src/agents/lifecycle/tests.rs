use super::*;

#[test]
fn terminal_disposition_table_pins_every_signal() {
    for (signal, expected) in [
        (
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            Some(TerminalDisposition::Completed),
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: None,
            },
            Some(TerminalDisposition::Failed),
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                turn_id: None,
            },
            None,
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: true,
                turn_id: None,
            },
            None,
        ),
        (
            LifecycleSignal::TurnInterrupted { turn_id: None },
            Some(TerminalDisposition::Canceled),
        ),
        (LifecycleSignal::Ended, Some(TerminalDisposition::Failed)),
        (LifecycleSignal::Registered, None),
        (LifecycleSignal::TurnStarted { turn_id: None }, None),
        (LifecycleSignal::SubagentStarted, None),
        (LifecycleSignal::SubagentStopped { errored: false }, None),
        (LifecycleSignal::SubagentStopped { errored: true }, None),
        (
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: None,
                turn_id: None,
            },
            None,
        ),
        (
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: crate::agents::lifecycle::AskKind::Permission,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            None,
        ),
        (LifecycleSignal::AskResolved { native_key: None }, None),
        (LifecycleSignal::Compacting, None),
        (
            LifecycleSignal::CompactionEnded {
                auto: None,
                failed: false,
                echo: false,
            },
            None,
        ),
        (LifecycleSignal::Lost, None),
    ] {
        assert_eq!(signal.terminal_disposition(), expected, "{signal:?}");
    }
}

#[test]
fn turn_phase_labels_are_stable() {
    assert_eq!(TurnPhase::Idle.as_str(), "idle");
    assert_eq!(TurnPhase::Reasoning.as_str(), "reasoning");
    assert_eq!(TurnPhase::Acting.as_str(), "acting");
    assert_eq!(TurnPhase::Parked.as_str(), "parked");
}

use crate::agents::testkit::all_signals;

fn state(status: AgentStatus, phase: TurnPhase, compacting: bool) -> LifecycleState {
    LifecycleState {
        status,
        phase,
        compacting,
    }
}

fn tool(edits: bool) -> LifecycleSignal {
    LifecycleSignal::ToolUsed {
        effect: if edits {
            ToolEffect::Editing
        } else {
            ToolEffect::Mutating
        },
        name: None,
        native_key: None,
        turn_id: None,
    }
}

fn turn_end(errored: bool, parked_on_background: bool) -> LifecycleSignal {
    LifecycleSignal::TurnEnded {
        errored,
        parked_on_background,
        turn_id: None,
    }
}

#[track_caller]
fn assert_next(
    label: &str,
    prev: Option<LifecycleState>,
    signal: LifecycleSignal,
    expected: LifecycleState,
) -> Transition {
    let transition = step(prev.as_ref(), None, PriorTurnIds::default(), &signal);
    assert_eq!(transition.next, expected, "{label}");
    transition
}

#[track_caller]
fn assert_legacy(wire: serde_json::Value, expected: LifecycleSignal) {
    assert_eq!(
        serde_json::from_value::<LifecycleSignal>(wire).unwrap(),
        expected
    );
}

#[test]
fn root_turn_edges_follow_the_contract() {
    let idle = state(AgentStatus::Idle, TurnPhase::Idle, false);
    let reasoning = state(AgentStatus::Running, TurnPhase::Reasoning, false);
    let acting = state(AgentStatus::Running, TurnPhase::Acting, false);

    assert_next("registration", None, LifecycleSignal::Registered, idle);
    let started = assert_next(
        "turn start",
        Some(idle),
        LifecycleSignal::TurnStarted { turn_id: None },
        reasoning,
    );
    assert!(started.opened_turn);
    for (label, prev, signal, expected) in [
        ("non-editing work", reasoning, tool(false), reasoning),
        ("first edit", reasoning, tool(true), acting),
        ("no mid-turn re-arm", acting, tool(false), acting),
    ] {
        assert_next(label, Some(prev), signal, expected);
    }
    let reconciled = assert_next("resting tool", Some(idle), tool(true), acting);
    assert_eq!(
        (reconciled.kind, reconciled.opened_turn),
        (
            TransitionKind::Reconciled {
                from: AgentStatus::Idle,
                reason: "tool used outside a running turn",
            },
            true,
        )
    );
    for (label, errored, parked, expected) in [
        (
            "clean end",
            false,
            false,
            state(AgentStatus::Success, TurnPhase::Idle, false),
        ),
        (
            "background park",
            false,
            true,
            state(AgentStatus::Running, TurnPhase::Parked, false),
        ),
        (
            "error",
            true,
            false,
            state(AgentStatus::Failed, TurnPhase::Idle, false),
        ),
        (
            "error beats park",
            true,
            true,
            state(AgentStatus::Failed, TurnPhase::Idle, false),
        ),
    ] {
        assert_next(label, Some(reasoning), turn_end(errored, parked), expected);
    }

    for prior in [
        reasoning,
        state(AgentStatus::Waiting, TurnPhase::Idle, false),
        state(AgentStatus::Running, TurnPhase::Acting, true),
    ] {
        let interrupted = assert_next(
            "interrupted",
            Some(prior),
            LifecycleSignal::TurnInterrupted { turn_id: None },
            idle,
        );
        assert_eq!(
            (interrupted.waiting_cleared, interrupted.compaction_closed),
            (prior.status == AgentStatus::Waiting, prior.compacting,)
        );
    }
}

#[test]
fn interrupted_turn_ignores_only_its_own_trailing_tool_completion() {
    let running = state(AgentStatus::Running, TurnPhase::Acting, false);
    let idle = state(AgentStatus::Idle, TurnPhase::Idle, false);
    let interrupted = step(
        Some(&running),
        None,
        PriorTurnIds::default(),
        &LifecycleSignal::TurnInterrupted {
            turn_id: Some("turn-1".to_owned()),
        },
    );
    assert_eq!(interrupted.next, idle);

    let tool = |turn_id: Option<&str>| LifecycleSignal::ToolUsed {
        effect: ToolEffect::Mutating,
        name: Some("Bash".to_owned()),
        native_key: None,
        turn_id: turn_id.map(ToOwned::to_owned),
    };
    let trailing_ids = PriorTurnIds {
        closed: Some("turn-1"),
        ..PriorTurnIds::default()
    };
    let trailing = step(Some(&idle), None, trailing_ids, &tool(Some("turn-1")));
    assert_eq!(trailing.next, idle);
    assert_eq!(
        trailing.kind,
        TransitionKind::Ignored {
            reason: "tool reported after its turn closed",
        }
    );
    assert!(!trailing.opened_turn);

    for signal in [tool(Some("turn-2")), tool(None)] {
        let progress = step(Some(&idle), None, trailing_ids, &signal);
        assert_eq!(progress.next.status, AgentStatus::Running);
        assert!(progress.opened_turn);
    }
}

#[test]
fn closed_turns_ignore_only_their_own_trailing_tools() {
    let running = state(AgentStatus::Running, TurnPhase::Acting, false);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for errored in [false, true] {
        for parked in [false, true] {
            for close_id in [Some("closed"), None] {
                let close = LifecycleSignal::TurnEnded {
                    errored,
                    parked_on_background: parked,
                    turn_id: close_id.map(str::to_owned),
                };
                let ended = step(Some(&running), None, PriorTurnIds::default(), &close);
                let (_, _, closed) = turn_ids_after(PriorTurnIds::default(), &close, false);
                let closed_id = if parked { None } else { close_id };
                actual.push((closed.clone(), ended.next.status, false, false));
                expected.push((
                    closed_id.map(str::to_owned),
                    ended.next.status,
                    false,
                    false,
                ));
                for tool_id in [Some("closed"), Some("new"), None] {
                    let tool = LifecycleSignal::ToolUsed {
                        effect: ToolEffect::Editing,
                        name: Some("Bash".into()),
                        native_key: None,
                        turn_id: tool_id.map(str::to_owned),
                    };
                    let progress = step(
                        Some(&ended.next),
                        None,
                        PriorTurnIds {
                            closed: closed.as_deref(),
                            ..PriorTurnIds::default()
                        },
                        &tool,
                    );
                    let ignored = closed_id.is_some() && tool_id == closed_id;
                    let status = if ignored || errored {
                        ended.next.status
                    } else {
                        AgentStatus::Running
                    };
                    actual.push((
                        closed.clone(),
                        progress.next.status,
                        matches!(progress.kind, TransitionKind::Ignored { .. }),
                        progress.opened_turn,
                    ));
                    expected.push((
                        closed_id.map(str::to_owned),
                        status,
                        ignored,
                        !ignored && !errored && !parked,
                    ));
                }
            }
        }
    }
    let mut phases = Vec::new();
    let mut held = Vec::new();
    for prior in [
        state(AgentStatus::Idle, TurnPhase::Idle, false),
        state(AgentStatus::Success, TurnPhase::Idle, false),
        state(AgentStatus::Failed, TurnPhase::Idle, false),
        state(AgentStatus::Waiting, TurnPhase::Idle, false),
        state(AgentStatus::Running, TurnPhase::Reasoning, false),
        state(AgentStatus::Running, TurnPhase::Acting, false),
        state(AgentStatus::Running, TurnPhase::Parked, false),
    ] {
        for effect in [ToolEffect::Mutating, ToolEffect::Editing] {
            let trailing = step(
                Some(&prior),
                None,
                PriorTurnIds {
                    closed: Some("closed"),
                    ..PriorTurnIds::default()
                },
                &LifecycleSignal::ToolUsed {
                    effect,
                    name: Some("Bash".into()),
                    native_key: None,
                    turn_id: Some("closed".into()),
                },
            );
            phases.push((trailing.next, trailing.opened_turn));
            held.push((prior, false));
        }
    }
    assert_eq!((actual, phases), (expected, held));
}

#[test]
fn trailing_tools_hold_an_open_compaction_bracket() {
    let prior = state(AgentStatus::Success, TurnPhase::Idle, true);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (id, ignored) in [
        (Some("closed"), true),
        (Some("fresh"), false),
        (None, false),
    ] {
        let transition = step(
            Some(&prior),
            None,
            PriorTurnIds {
                closed: Some("closed"),
                ..PriorTurnIds::default()
            },
            &LifecycleSignal::ToolUsed {
                effect: ToolEffect::Mutating,
                name: Some("Bash".into()),
                native_key: None,
                turn_id: id.map(str::to_owned),
            },
        );
        actual.push((
            transition.next,
            transition.compaction_closed,
            transition.waiting_cleared,
            transition.opened_turn,
            matches!(transition.kind, TransitionKind::Ignored { .. }),
        ));
        expected.push((
            if ignored {
                prior
            } else {
                state(AgentStatus::Running, TurnPhase::Acting, false)
            },
            !ignored,
            false,
            !ignored,
            ignored,
        ));
    }
    assert_eq!(actual, expected);
}

#[test]
fn closed_turn_identity_records_closes_and_clears_at_new_boundaries() {
    let prior = PriorTurnIds {
        closed: Some("old"),
        ..PriorTurnIds::default()
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (signal, opened, closed) in [
        (LifecycleSignal::Registered, false, None),
        (LifecycleSignal::TurnStarted { turn_id: None }, false, None),
        (
            LifecycleSignal::TurnStarted {
                turn_id: Some("new".into()),
            },
            true,
            None,
        ),
        (LifecycleSignal::SubagentStarted, true, None),
        (
            LifecycleSignal::TurnInterrupted { turn_id: None },
            false,
            None,
        ),
        (
            LifecycleSignal::TurnInterrupted {
                turn_id: Some("ended".into()),
            },
            false,
            Some("ended"),
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: false,
                turn_id: Some("ended".into()),
            },
            false,
            Some("ended"),
        ),
        (turn_end(false, false), false, None),
        (turn_end(false, true), false, Some("old")),
        (turn_end(true, true), false, Some("old")),
        (tool(true), true, None),
        (tool(true), false, Some("old")),
    ] {
        actual.push(turn_ids_after(prior, &signal, opened).2);
        expected.push(closed.map(str::to_owned));
    }
    assert_eq!(actual, expected);
}

#[test]
fn turn_reports_correlate_with_the_started_turn_id() {
    let running = state(AgentStatus::Running, TurnPhase::Reasoning, false);
    let success = state(AgentStatus::Success, TurnPhase::Idle, false);
    let started = PriorTurnIds {
        started: Some("prompt-2"),
        superseded: Some("prompt-1"),
        closed: None,
    };
    let ended = |errored, turn_id: Option<&str>| LifecycleSignal::TurnEnded {
        errored,
        parked_on_background: false,
        turn_id: turn_id.map(ToOwned::to_owned),
    };
    let canceled = |turn_id: Option<&str>| LifecycleSignal::TurnInterrupted {
        turn_id: turn_id.map(ToOwned::to_owned),
    };

    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    for (prior, ask_key, late) in [
        (running, None, ended(false, Some("prompt-1"))),
        (running, None, ended(true, Some("prompt-1"))),
        (running, None, canceled(Some("prompt-1"))),
        (
            waiting,
            Some("call-b"),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                turn_id: Some("prompt-1".to_owned()),
            },
        ),
    ] {
        let dropped = step(Some(&prior), ask_key, started, &late);
        assert_eq!(dropped.next, prior, "{late:?}");
        assert_eq!(
            dropped.kind,
            TransitionKind::Ignored {
                reason: "turn report for a turn a later start superseded",
            },
            "{late:?}"
        );
        assert!(dropped.is_superseded_turn_report(), "{late:?}");
        let replayed = Transition {
            kind: TransitionKind::from_replay(&LifecycleTransition::from(dropped.kind)),
            ..dropped
        };
        assert!(replayed.is_superseded_turn_report(), "{late:?}");
    }
    // Pin the persisted wire string directly so rewording the constant cannot
    // silently break crash-recovery replay of older event-log receipts.
    assert_eq!(
        TransitionKind::from_replay(&LifecycleTransition::Ignored {
            reason: "turn report for a turn a later start superseded".to_owned(),
        }),
        TransitionKind::Ignored {
            reason: "turn report for a turn a later start superseded",
        },
    );
    let repeated_cancel = step(Some(&success), None, started, &canceled(Some("prompt-2")));
    assert_eq!(repeated_cancel.next, success);
    assert_eq!(
        repeated_cancel.kind,
        TransitionKind::Ignored {
            reason: "turn cancel after its turn already reported",
        }
    );
    assert!(!repeated_cancel.is_superseded_turn_report());
    let replayed_cancel = Transition {
        kind: TransitionKind::from_replay(&LifecycleTransition::from(repeated_cancel.kind)),
        ..repeated_cancel
    };
    assert_eq!(
        replayed_cancel.kind,
        TransitionKind::Ignored {
            reason: "recovered hook transition",
        }
    );
    assert!(!replayed_cancel.is_superseded_turn_report());

    for (prior, ids, report, expected) in [
        (
            running,
            started,
            canceled(Some("prompt-2")),
            AgentStatus::Idle,
        ),
        (
            running,
            started,
            ended(false, Some("prompt-2")),
            AgentStatus::Success,
        ),
        (
            success,
            started,
            ended(true, Some("prompt-2")),
            AgentStatus::Failed,
        ),
        (running, started, ended(false, None), AgentStatus::Success),
        (
            running,
            started,
            ended(false, Some("prompt-3")),
            AgentStatus::Success,
        ),
        (success, started, canceled(None), AgentStatus::Idle),
        (
            running,
            PriorTurnIds::default(),
            canceled(Some("prompt-1")),
            AgentStatus::Idle,
        ),
    ] {
        let applied = step(Some(&prior), None, ids, &report);
        assert_eq!(
            applied.next.status, expected,
            "{prior:?} {ids:?} {report:?}"
        );
        assert!(
            !matches!(applied.kind, TransitionKind::Ignored { .. }),
            "{report:?}"
        );
        assert!(!applied.is_superseded_turn_report(), "{report:?}");
    }
}

#[test]
fn parked_wait_and_answered_prompt_preserve_boundary_facts() {
    let reasoning = state(AgentStatus::Running, TurnPhase::Reasoning, false);
    let parked = state(AgentStatus::Running, TurnPhase::Parked, false);
    let wait = assert_next(
        "parked wait",
        Some(parked),
        LifecycleSignal::TurnStarted { turn_id: None },
        reasoning,
    );

    let prompt = assert_next(
        "live prompt",
        Some(reasoning),
        LifecycleSignal::TurnStarted { turn_id: None },
        reasoning,
    );
    assert_eq!((wait.opened_turn, prompt.opened_turn), (false, true));

    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let answer = assert_next(
        "answered prompt",
        Some(waiting),
        LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
        state(AgentStatus::Running, TurnPhase::Acting, false),
    );
    assert_eq!((answer.waiting_cleared, answer.opened_turn), (true, false));
}

#[test]
fn keyed_wait_clears_only_for_the_matching_tool() {
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let tool = |native_key: Option<&str>| LifecycleSignal::ToolUsed {
        effect: ToolEffect::Mutating,
        name: None,
        native_key: native_key.map(ToOwned::to_owned),
        turn_id: None,
    };

    let sibling = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &tool(Some("sibling-call")),
    );
    assert_eq!(
        (
            sibling.next,
            sibling.kind,
            sibling.waiting_cleared,
            sibling.opened_turn,
        ),
        (
            waiting,
            TransitionKind::Ignored {
                reason: "sibling tool completed while a keyed ask is open",
            },
            false,
            false,
        )
    );

    for (label, open_ask_key, signal) in [
        (
            "matching keyed tool",
            Some("ask-call"),
            tool(Some("ask-call")),
        ),
        ("keyless ask", None, tool(Some("sibling-call"))),
        ("keyless ask and tool", None, tool(None)),
    ] {
        let transition = step(
            Some(&waiting),
            open_ask_key,
            PriorTurnIds::default(),
            &signal,
        );
        assert_eq!(transition.next.status, AgentStatus::Running, "{label}");
        assert!(transition.waiting_cleared, "{label}");
        assert!(!transition.opened_turn, "{label}");
    }
}

#[test]
fn keyed_wait_ignores_a_keyless_tool() {
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let transition = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &tool(true),
    );
    assert_eq!(transition.next, waiting);
    assert!(matches!(transition.kind, TransitionKind::Ignored { .. }));
    assert!(!transition.waiting_cleared);
    assert!(!transition.opened_turn);
}

#[test]
fn ignored_keyless_tool_preserves_the_compaction_bracket() {
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, true);
    let transition = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &tool(false),
    );
    assert_eq!(transition.next, waiting);
    assert!(matches!(transition.kind, TransitionKind::Ignored { .. }));
    assert!(!transition.compaction_closed);
    assert!(!transition.waiting_cleared);
}

#[test]
fn keyed_wait_closes_at_each_turn_boundary() {
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let boundaries = [
        LifecycleSignal::TurnStarted { turn_id: None },
        turn_end(false, false),
        turn_end(true, false),
        turn_end(true, true),
        LifecycleSignal::TurnInterrupted { turn_id: None },
        LifecycleSignal::Registered,
        LifecycleSignal::Compacting,
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        },
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        },
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: true,
            echo: false,
        },
        LifecycleSignal::Ended,
    ];
    let cleared = boundaries.map(|signal| {
        let transition = step(
            Some(&waiting),
            Some("ask-call"),
            PriorTurnIds::default(),
            &signal,
        );
        (
            transition.waiting_cleared,
            transition.next.status != AgentStatus::Waiting,
        )
    });
    assert_eq!(cleared, [(true, true); 12]);
}

#[test]
fn keyed_wait_holds_through_a_clean_parked_turn_end() {
    for compacting in [false, true] {
        let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, compacting);
        let held = step(
            Some(&waiting),
            Some("ask-call"),
            PriorTurnIds::default(),
            &turn_end(false, true),
        );
        assert_eq!(held.next, waiting, "compacting {compacting}");
        assert!(matches!(held.kind, TransitionKind::Ignored { .. }));
        assert!(!held.waiting_cleared);
        assert!(!held.compaction_closed);
        assert!(!held.opened_turn);
    }

    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let keyless = step(
        Some(&waiting),
        None,
        PriorTurnIds::default(),
        &turn_end(false, true),
    );
    assert_eq!(
        keyless.next,
        state(AgentStatus::Running, TurnPhase::Parked, false)
    );
    assert!(keyless.waiting_cleared);
}

#[test]
fn ask_resolved_closes_only_its_own_waiting_ask() {
    let resolved = |key: &str| LifecycleSignal::AskResolved {
        native_key: Some(key.to_owned()),
    };
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let answered = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &resolved("ask-call"),
    );
    assert_eq!(answered.next.status, AgentStatus::Running);
    assert_eq!(answered.kind, TransitionKind::Normal);
    assert!(answered.waiting_cleared);
    assert!(!answered.opened_turn);

    let keyless = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &LifecycleSignal::AskResolved { native_key: None },
    );
    assert_eq!(keyless.next.status, AgentStatus::Running);
    assert!(keyless.waiting_cleared);

    let other = step(
        Some(&waiting),
        Some("ask-call"),
        PriorTurnIds::default(),
        &resolved("other-call"),
    );
    assert_eq!(
        (other.next, other.kind, other.waiting_cleared),
        (
            waiting,
            TransitionKind::Ignored {
                reason: "ask resolved for another open ask",
            },
            false,
        )
    );

    let settled = [
        AgentStatus::Success,
        AgentStatus::Idle,
        AgentStatus::Failed,
        AgentStatus::Running,
    ]
    .map(|status| Some(state(status, TurnPhase::Idle, false)));
    for prev in settled.into_iter().chain([None]) {
        let transition = step(
            prev.as_ref(),
            None,
            PriorTurnIds::default(),
            &resolved("ask-call"),
        );
        assert_eq!(
            (
                transition.next.status,
                transition.kind,
                transition.opened_turn
            ),
            (
                prev.map_or(AgentStatus::Idle, |state| state.status),
                TransitionKind::Ignored {
                    reason: "ask resolved outside a waiting row",
                },
                false,
            ),
            "{prev:?}"
        );
    }
}

#[test]
fn activity_evidence_reconciles_only_running_and_resting_states() {
    let cases = [
        (Some(AgentStatus::Running), AgentStatus::Running, None),
        (Some(AgentStatus::Waiting), AgentStatus::Running, None),
        (
            Some(AgentStatus::Idle),
            AgentStatus::Running,
            Some(AgentStatus::Idle),
        ),
        (
            Some(AgentStatus::Success),
            AgentStatus::Running,
            Some(AgentStatus::Success),
        ),
        (Some(AgentStatus::Failed), AgentStatus::Failed, None),
        (Some(AgentStatus::Paused), AgentStatus::Paused, None),
        (None, AgentStatus::Running, Some(AgentStatus::Idle)),
    ];

    for (prior, expected, reconciled_from) in cases {
        for (signal, existing_reason, missing_reason) in [
            (
                LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: None,
                    native_key: None,
                    turn_id: None,
                },
                "tool used outside a running turn",
                "tool used before session registered",
            ),
            // The unnamed, non-mutating keyed shape Claude, Qwen, Grok, Copilot,
            // and Pi emit still proves activity and recovers a missed start.
            (
                LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: None,
                    native_key: Some("ask-call".to_owned()),
                    turn_id: None,
                },
                "tool used outside a running turn",
                "tool used before session registered",
            ),
        ] {
            let previous = prior.map(|status| state(status, TurnPhase::Idle, false));
            let transition = step(previous.as_ref(), None, PriorTurnIds::default(), &signal);
            assert_eq!(transition.next.status, expected, "{prior:?} + {signal:?}");
            assert_eq!(
                transition.kind,
                reconciled_from.map_or(TransitionKind::Normal, |from| {
                    TransitionKind::Reconciled {
                        from,
                        reason: if prior.is_some() {
                            existing_reason
                        } else {
                            missing_reason
                        },
                    }
                }),
                "{prior:?} + {signal:?}",
            );
        }
    }
}

#[test]
fn subagent_and_terminal_edges_follow_the_contract() {
    let reasoning = state(AgentStatus::Running, TurnPhase::Reasoning, false);
    let started = assert_next(
        "child start",
        None,
        LifecycleSignal::SubagentStarted,
        reasoning,
    );
    assert!(started.opened_turn);

    for (label, errored, expected) in [
        ("clean child", false, AgentStatus::Success),
        ("errored child", true, AgentStatus::Failed),
    ] {
        assert_next(
            label,
            Some(reasoning),
            LifecycleSignal::SubagentStopped { errored },
            state(expected, TurnPhase::Idle, false),
        );
    }

    for terminal in [AgentStatus::Success, AgentStatus::Failed] {
        let prior = state(terminal, TurnPhase::Idle, false);
        let late_start = step(
            Some(&prior),
            None,
            PriorTurnIds::default(),
            &LifecycleSignal::SubagentStarted,
        );
        assert_eq!(late_start.next, prior, "{terminal:?}");
        assert_eq!(
            late_start.kind,
            TransitionKind::Ignored {
                reason: "subagent start after a terminal stop",
            },
            "{terminal:?}",
        );
        assert!(!late_start.opened_turn, "{terminal:?}");
    }

    let running_start = step(
        Some(&reasoning),
        None,
        PriorTurnIds::default(),
        &LifecycleSignal::SubagentStarted,
    );
    assert_eq!(running_start.next, reasoning);
    assert!(running_start.opened_turn);
    for prior in [
        reasoning,
        state(AgentStatus::Running, TurnPhase::Acting, true),
        state(AgentStatus::Running, TurnPhase::Parked, false),
        state(AgentStatus::Waiting, TurnPhase::Idle, false),
        state(AgentStatus::Success, TurnPhase::Idle, false),
        state(AgentStatus::Idle, TurnPhase::Idle, false),
        state(AgentStatus::Failed, TurnPhase::Idle, false),
        state(AgentStatus::Paused, TurnPhase::Idle, false),
    ] {
        let status = match prior.status {
            AgentStatus::Running | AgentStatus::Waiting => AgentStatus::Failed,
            resting => resting,
        };
        let ended = assert_next(
            "ended",
            Some(prior),
            LifecycleSignal::Ended,
            state(status, TurnPhase::Idle, false),
        );
        assert_eq!(ended.kind, TransitionKind::Normal);
        assert_eq!(ended.compaction_closed, prior.compacting);
        assert_eq!(ended.waiting_cleared, prior.status == AgentStatus::Waiting);
        assert!(!ended.opened_turn);
    }
    let lost = assert_next("lost", Some(reasoning), LifecycleSignal::Lost, reasoning);
    assert_eq!(
        lost.kind,
        TransitionKind::Ignored {
            reason: "session lost (legacy replay marker)",
        },
    );
}

#[test]
fn compaction_bracket_follows_trigger_and_counts_one_close() {
    let reasoning = state(AgentStatus::Running, TurnPhase::Reasoning, false);
    let acting = state(AgentStatus::Running, TurnPhase::Acting, false);
    let opened = assert_next(
        "open",
        Some(acting),
        LifecycleSignal::Compacting,
        state(AgentStatus::Running, TurnPhase::Acting, true),
    );
    assert!(!opened.compaction_closed);

    for (label, prev, auto, expected) in [
        (
            "automatic",
            state(AgentStatus::Running, TurnPhase::Acting, true),
            Some(true),
            acting,
        ),
        (
            "manual",
            state(AgentStatus::Running, TurnPhase::Acting, true),
            Some(false),
            state(AgentStatus::Idle, TurnPhase::Idle, false),
        ),
        (
            "manual after success",
            state(AgentStatus::Success, TurnPhase::Idle, true),
            Some(false),
            state(AgentStatus::Success, TurnPhase::Idle, false),
        ),
        (
            "automatic after success",
            state(AgentStatus::Success, TurnPhase::Idle, true),
            Some(true),
            state(AgentStatus::Success, TurnPhase::Idle, false),
        ),
        (
            "manual after failure",
            state(AgentStatus::Failed, TurnPhase::Idle, true),
            Some(false),
            state(AgentStatus::Failed, TurnPhase::Idle, false),
        ),
        (
            "manual while idle",
            state(AgentStatus::Idle, TurnPhase::Idle, true),
            Some(false),
            state(AgentStatus::Idle, TurnPhase::Idle, false),
        ),
        (
            "unknown",
            state(AgentStatus::Running, TurnPhase::Reasoning, true),
            None,
            reasoning,
        ),
        (
            "attention",
            state(AgentStatus::Failed, TurnPhase::Idle, true),
            Some(true),
            state(AgentStatus::Failed, TurnPhase::Idle, false),
        ),
    ] {
        let transition = assert_next(
            label,
            Some(prev),
            LifecycleSignal::CompactionEnded {
                auto,
                failed: false,
                echo: false,
            },
            expected,
        );
        assert!(transition.compaction_closed, "{label}");
    }

    let resumed = assert_next(
        "auto from idle",
        Some(state(AgentStatus::Idle, TurnPhase::Idle, true)),
        LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        },
        state(AgentStatus::Idle, TurnPhase::Idle, false),
    );
    assert_eq!(
        (resumed.kind, resumed.compaction_closed, resumed.opened_turn,),
        (TransitionKind::Normal, true, false)
    );

    let ignored = assert_next(
        "unbracketed unknown",
        Some(reasoning),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        },
        reasoning,
    );
    assert_eq!(
        (ignored.kind, ignored.compaction_closed),
        (
            TransitionKind::Ignored {
                reason: "compaction end without an open bracket"
            },
            false,
        )
    );
    let manual = assert_next(
        "unbracketed manual",
        Some(acting),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
        state(AgentStatus::Idle, TurnPhase::Idle, false),
    );
    assert!(!manual.compaction_closed);

    let ordinary = assert_next(
        "ordinary close",
        Some(state(AgentStatus::Running, TurnPhase::Acting, true)),
        LifecycleSignal::TurnStarted { turn_id: None },
        reasoning,
    );
    assert_eq!(
        (ordinary.compaction_closed, ordinary.opened_turn),
        (true, true)
    );
}

/// A dismissed ask reaches RimZ through no hook of its own, so the row keeps
/// painting `?` until some later signal disproves it. `PreCompact` is that
/// proof — compaction runs only once the native prompt has released the pane —
/// so it clears the waiting row and lets the compacting head paint. Every other
/// prior status still rides underneath the head untouched.
#[test]
fn compaction_clears_a_waiting_row_and_preserves_every_other_status() {
    let waiting = state(AgentStatus::Waiting, TurnPhase::Idle, false);
    let cleared = assert_next(
        "compaction after a dismissed ask",
        Some(waiting),
        LifecycleSignal::Compacting,
        state(AgentStatus::Running, TurnPhase::Reasoning, true),
    );
    assert_eq!(
        (cleared.kind, cleared.waiting_cleared),
        (
            TransitionKind::Reconciled {
                from: AgentStatus::Waiting,
                reason: "compaction began while an ask was open",
            },
            true,
        )
    );

    // The manual `/compact` that follows rests the row to idle, the way it does
    // from any other running state.
    assert_next(
        "manual close after the cleared wait",
        Some(cleared.next),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            echo: false,
        },
        state(AgentStatus::Idle, TurnPhase::Idle, false),
    );

    for (label, status, phase) in [
        ("running", AgentStatus::Running, TurnPhase::Acting),
        ("idle", AgentStatus::Idle, TurnPhase::Idle),
        ("success", AgentStatus::Success, TurnPhase::Idle),
        ("failed", AgentStatus::Failed, TurnPhase::Idle),
    ] {
        let transition = assert_next(
            label,
            Some(state(status, phase, false)),
            LifecycleSignal::Compacting,
            state(status, phase, true),
        );
        assert_eq!(transition.kind, TransitionKind::Normal, "{label}");
        assert!(!transition.waiting_cleared, "{label}");
    }
}

#[test]
fn failed_compaction_closes_the_bracket_without_recording_success() {
    let acting = state(AgentStatus::Running, TurnPhase::Acting, true);
    for (label, prior, expected) in [
        (
            "running",
            acting,
            state(AgentStatus::Running, TurnPhase::Acting, false),
        ),
        (
            "idle",
            state(AgentStatus::Idle, TurnPhase::Idle, true),
            state(AgentStatus::Idle, TurnPhase::Idle, false),
        ),
        (
            "success",
            state(AgentStatus::Success, TurnPhase::Idle, true),
            state(AgentStatus::Success, TurnPhase::Idle, false),
        ),
        (
            "failure",
            state(AgentStatus::Failed, TurnPhase::Idle, true),
            state(AgentStatus::Failed, TurnPhase::Idle, false),
        ),
    ] {
        let transition = assert_next(
            label,
            Some(prior),
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: true,
                echo: false,
            },
            expected,
        );
        assert!(transition.compaction_closed, "{label}");
        assert!(!transition.opened_turn, "{label}");
    }

    let waiting = assert_next(
        "waiting",
        Some(state(AgentStatus::Waiting, TurnPhase::Idle, true)),
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: true,
            echo: false,
        },
        state(AgentStatus::Running, TurnPhase::Reasoning, false),
    );
    assert!(waiting.waiting_cleared);
    assert!(!waiting.opened_turn);
}

#[test]
fn all_state_signal_pairs_preserve_machine_invariants() {
    let statuses = [
        AgentStatus::Running,
        AgentStatus::Waiting,
        AgentStatus::Idle,
        AgentStatus::Success,
        AgentStatus::Failed,
        AgentStatus::Paused,
    ];
    let phases = [
        TurnPhase::Idle,
        TurnPhase::Reasoning,
        TurnPhase::Acting,
        TurnPhase::Parked,
    ];
    let states = [None]
        .into_iter()
        .chain(statuses.into_iter().flat_map(|status| {
            phases.into_iter().flat_map(move |phase| {
                [false, true].map(move |compacting| Some(state(status, phase, compacting)))
            })
        }));
    let signals = all_signals();

    for prev in states {
        for signal in &signals {
            let transition = step(prev.as_ref(), None, PriorTurnIds::default(), signal);
            if !matches!(signal, LifecycleSignal::Lost)
                && transition.next.status != AgentStatus::Running
            {
                assert_eq!(
                    transition.next.phase,
                    TurnPhase::Idle,
                    "{prev:?} + {signal:?}"
                );
            }
            if prev.is_none_or(|state| !state.compacting) {
                assert!(!transition.compaction_closed, "{prev:?} + {signal:?}");
            }
        }
    }
}

#[test]
fn lifecycle_wire_tags_and_legacy_defaults_are_stable() {
    let signals = [
        (LifecycleSignal::Registered, "registered"),
        (
            LifecycleSignal::TurnStarted { turn_id: None },
            "turn_started",
        ),
        (turn_end(false, true), "turn_ended"),
        (
            LifecycleSignal::TurnInterrupted { turn_id: None },
            "turn_interrupted",
        ),
        (tool(true), "tool_used"),
        (
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: AskKind::Question,
                ask_id: None,
                detail: None,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
            "awaiting_input",
        ),
        (
            LifecycleSignal::AskResolved {
                native_key: Some("ask-call".to_owned()),
            },
            "ask_resolved",
        ),
        (LifecycleSignal::SubagentStarted, "subagent_started"),
        (
            LifecycleSignal::SubagentStopped { errored: true },
            "subagent_stopped",
        ),
        (LifecycleSignal::Compacting, "compacting"),
        (
            LifecycleSignal::CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            },
            "compaction_ended",
        ),
        (LifecycleSignal::Ended, "ended"),
        (LifecycleSignal::Lost, "lost"),
    ];
    for (signal, tag) in signals {
        let wire = serde_json::to_value(&signal).unwrap();
        assert_eq!(
            (
                wire["signal"].as_str(),
                signal.tag(),
                serde_json::from_value::<LifecycleSignal>(wire.clone()).unwrap(),
            ),
            (Some(tag), tag, signal)
        );
    }

    for (phase, wire) in [
        (TurnPhase::Idle, "idle"),
        (TurnPhase::Reasoning, "reasoning"),
        (TurnPhase::Acting, "acting"),
        (TurnPhase::Parked, "parked"),
    ] {
        assert_eq!(
            (
                serde_json::to_value(phase).unwrap(),
                serde_json::from_value::<TurnPhase>(serde_json::json!(wire)).unwrap(),
            ),
            (serde_json::json!(wire), phase)
        );
    }

    assert_legacy(
        serde_json::json!({ "signal": "tool_used", "mutates": true }),
        tool(false),
    );
    assert_eq!(
        serde_json::to_value(LifecycleSignal::AskResolved { native_key: None }).unwrap(),
        serde_json::json!({ "signal": "ask_resolved" })
    );
    assert_legacy(
        serde_json::json!({ "signal": "subagent_stopped" }),
        LifecycleSignal::SubagentStopped { errored: false },
    );
    assert_legacy(
        serde_json::json!({ "signal": "compaction_ended" }),
        LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        },
    );
    assert_eq!(
        serde_json::to_value(LifecycleSignal::CompactionEnded {
            auto: None,
            failed: false,
            echo: false,
        })
        .unwrap(),
        serde_json::json!({ "signal": "compaction_ended" })
    );
    assert_eq!(
        serde_json::to_value(LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: true,
            echo: false,
        })
        .unwrap(),
        serde_json::json!({ "signal": "compaction_ended", "auto": false, "failed": true })
    );
    let echo = LifecycleSignal::CompactionEnded {
        auto: None,
        failed: false,
        echo: true,
    };
    let echo_json = serde_json::to_value(&echo).unwrap();
    assert_eq!(
        echo_json,
        serde_json::json!({ "signal": "compaction_ended", "echo": true })
    );
    assert_eq!(
        serde_json::from_value::<LifecycleSignal>(echo_json).unwrap(),
        echo
    );
}

#[test]
fn flag_bearing_signals_keep_their_wire_bytes() {
    let tool = |effect, name: Option<&str>, native_key: Option<&str>, turn_id: Option<&str>| {
        LifecycleSignal::ToolUsed {
            effect,
            name: name.map(ToOwned::to_owned),
            native_key: native_key.map(ToOwned::to_owned),
            turn_id: turn_id.map(ToOwned::to_owned),
        }
    };
    let compaction = |auto, failed| LifecycleSignal::CompactionEnded {
        auto,
        failed,
        echo: false,
    };
    let goldens = [
        (
            turn_end(false, false),
            r#"{"signal":"turn_ended","errored":false,"parked_on_background":false}"#,
        ),
        (
            turn_end(false, true),
            r#"{"signal":"turn_ended","errored":false,"parked_on_background":true}"#,
        ),
        (
            turn_end(true, false),
            r#"{"signal":"turn_ended","errored":true,"parked_on_background":false}"#,
        ),
        (
            turn_end(true, true),
            r#"{"signal":"turn_ended","errored":true,"parked_on_background":true}"#,
        ),
        (
            LifecycleSignal::TurnEnded {
                errored: true,
                parked_on_background: true,
                turn_id: Some("t".to_owned()),
            },
            r#"{"signal":"turn_ended","errored":true,"parked_on_background":true,"turn_id":"t"}"#,
        ),
        (
            tool(ToolEffect::Observed, None, None, None),
            r#"{"signal":"tool_used","mutates":false,"edits":false}"#,
        ),
        (
            tool(ToolEffect::Mutating, None, None, None),
            r#"{"signal":"tool_used","mutates":true,"edits":false}"#,
        ),
        (
            tool(ToolEffect::Editing, None, None, None),
            r#"{"signal":"tool_used","mutates":true,"edits":true}"#,
        ),
        (
            tool(ToolEffect::Mutating, Some("Bash"), None, None),
            r#"{"signal":"tool_used","mutates":true,"edits":false,"name":"Bash"}"#,
        ),
        (
            tool(ToolEffect::Mutating, None, Some("k"), None),
            r#"{"signal":"tool_used","mutates":true,"edits":false,"native_key":"k"}"#,
        ),
        (
            tool(ToolEffect::Mutating, None, None, Some("t")),
            r#"{"signal":"tool_used","mutates":true,"edits":false,"turn_id":"t"}"#,
        ),
        (
            tool(ToolEffect::Editing, Some("Bash"), Some("k"), Some("t")),
            r#"{"signal":"tool_used","mutates":true,"edits":true,"name":"Bash","native_key":"k","turn_id":"t"}"#,
        ),
        (
            LifecycleSignal::SubagentStopped { errored: false },
            r#"{"signal":"subagent_stopped","errored":false}"#,
        ),
        (
            LifecycleSignal::SubagentStopped { errored: true },
            r#"{"signal":"subagent_stopped","errored":true}"#,
        ),
        (compaction(None, false), r#"{"signal":"compaction_ended"}"#),
        (
            compaction(None, true),
            r#"{"signal":"compaction_ended","failed":true}"#,
        ),
        (
            compaction(Some(false), false),
            r#"{"signal":"compaction_ended","auto":false}"#,
        ),
        (
            compaction(Some(false), true),
            r#"{"signal":"compaction_ended","auto":false,"failed":true}"#,
        ),
        (
            compaction(Some(true), false),
            r#"{"signal":"compaction_ended","auto":true}"#,
        ),
        (
            compaction(Some(true), true),
            r#"{"signal":"compaction_ended","auto":true,"failed":true}"#,
        ),
    ];
    for (signal, golden) in goldens {
        assert_eq!(serde_json::to_string(&signal).unwrap(), golden);
    }

    for (input, emitted) in [
        (
            r#"{"signal":"tool_used","mutates":true}"#,
            r#"{"signal":"tool_used","mutates":true,"edits":false}"#,
        ),
        (
            r#"{"signal":"tool_used","mutates":false}"#,
            r#"{"signal":"tool_used","mutates":false,"edits":false}"#,
        ),
        (
            r#"{"signal":"tool_used","edits":true,"mutates":true,"name":"x"}"#,
            r#"{"signal":"tool_used","mutates":true,"edits":true,"name":"x"}"#,
        ),
        (
            r#"{"signal":"tool_used","mutates":false,"edits":true}"#,
            r#"{"signal":"tool_used","mutates":true,"edits":true}"#,
        ),
        (
            r#"{"signal":"subagent_stopped"}"#,
            r#"{"signal":"subagent_stopped","errored":false}"#,
        ),
        (
            r#"{"signal":"compaction_ended","auto":null,"failed":false}"#,
            r#"{"signal":"compaction_ended"}"#,
        ),
    ] {
        let decoded: LifecycleSignal = serde_json::from_str(input).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), emitted, "{input}");
    }

    for rejected in [
        r#"{"signal":"tool_used"}"#,
        r#"{"signal":"tool_used","edits":true}"#,
        r#"{"signal":"turn_ended","errored":false}"#,
        r#"{"signal":"turn_ended","parked_on_background":false}"#,
        r#"{"signal":"subagent_stopped","errored":null}"#,
    ] {
        assert!(
            serde_json::from_str::<LifecycleSignal>(rejected).is_err(),
            "{rejected}"
        );
    }
}

#[test]
fn a_terminal_childs_late_start_still_closes_an_open_bracket() {
    for terminal in [AgentStatus::Success, AgentStatus::Failed] {
        let transition = step(
            Some(&state(terminal, TurnPhase::Idle, true)),
            None,
            PriorTurnIds::default(),
            &LifecycleSignal::SubagentStarted,
        );
        assert_eq!(
            (
                transition.kind,
                transition.next,
                transition.compaction_closed
            ),
            (
                TransitionKind::Ignored {
                    reason: "subagent start after a terminal stop",
                },
                state(terminal, TurnPhase::Idle, false),
                true,
            ),
            "{terminal:?}"
        );
    }
}

/// Every compaction signal against every prior status, from an open bracket.
/// Waiting releases to running; only a successful manual close rests a running
/// row; every other cell preserves the prior (a missing prior reads idle).
#[test]
fn compaction_status_table_covers_every_trigger_outcome_and_prior() {
    use AgentStatus::{Failed, Idle, Paused, Running, Success, Waiting};
    let priors = [
        None,
        Some(Idle),
        Some(Running),
        Some(Waiting),
        Some(Success),
        Some(Failed),
        Some(Paused),
    ];
    let preserved = [Idle, Idle, Running, Running, Success, Failed, Paused];
    let compaction = |auto, failed| LifecycleSignal::CompactionEnded {
        auto,
        failed,
        echo: false,
    };
    let table = [
        (LifecycleSignal::Compacting, preserved),
        (compaction(None, false), preserved),
        (compaction(None, true), preserved),
        (
            compaction(Some(false), false),
            [Idle, Idle, Idle, Running, Success, Failed, Paused],
        ),
        (compaction(Some(false), true), preserved),
        (compaction(Some(true), false), preserved),
        (compaction(Some(true), true), preserved),
    ];
    for (signal, expected) in table {
        for (prior, status) in priors.into_iter().zip(expected) {
            let prev = prior.map(|status| {
                let phase = if status == Running {
                    TurnPhase::Acting
                } else {
                    TurnPhase::Idle
                };
                state(status, phase, true)
            });
            let transition = step(prev.as_ref(), None, PriorTurnIds::default(), &signal);
            let kind = if matches!(signal, LifecycleSignal::Compacting) && prior == Some(Waiting) {
                TransitionKind::Reconciled {
                    from: Waiting,
                    reason: "compaction began while an ask was open",
                }
            } else {
                TransitionKind::Normal
            };
            assert_eq!(
                (transition.next.status, transition.kind),
                (status, kind),
                "{prior:?} + {signal:?}"
            );
        }
    }
}

#[test]
fn only_a_start_with_a_new_id_supersedes_the_started_turn() {
    let start = |turn_id: Option<&str>| LifecycleSignal::TurnStarted {
        turn_id: turn_id.map(ToOwned::to_owned),
    };
    let fold = |ids: &(Option<String>, Option<String>), signal: &LifecycleSignal| {
        let prior = PriorTurnIds {
            started: ids.0.as_deref(),
            superseded: ids.1.as_deref(),
            closed: None,
        };
        let (started, superseded, _) = turn_ids_after(prior, signal, false);
        (started, superseded)
    };
    let owned = |id: &str| Some(id.to_owned());

    let first = fold(&(None, None), &start(Some("p1")));
    assert_eq!(first, (owned("p1"), None));
    let second = fold(&first, &start(Some("p2")));
    assert_eq!(second, (owned("p2"), owned("p1")));
    assert_eq!(fold(&second, &start(Some("p2"))), second);
    assert_eq!(
        fold(
            &second,
            &LifecycleSignal::TurnInterrupted {
                turn_id: owned("p2")
            }
        ),
        second
    );
    let idless = fold(&second, &start(None));
    assert_eq!(idless, (None, owned("p2")));
    assert_eq!(fold(&idless, &start(None)), idless);
}

#[test]
fn manual_compaction_keeps_parked_row_running_and_rests_other_running_phases() {
    let manual_ok = LifecycleSignal::CompactionEnded {
        auto: Some(false),
        failed: false,
        echo: false,
    };
    let parked_open = state(AgentStatus::Running, TurnPhase::Parked, true);
    let parked_closed = assert_next(
        "bracketed manual close on parked",
        Some(parked_open),
        manual_ok.clone(),
        state(AgentStatus::Running, TurnPhase::Parked, false),
    );
    assert_eq!(
        (parked_closed.kind, parked_closed.compaction_closed),
        (TransitionKind::Normal, true)
    );

    let parked_unbracketed = assert_next(
        "unbracketed manual close on parked",
        Some(state(AgentStatus::Running, TurnPhase::Parked, false)),
        manual_ok.clone(),
        state(AgentStatus::Running, TurnPhase::Parked, false),
    );
    assert_eq!(
        (
            parked_unbracketed.kind,
            parked_unbracketed.compaction_closed
        ),
        (
            TransitionKind::Ignored {
                reason: "compaction end without an open bracket"
            },
            false,
        )
    );

    for (label, phase) in [
        ("reasoning", TurnPhase::Reasoning),
        ("acting", TurnPhase::Acting),
    ] {
        let rested = assert_next(
            label,
            Some(state(AgentStatus::Running, phase, true)),
            manual_ok.clone(),
            state(AgentStatus::Idle, TurnPhase::Idle, false),
        );
        assert_eq!(
            (rested.kind, rested.compaction_closed),
            (TransitionKind::Normal, true)
        );
    }

    for (label, signal) in [
        (
            "auto on parked",
            LifecycleSignal::CompactionEnded {
                auto: Some(true),
                failed: false,
                echo: false,
            },
        ),
        (
            "failed manual on parked",
            LifecycleSignal::CompactionEnded {
                auto: Some(false),
                failed: true,
                echo: false,
            },
        ),
    ] {
        assert_next(
            label,
            Some(parked_open),
            signal,
            state(AgentStatus::Running, TurnPhase::Parked, false),
        );
    }
}

#[test]
fn permission_tool_constructors_normalize_and_filter_targets() {
    use crate::agent_activity::ToolUse;
    use serde_json::json;

    assert_eq!(
        ToolUse::from_parts(
            Some("Bash"),
            Some(&json!({"command": "  cargo\n  test  "})),
            Some("/repo"),
        ),
        Some(ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        })
    );
    assert_eq!(
        ToolUse::from_payload(&json!({
            "tool_name": "Edit",
            "tool_input": {"file_path": "/repo/src/lib.rs"},
            "cwd": "/repo",
        })),
        Some(ToolUse {
            name: "Edit".to_owned(),
            target: Some("src/lib.rs".to_owned()),
        })
    );
    assert_eq!(
        ToolUse::from_parts(Some("Read"), Some(&json!({})), None),
        Some(ToolUse {
            name: "Read".to_owned(),
            target: None,
        })
    );
    assert_eq!(
        ToolUse::from_parts(
            Some("mcp_custom"),
            Some(&json!({"opaque": 42, "flag": true})),
            None,
        ),
        Some(ToolUse {
            name: "mcp_custom".to_owned(),
            target: None,
        }),
        "unknown JSON object input must not render as a compact JSON target"
    );
    assert_eq!(
        ToolUse::from_parts(Some("   "), Some(&json!({"command": "ls"})), None),
        None
    );
    assert_eq!(
        ToolUse::from_name_and_patterns(
            Some("edit"),
            Some(&[
                "  src/a.rs\x07 ".to_owned(),
                "".to_owned(),
                "src/b.rs\x1b".to_owned()
            ]),
        ),
        Some(ToolUse {
            name: "edit".to_owned(),
            target: Some("src/a.rs, src/b.rs".to_owned()),
        })
    );
    assert_eq!(
        ToolUse::from_name_and_patterns(Some("bash"), Some(&[])),
        Some(ToolUse {
            name: "bash".to_owned(),
            target: None,
        })
    );
    assert_eq!(
        ToolUse::name_only(Some("  bash\x07  ")),
        Some(ToolUse {
            name: "bash".to_owned(),
            target: None,
        })
    );
    assert_eq!(ToolUse::name_only(Some("   ")), None);
}

#[test]
fn awaiting_input_permission_tool_serde_roundtrip_and_legacy_compat() {
    use crate::agent_activity::ToolUse;

    let bare = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::Permission,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    };
    let bare_wire = serde_json::to_value(&bare).unwrap();
    assert!(bare_wire.get("permission_tool").is_none());

    let legacy_decoded: LifecycleSignal = serde_json::from_value(serde_json::json!({
        "signal": "awaiting_input",
        "kind": "permission",
    }))
    .unwrap();
    assert_eq!(legacy_decoded, bare);

    let with_tool = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::Permission,
        ask_id: None,
        detail: Some("Bash: cargo test".to_owned()),
        native_key: Some("toolu_1".to_owned()),
        granted_mode: None,
        permission_tool: Some(ToolUse {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        }),
        plan_excerpt: None,
    };
    let wire = serde_json::to_value(&with_tool).unwrap();
    assert_eq!(
        wire["permission_tool"],
        serde_json::json!({ "name": "Bash", "target": "cargo test" })
    );
    assert_eq!(
        serde_json::from_value::<LifecycleSignal>(wire).unwrap(),
        with_tool
    );

    let tool_only = ToolUse {
        name: "bash".to_owned(),
        target: None,
    };
    let tool_only_wire = serde_json::to_value(&tool_only).unwrap();
    assert!(tool_only_wire.get("target").is_none());
    assert_eq!(
        serde_json::from_value::<ToolUse>(tool_only_wire).unwrap(),
        tool_only
    );
}

#[test]
fn awaiting_input_plan_excerpt_serde_roundtrip_and_legacy_compat() {
    let bare = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::PlanApproval,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    };
    let bare_wire = serde_json::to_value(&bare).unwrap();
    assert!(bare_wire.get("plan_excerpt").is_none());

    let legacy_decoded: LifecycleSignal = serde_json::from_value(serde_json::json!({
        "signal": "awaiting_input",
        "kind": "plan_approval",
    }))
    .unwrap();
    assert_eq!(legacy_decoded, bare);

    let with_plan = LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: AskKind::PlanApproval,
        ask_id: None,
        detail: Some("Requesting plan approval:".to_owned()),
        native_key: Some("toolu_plan".to_owned()),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: Some("# Plan Step 1".to_owned()),
    };
    let wire = serde_json::to_value(&with_plan).unwrap();
    assert_eq!(wire["plan_excerpt"], serde_json::json!("# Plan Step 1"));
    assert_eq!(
        serde_json::from_value::<LifecycleSignal>(wire).unwrap(),
        with_plan
    );
}
