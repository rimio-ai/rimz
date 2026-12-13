use super::*;

#[test]
fn exec_wrapper_argv_names_rimz_by_any_path() {
    let argv = |program: &str| -> Vec<String> {
        [program, "agents", "exec", "--", "claude"]
            .map(String::from)
            .to_vec()
    };
    for program in [
        "rimz",
        "/usr/local/bin/rimz",
        "./target/debug/rimz",
        "target/debug/rimz",
    ] {
        assert!(is_rimz_exec_argv(&argv(program)), "{program}");
    }
    assert!(!is_rimz_exec_argv(&argv("./target/debug/rimz-dev")));
}

#[test]
fn an_automatic_unloads_assist_is_claimed_once() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id, dir.path()).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("sess-1");
    assert!(
        claim_unload_assist(&runtime, &kind, &agent_id, 500).is_none(),
        "a manual unload records no claim"
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &unload_count_path(&runtime, &kind, &agent_id),
        &UnloadCount {
            kind: kind.clone(),
            agent_id: agent_id.clone(),
            label: "@worker".into(),
            idle_secs: 60,
            prior_reclaimed: 200,
        },
    )
    .unwrap();
    let assist = claim_unload_assist(&runtime, &kind, &agent_id, 500).expect("first claim");
    assert!(matches!(
        assist.assist,
        Assist::Hibernate {
            unloaded: true,
            reclaimed_bytes: Some(300),
            ..
        }
    ));
    assert!(
        claim_unload_assist(&runtime, &kind, &agent_id, 500).is_none(),
        "the wrapper and the helper never both count one unload"
    );
}

#[test]
fn current_focus_intent_holds_before_the_published_frame_catches_up() {
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id.clone(), dir.path()).unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let now = crate::utils::time::unix_now_ms();
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![],
        jiff::Timestamp::now(),
    );
    let anchor = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "room".into(),
        pane_id: pane.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: now,
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action: vec![],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&runtime, &anchor).unwrap();
    assert!(
        pane_focused_in(&runtime, None, &snapshot, &pane),
        "locked decision must see focus intent absent from the raw store snapshot"
    );
}

#[test]
fn foreign_session_focus_anchor_does_not_hold_pane() {
    use crate::mux::focus_anchor::{FocusAnchor, FocusIntentState, FocusOrigin};
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let runtime = crate::RuntimePaths::under(id.clone(), dir.path()).unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let now = crate::utils::time::unix_now_ms();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![],
        jiff::Timestamp::now(),
    );
    snapshot.pane_session_name = Some("room".into());
    let foreign = FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "other-room".into(),
        pane_id: pane.clone(),
        origin: FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: now,
        applied_at_ms: None,
        state: FocusIntentState::Requested,
        pre_action: vec![],
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(&runtime, &foreign).unwrap();
    assert!(!pane_focused_in(&runtime, None, &snapshot, &pane));

    let same_session = FocusAnchor {
        session_name: "room".into(),
        ..foreign
    };
    crate::mux::focus_anchor::store(&runtime, &same_session).unwrap();
    assert!(pane_focused_in(&runtime, None, &snapshot, &pane));
}

fn fixture() -> (
    tempfile::TempDir,
    crate::StatePaths,
    crate::RuntimePaths,
    ScopePath,
    Entry,
    HibernateHelperRequest,
) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap();
    let uid = nix::unistd::Uid::current().as_raw();
    let scope = ScopePath::from_cgroup(
        dir.path(),
        &format!(
            "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}test.scope",
            scope_prefix(&id)
        ),
    )
    .unwrap();
    std::fs::create_dir_all(scope.as_path()).unwrap();
    std::fs::write(scope.as_path().join("cgroup.freeze"), "0").unwrap();
    std::fs::write(scope.as_path().join("cgroup.events"), "frozen 1\n").unwrap();
    std::fs::write(
        scope.as_path().join("memory.stat"),
        "anon 600\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
    )
    .unwrap();
    let request = HibernateHelperRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "session".into(),
        pane_id: "tmux:%3".parse().unwrap(),
        root_pid: 10,
        stage: BatchStage::Freeze,
        planned_past: None,
    };
    let entry = Entry {
        kind: request.kind.clone(),
        agent_id: request.agent_id.clone(),
        pane_id: request.pane_id.clone(),
        scope: scope.as_path().into(),
        provider_pid: 10,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };
    (dir, paths, runtime, scope, entry, request)
}

#[test]
fn wake_during_reclaim_waits_for_publication_and_thaws() {
    let (dir, paths, _runtime, scope, entry, _request) = fixture();
    std::thread::scope(|threads| {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let pane = entry.pane_id.clone();
        freeze_and_record_with(
            &paths,
            entry,
            &scope,
            HibernateConfig::default().swap_schedule().unwrap(),
            || Ok(true),
            |_| {
                let paths = &paths;
                let root = dir.path();
                threads.spawn(move || {
                    started_tx.send(()).unwrap();
                    let result = super::super::wake::wake_pane_in(paths, &pane, root);
                    done_tx.send(result).unwrap();
                });
                started_rx.recv().unwrap();
                assert!(
                    done_rx
                        .recv_timeout(std::time::Duration::from_millis(100))
                        .is_err()
                );
                Ok(ReclaimReport {
                    before: 400,
                    after: 100,
                })
            },
        )
        .unwrap();
        assert!(matches!(
            done_rx.recv().unwrap().unwrap(),
            super::super::wake::Woken::Thawed { .. }
        ));
    });
    assert_eq!(
        std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert!(crate::store::hibernate::read(&paths).is_empty());
}

#[test]
fn record_is_published_only_after_freeze_and_successful_reclaim() {
    let (_dir, paths, _runtime, scope, entry, _request) = fixture();
    let report = freeze_and_record_with(
        &paths,
        entry,
        &scope,
        HibernateConfig::default().swap_schedule().unwrap(),
        || Ok(true),
        |bytes| {
            assert_eq!(bytes, 300);
            assert_eq!(
                std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
                "1"
            );
            assert!(crate::store::hibernate::read(&paths).is_empty());
            Ok(ReclaimReport {
                before: 400,
                after: 100,
            })
        },
    )
    .unwrap()
    .unwrap();
    let records = crate::store::hibernate::read(&paths);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].reclaimed_bytes, 300);
    assert_eq!(records[0].anon_at_freeze, 600);
    assert_eq!(records[0].step, 0);
    assert!(records[0].frozen_at > jiff::Timestamp::UNIX_EPOCH);
    assert_eq!(
        report,
        ReclaimReport {
            before: 400,
            after: 100
        }
    );
}

#[test]
fn reclaim_and_publication_failures_thaw_without_a_record() {
    for publication in [false, true] {
        let (_dir, paths, _runtime, scope, entry, _request) = fixture();
        if publication {
            std::fs::create_dir_all(&paths.hibernation).unwrap();
        }
        let result = freeze_and_record_with(
            &paths,
            entry,
            &scope,
            HibernateConfig::default().swap_schedule().unwrap(),
            || Ok(true),
            |_| {
                if publication {
                    Ok(ReclaimReport {
                        before: 400,
                        after: 100,
                    })
                } else {
                    Err(std::io::Error::other("reclaim failed").into())
                }
            },
        );
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert!(crate::store::hibernate::read(&paths).is_empty());
    }
}

#[test]
fn assists_for_holds_are_paced_by_changes_in_reason() {
    let (_dir, _paths, runtime, _scope, _entry, request) = fixture();
    let now = jiff::Timestamp::from_second(1_000).unwrap();
    let id = StructuralIdentity {
        pane_id: request.pane_id.clone(),
        pane_pid: request.root_pid,
        epoch: 0,
        owner_pid: None,
        owner_process_start: None,
        pane_process_start: None,
        build_id: Some("b1".into()),
    };
    let swap_noscope = || VerdictInput::Structural(id.clone());
    let unload_nowrapper = || VerdictInput::Structural(id.clone());
    let unload_reason = Hold::NoWrapper.reason();
    assert!(record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "NoScope",
        swap_noscope(),
        now,
    ));
    assert!(!record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "NoScope",
        swap_noscope(),
        now,
    ));
    assert!(record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Unload,
        &unload_reason,
        unload_nowrapper(),
        now,
    ));
    assert!(!record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "NoScope",
        swap_noscope(),
        now,
    ));
    assert!(!record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Unload,
        &unload_reason,
        unload_nowrapper(),
        now,
    ));
    assert!(record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "ForeignProcess",
        VerdictInput::Transient {
            agent_rested_at: None,
        },
        now,
    ));
    assert!(!record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "ForeignProcess",
        VerdictInput::Transient {
            agent_rested_at: None,
        },
        now,
    ));
    assert!(record_verdict_slot(
        &runtime,
        &request.kind,
        &request.agent_id,
        StageSlot::Swap,
        "NoScope",
        swap_noscope(),
        now,
    ));
}

#[test]
fn repeated_transient_refusal_within_one_rest_raises_attempts_and_retry_at() {
    let (_dir, _paths, runtime, _scope, _entry, request) = fixture();
    let rested = jiff::Timestamp::from_second(1_000).unwrap();
    let mut now = jiff::Timestamp::from_second(2_000).unwrap();
    let mut assists = Vec::new();
    let mut observed = Vec::new();
    let expected = [
        (1_u32, 60_i64),
        (2, 120),
        (3, 240),
        (4, 480),
        (5, 900),
        (6, 900),
    ];
    let mut verdicts = read_verdicts(&runtime);
    for &(_, delay) in &expected {
        let settled = now + std::time::Duration::from_secs(30);
        settle_batch_agent(
            &runtime,
            &mut verdicts,
            None,
            &request,
            now,
            settled,
            BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
                label: "@coder".into(),
                idle_secs: 1_000,
                first: SlotDisposition::Refused {
                    slot: StageSlot::Swap,
                    reason: "ForeignProcess".into(),
                    class: VerdictInput::Transient {
                        agent_rested_at: Some(rested),
                    },
                    assist: RefusalAssist::Hold,
                },
                second: None,
            })),
            &mut |record| assists.push(record),
        );
        let verdict = read_verdicts(&runtime)
            .get(&request.kind, &request.agent_id)
            .cloned()
            .unwrap_or_default();
        let Some(StageVerdict {
            recorded_at,
            class: VerdictClass::Transient { attempts, retry_at },
            ..
        }) = verdict.swap
        else {
            panic!("expected transient swap verdict, got {verdict:?}");
        };
        assert_eq!(
            recorded_at, now,
            "recorded_at must keep the pre-attempt sample"
        );
        observed.push((attempts, retry_at.duration_since(settled).as_secs()));
        now = settled + std::time::Duration::from_secs(delay as u64);
    }
    assert_eq!(observed, expected);
    assert_eq!(
        assists.len(),
        1,
        "repeated transient refusal with unchanged reason appends one assist: {assists:?}"
    );
    let next_rest = now + std::time::Duration::from_secs(1);
    let next_now = next_rest + std::time::Duration::from_secs(600);
    let next_settled = next_now + std::time::Duration::from_secs(45);
    settle_batch_agent(
        &runtime,
        &mut verdicts,
        None,
        &request,
        next_now,
        next_settled,
        BatchAgentOutcome::Attempted(Box::new(AttemptedOutcome {
            label: "@coder".into(),
            idle_secs: 600,
            first: SlotDisposition::Refused {
                slot: StageSlot::Swap,
                reason: "ForeignProcess".into(),
                class: VerdictInput::Transient {
                    agent_rested_at: Some(next_rest),
                },
                assist: RefusalAssist::Hold,
            },
            second: None,
        })),
        &mut |record| assists.push(record),
    );
    let reset = read_verdicts(&runtime)
        .get(&request.kind, &request.agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(
        matches!(
            reset.swap,
            Some(StageVerdict {
                recorded_at,
                class: VerdictClass::Transient { attempts: 1, retry_at },
                ..
            }) if recorded_at == next_now && retry_at == next_settled + std::time::Duration::from_secs(60)
        ),
        "new rest resets settled transient attempts to 1 at 60s from settlement: {reset:?}"
    );
}

#[test]
fn deepen_advances_once_per_due_step_and_preserves_the_stretch() {
    let (_dir, paths, _runtime, scope, mut entry, _request) = fixture();
    entry.anon_at_freeze = 600;
    entry.reclaimed_bytes = 300;
    crate::store::hibernate::record(&paths, entry.clone()).unwrap();
    let schedule = HibernateConfig::default().swap_schedule().unwrap();
    for (step, seconds, bytes) in [(1, 1800, 400), (2, 3600, 500), (3, 5400, 600)] {
        let now = jiff::Timestamp::from_second(seconds).unwrap();
        assert!(
            deepen_and_record_with(&paths, &entry, &scope, schedule, now, |requested| {
                assert_eq!(requested, bytes);
                Ok(ReclaimReport {
                    before: 100,
                    after: 50,
                })
            })
            .unwrap()
            .is_some()
        );
        let recorded = crate::store::hibernate::read(&paths).remove(0);
        assert_eq!(recorded.step, step);
        assert_eq!(recorded.reclaimed_bytes, 300 + 50 * u64::from(step));
        assert_eq!(recorded.frozen_at, entry.frozen_at);
        assert!(
            deepen_and_record_with(&paths, &entry, &scope, schedule, now, |_| panic!(
                "duplicate step"
            ))
            .unwrap()
            .is_none()
        );
    }
}

#[test]
fn equal_schedule_reclaims_all_at_freeze_and_zero_requests_advance() {
    let (_dir, paths, _runtime, scope, entry, _request) = fixture();
    let immediate = HibernateConfig {
        after: "30m".into(),
        deep_after: "30m".into(),
        ..Default::default()
    }
    .swap_schedule()
    .unwrap();
    freeze_and_record_with(
        &paths,
        entry,
        &scope,
        immediate,
        || Ok(true),
        |bytes| {
            assert_eq!(bytes, 600);
            Ok(ReclaimReport {
                before: 600,
                after: 0,
            })
        },
    )
    .unwrap();
    let mut entry = crate::store::hibernate::read(&paths).remove(0);
    entry.frozen_at = jiff::Timestamp::UNIX_EPOCH;
    crate::store::hibernate::record(&paths, entry.clone()).unwrap();
    std::fs::write(
        scope.as_path().join("memory.stat"),
        "anon 0\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
    )
    .unwrap();
    assert!(
        deepen_and_record_with(
            &paths,
            &entry,
            &scope,
            HibernateConfig::default().swap_schedule().unwrap(),
            jiff::Timestamp::from_second(1800).unwrap(),
            |bytes| {
                assert_eq!(bytes, 0);
                Ok(ReclaimReport {
                    before: 20,
                    after: 20,
                })
            }
        )
        .unwrap()
        .is_some()
    );
    assert_eq!(crate::store::hibernate::read(&paths)[0].step, 1);
}

#[test]
fn deepen_does_not_republish_after_a_wake_during_reclaim() {
    let (_dir, paths, _runtime, scope, entry, _request) = fixture();
    crate::store::hibernate::record(&paths, entry.clone()).unwrap();
    let result = deepen_and_record_with(
        &paths,
        &entry,
        &scope,
        HibernateConfig::default().swap_schedule().unwrap(),
        jiff::Timestamp::from_second(5400).unwrap(),
        |_| {
            std::fs::write(scope.as_path().join("cgroup.events"), "frozen 0\n").unwrap();
            crate::store::hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
            Ok(ReclaimReport {
                before: 600,
                after: 0,
            })
        },
    )
    .unwrap();
    assert!(
        result.is_none(),
        "a thawed scope must not complete a deepen"
    );
    assert!(crate::store::hibernate::read(&paths).is_empty());
}

#[test]
fn deepen_withdraws_stale_entries_and_never_recreates_a_woken_entry() {
    for state in ["thawed", "missing", "withdrawn"] {
        let (_dir, paths, _runtime, scope, entry, _request) = fixture();
        crate::store::hibernate::record(&paths, entry.clone()).unwrap();
        match state {
            "thawed" => {
                std::fs::write(scope.as_path().join("cgroup.events"), "frozen 0\n").unwrap()
            }
            "missing" => std::fs::remove_dir_all(scope.as_path()).unwrap(),
            _ => {
                crate::store::hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
            }
        }
        assert!(
            deepen_and_record_with(
                &paths,
                &entry,
                &scope,
                HibernateConfig::default().swap_schedule().unwrap(),
                jiff::Timestamp::from_second(1800).unwrap(),
                |_| panic!("stale entry reclaimed")
            )
            .unwrap()
            .is_none()
        );
        assert!(crate::store::hibernate::read(&paths).is_empty(), "{state}");
    }
}

#[test]
fn thaw_scope_if_present_tolerates_vanished_scope_and_surfaces_other_errors() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let uid = nix::unistd::Uid::current().as_raw();
    let make_scope = |name: &str| {
        ScopePath::from_cgroup(
            dir.path(),
            &format!(
                "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}{name}.scope",
                scope_prefix(&id)
            ),
        )
        .unwrap()
    };

    let live_scope = make_scope("live");
    std::fs::create_dir_all(live_scope.as_path()).unwrap();
    std::fs::write(live_scope.as_path().join("cgroup.freeze"), "1").unwrap();
    thaw_scope_if_present(&live_scope).expect("thaw existing scope");
    assert_eq!(
        std::fs::read_to_string(live_scope.as_path().join("cgroup.freeze")).unwrap(),
        "0"
    );

    let missing_scope = make_scope("missing");
    thaw_scope_if_present(&missing_scope).expect("missing scope is ok");

    let racing_scope = make_scope("racing");
    std::fs::create_dir_all(racing_scope.as_path()).unwrap();
    std::fs::write(racing_scope.as_path().join("cgroup.freeze"), "1").unwrap();
    let raced = thaw_scope_if_present_with(&racing_scope, |scope| {
        std::fs::remove_dir_all(scope.as_path()).unwrap();
        cgroup::thaw(scope)
    });
    assert!(
        raced.is_ok(),
        "scope vanishing before thaw must succeed, got {raced:?}"
    );

    let broken_scope = make_scope("broken");
    std::fs::create_dir_all(broken_scope.as_path().join("cgroup.freeze")).unwrap();
    let broken = thaw_scope_if_present(&broken_scope);
    assert!(
        broken.is_err(),
        "non-NotFound thaw error on existing scope must fail, got {broken:?}"
    );

    let no_freeze_scope = make_scope("no-freeze");
    std::fs::create_dir_all(no_freeze_scope.as_path()).unwrap();
    let missing_file = thaw_scope_if_present_with(&no_freeze_scope, |_| {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound).into())
    });
    assert!(
        missing_file.is_err(),
        "NotFound while scope dir still exists must still fail, got {missing_file:?}"
    );
}
