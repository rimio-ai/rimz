use super::*;
use crate::store::hibernate::{self, Entry};

#[test]
fn helper_wake_captures_baseline_and_focus_latency_before_withdrawal() {
    let (dir, paths, _, entry) = fixture();
    std::fs::write(
        entry.scope.join("memory.stat"),
        "anon 50\nfile 20\nworkingset_refault_anon 100\nworkingset_refault_file 200\n",
    )
    .unwrap();
    let requested = crate::utils::time::unix_now_ms().saturating_sub(100);
    let mut spawned = Vec::new();
    let woken = wake_with(
        &paths,
        &crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).unwrap(),
        &entry.pane_id,
        dir.path(),
        std::time::Duration::ZERO,
        WakeTrigger::Helper {
            requested_at_ms: Some(requested),
            ready: &mut || Some(Dwell::Elapsed),
        },
        UnloadedWakePolicy::Resume,
        |request| {
            assert_eq!(
                std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
                "0"
            );
            assert_eq!(hibernate::read(&paths), std::slice::from_ref(&entry));
            spawned.push(request);
        },
    )
    .unwrap();
    assert!(matches!(woken, Woken::Thawed { .. }));
    assert_eq!(
        spawned.len(),
        1,
        "a thaw with readable counters spawns one sampler"
    );
    assert_eq!(spawned[0].baseline_anon, 100);
    assert_eq!(spawned[0].baseline_file, 200);
    assert_eq!(spawned[0].entry, entry);
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(record["trigger"], "helper");
    assert_eq!(record["dwell"], "elapsed");
    assert!(record["focus_to_thaw_ms"].as_u64().unwrap() >= 100);
    assert!(hibernate::read(&paths).is_empty());
}

#[test]
fn refault_samples_are_cumulative_from_thaw_and_stop_when_scope_disappears() {
    let stat = |anon, file| crate::proc::cgroup::MemoryStat {
        anon: 0,
        file: 0,
        workingset_refault_anon: anon,
        workingset_refault_file: file,
    };
    let mut deadlines = Vec::new();
    let samples = sample_refaults(&stat(100, 200), |after_ms| {
        deadlines.push(after_ms);
        match after_ms {
            1_000 => Some((1_020, stat(110, 205))),
            10_000 => Some((10_040, stat(135, 211))),
            60_000 => Some((60_080, stat(90, 199))),
            _ => panic!("unexpected sample deadline"),
        }
    });
    assert_eq!(deadlines, [1_000, 10_000, 60_000]);
    let values: Vec<_> = samples
        .iter()
        .map(|s| (s.after_ms, s.refault_anon, s.refault_file))
        .collect();
    assert_eq!(values, [(1_020, 10, 5), (10_040, 35, 11), (60_080, 0, 0)]);
    let mut calls = 0;
    let samples = sample_refaults(&stat(100, 200), |after_ms| {
        calls += 1;
        (after_ms == 1_000).then(|| (after_ms, stat(101, 202)))
    });
    assert_eq!(calls, 2);
    assert_eq!(samples.len(), 1);
}

fn fixture() -> (tempfile::TempDir, crate::StatePaths, PathBuf, Entry) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let uid = nix::unistd::Uid::current().as_raw();
    let slice = dir.path().join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/app.slice"
    ));
    let scope = slice.join(format!("{}a.scope", scope_prefix(&id)));
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(scope.join("cgroup.freeze"), "1").unwrap();
    std::fs::write(scope.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
    let entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "session".into(),
        pane_id: "tmux:%3".parse().unwrap(),
        scope,
        provider_pid: 10,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 600,
        step: 2,
        wake_error: None,
        reclaimed_bytes: 100,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };
    hibernate::record(&paths, entry.clone()).unwrap();
    (dir, paths, slice, entry)
}

#[test]
fn no_op_wake_does_not_create_an_unborn_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let paths =
        crate::StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    assert_eq!(
        wake_pane_in(&paths, &"tmux:%3".parse().unwrap(), dir.path()).unwrap(),
        Woken::NotHibernating
    );
    assert!(
        !paths.root.exists(),
        "a no-op wake must not materialize an unregistered room directory"
    );
}

#[test]
fn no_op_reconcile_does_not_create_an_unborn_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let paths =
        crate::StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    reconcile_in(&paths, &paths.workspace_id, dir.path()).unwrap();
    assert!(
        !paths.root.exists(),
        "a no-op reconcile must not materialize an unregistered room directory"
    );
}

#[test]
fn lock_timeout_thaws_withdraws_and_records_diagnostic() {
    let (dir, paths, slice, entry) = fixture();
    let orphan = slice.join(format!(
        "{}unpublished.scope",
        scope_prefix(&paths.workspace_id)
    ));
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("cgroup.freeze"), "1").unwrap();
    let mut peer = entry.clone();
    peer.agent_id = "peer".into();
    peer.pane_id = "tmux:%4".parse().unwrap();
    peer.scope = slice.join(format!("{}peer.scope", scope_prefix(&paths.workspace_id)));
    std::fs::create_dir_all(&peer.scope).unwrap();
    std::fs::write(peer.scope.join("cgroup.freeze"), "1").unwrap();
    hibernate::record(&paths, peer.clone()).unwrap();
    let lock_path = paths.lock_path("hibernate.lock");
    let guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
    let result = wake_with(
        &paths,
        &crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).unwrap(),
        &entry.pane_id,
        dir.path(),
        std::time::Duration::ZERO,
        WakeTrigger::Helper {
            requested_at_ms: Some(0),
            ready: &mut || Some(Dwell::Elapsed),
        },
        UnloadedWakePolicy::Resume,
        |_| panic!("timeout recovery must not spawn a sampler"),
    );
    assert!(
        result.is_ok(),
        "lock timeout must not prevent thaw: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
        "0"
    );
    for scope in [&orphan, &peer.scope] {
        assert_eq!(
            std::fs::read_to_string(scope.join("cgroup.freeze")).unwrap(),
            "0"
        );
    }
    assert!(hibernate::read(&paths).is_empty());
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
    let records: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let wakes: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "wake")
        .collect();
    assert_eq!(wakes.len(), 2, "each withdrawn entry needs wake evidence");
    for (record, entry) in wakes.iter().zip([&entry, &peer]) {
        assert_eq!(record["trigger"], "lock_timeout");
        assert_eq!(record["agent_id"], entry.agent_id.as_str());
        assert_eq!(record["step"], entry.step);
        assert_eq!(record["anon_at_freeze"], entry.anon_at_freeze);
        assert_eq!(record["reclaimed_bytes"], entry.reclaimed_bytes);
        assert!(record["thaw_ms"].is_number());
        assert!(record["focus_to_thaw_ms"].is_null());
    }
    let diagnostic = records.last().unwrap();
    assert_eq!(diagnostic["event"], "wake_lock_timeout");
    assert_eq!(diagnostic["workspace_id"], paths.workspace_id.as_str());
    assert_eq!(diagnostic["pane_id"], entry.pane_id.to_string());
    assert_eq!(diagnostic["lock_path"], lock_path.to_str().unwrap());
    assert_eq!(diagnostic["withdrawn"], 2);
    drop(guard);
    // A delayed publisher can restore a stale entry after the unlocked wake.
    hibernate::record(&paths, entry.clone()).unwrap();
    for scope in [&entry.scope, &orphan, &peer.scope] {
        std::fs::write(scope.join("cgroup.events"), "frozen 0\n").unwrap();
    }
    reconcile_in(&paths, &paths.workspace_id, dir.path()).unwrap();
    assert!(hibernate::read(&paths).is_empty());
}

#[test]
fn room_without_hibernation_state_is_untouched_by_wake() {
    let dir = tempfile::tempdir().unwrap();
    let paths =
        crate::StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    std::fs::create_dir_all(&paths.root).unwrap();
    assert_eq!(
        wake_pane_in(&paths, &"tmux:%3".parse().unwrap(), dir.path()).unwrap(),
        Woken::NotHibernating
    );
    assert_eq!(
        std::fs::read_dir(&paths.root).unwrap().count(),
        0,
        "ordinary pane input must not create hibernation state"
    );
}

#[test]
fn reconcile_thaws_an_unpublished_freeze_before_events_confirm_it() {
    let (dir, paths, _, entry) = fixture();
    hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
    std::fs::write(entry.scope.join("cgroup.events"), "frozen 0\n").unwrap();
    let report = reconcile_in(&paths, &paths.workspace_id, dir.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert_eq!(report.thawed, 1);
}

#[test]
fn wake_thaws_before_withdrawing_and_is_idempotent() {
    let (dir, paths, _, entry) = fixture();
    assert_eq!(
        wake_pane_in(&paths, &entry.pane_id, dir.path()).unwrap(),
        Woken::Thawed {
            kind: entry.kind.clone(),
            agent_id: entry.agent_id.clone()
        }
    );
    assert_eq!(
        std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert!(hibernate::read(&paths).is_empty());
    assert_eq!(
        wake_pane_in(&paths, &entry.pane_id, dir.path()).unwrap(),
        Woken::NotHibernating
    );
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap_or_default();
    assert_eq!(
        log.lines().count(),
        1,
        "one diagnostic per wake, none for a no-op"
    );
    let record: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(record["event"], "wake");
    assert_eq!(record["trigger"], "sync");
    assert_eq!(record["workspace_id"], paths.workspace_id.as_str());
    assert_eq!(record["pane_id"], entry.pane_id.to_string());
    assert_eq!(record["kind"], entry.kind.as_str());
    assert_eq!(record["agent_id"], entry.agent_id.as_str());
    assert_eq!(record["frozen_at"], entry.frozen_at.to_string());
    assert_eq!(record["step"], entry.step);
    assert_eq!(record["anon_at_freeze"], entry.anon_at_freeze);
    assert_eq!(record["reclaimed_bytes"], entry.reclaimed_bytes);
    assert!(record["thaw_ms"].is_number());
    assert!(record["focus_to_thaw_ms"].is_null());
}

#[test]
fn wake_drops_gone_scopes_but_retains_failed_and_invalid_scopes() {
    let (dir, paths, _, mut entry) = fixture();
    std::fs::remove_dir_all(&entry.scope).unwrap();
    assert!(matches!(
        wake_pane_in(&paths, &entry.pane_id, dir.path()).unwrap(),
        Woken::Thawed { .. }
    ));
    assert!(
        hibernate::read(&paths).is_empty(),
        "gone scope is withdrawn"
    );
    std::fs::create_dir_all(entry.scope.join("cgroup.freeze")).unwrap();
    hibernate::record(&paths, entry.clone()).unwrap();
    assert!(wake_pane_in(&paths, &entry.pane_id, dir.path()).is_err());
    let retained = hibernate::read(&paths).remove(0);
    let json = serde_json::to_value(&retained).unwrap();
    assert!(
        json["wake_error"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
    let event: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(event["error"], json["wake_error"]);
    std::fs::remove_dir(entry.scope.join("cgroup.freeze")).unwrap();
    std::fs::write(entry.scope.join("cgroup.freeze"), "1").unwrap();
    assert!(matches!(
        wake_pane_in(&paths, &entry.pane_id, dir.path()).unwrap(),
        Woken::Thawed { .. }
    ));
    assert!(
        hibernate::read(&paths).is_empty(),
        "successful retry clears the failure"
    );
    entry.scope = dir.path().join("rimz-agent-foreign.scope");
    hibernate::record(&paths, entry.clone()).unwrap();
    assert!(wake_pane_in(&paths, &entry.pane_id, dir.path()).is_err());
    assert_eq!(hibernate::read(&paths), [entry]);
}

#[test]
fn reconcile_repairs_orphans_and_stale_records_without_touching_other_rooms() {
    let (dir, paths, slice, entry) = fixture();
    let orphan = slice.join(format!("{}orphan.scope", scope_prefix(&paths.workspace_id)));
    let foreign = slice.join("rimz-agent-another-room.scope");
    for scope in [&orphan, &foreign] {
        std::fs::create_dir_all(scope).unwrap();
        std::fs::write(scope.join("cgroup.events"), "frozen 1\n").unwrap();
        std::fs::write(scope.join("cgroup.freeze"), "1").unwrap();
    }
    let mut missing = entry.clone();
    missing.agent_id = "missing".into();
    missing.scope = slice.join(format!(
        "{}missing.scope",
        scope_prefix(&paths.workspace_id)
    ));
    hibernate::record(&paths, missing).unwrap();
    let report = reconcile_in(&paths, &paths.workspace_id, dir.path()).unwrap();
    assert_eq!(
        report,
        ReconcileReport {
            thawed: 1,
            withdrawn: 1
        }
    );
    assert_eq!(
        std::fs::read_to_string(orphan.join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert_eq!(
        std::fs::read_to_string(foreign.join("cgroup.freeze")).unwrap(),
        "1"
    );
    assert_eq!(hibernate::read(&paths), std::slice::from_ref(&entry));
    std::fs::write(entry.scope.join("cgroup.events"), "frozen 0\n").unwrap();
    reconcile_in(&paths, &paths.workspace_id, dir.path()).unwrap();
    assert!(hibernate::read(&paths).is_empty());
}

struct TestClock(std::cell::Cell<u64>);

impl Clock for TestClock {
    fn elapsed_ms(&self) -> u64 {
        self.0.get()
    }
    fn sleep(&self, ms: u64) {
        self.0.set(self.0.get() + ms);
    }
}

fn dwell_case(
    queue: impl Fn(u64) -> Option<u64>,
    focused: impl Fn(u64) -> Option<bool>,
    expected: Option<(&str, u64)>,
    aborted_at: u64,
) {
    let (dir, paths, _, entry) = fixture();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let stamp = wake_stamp_path(&runtime, Some(&entry.pane_id));
    crate::disk::atomic::write_temp_then_rename_cache(&stamp, &jiff::Timestamp::UNIX_EPOCH)
        .unwrap();
    let before_stamp = std::fs::read(&stamp).unwrap();
    let before_record = std::fs::read(&paths.hibernation).unwrap();
    let audit = paths.audit_path("hibernate.log.jsonl");
    std::fs::create_dir_all(audit.parent().unwrap()).unwrap();
    std::fs::write(&audit, "").unwrap();
    let clock = TestClock(std::cell::Cell::new(0));
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: Some(0),
    };
    let focus = || focused(clock.elapsed_ms());
    let result = wake_focus_with(
        &paths,
        &runtime,
        &request,
        dir.path(),
        || focus_dwell(&clock, || queue(clock.elapsed_ms()), focus),
        focus,
        |_| {},
    )
    .unwrap();
    if let Some((cause, elapsed)) = expected {
        assert_eq!(
            clock.elapsed_ms(),
            elapsed,
            "thaw must follow the dwell decision"
        );
        assert!(matches!(result, Woken::Thawed { .. }));
        assert_eq!(
            std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert!(hibernate::read(&paths).is_empty());
        let record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&audit).unwrap()).unwrap();
        assert_eq!(record["trigger"], "helper");
        assert_eq!(record["dwell"], cause);
        assert!(matches!(
            read_wake_stamp(&runtime, Some(&entry.pane_id)),
            Some(WakeStamp::Focus { .. })
        ));
    } else {
        assert_eq!(
            clock.elapsed_ms(),
            aborted_at,
            "abort must follow the dwell decision"
        );
        assert_eq!(
            std::fs::read(&stamp).unwrap(),
            before_stamp,
            "aborted dwell must not stamp"
        );
        assert_eq!(
            std::fs::read(&paths.hibernation).unwrap(),
            before_record,
            "aborted dwell must not alter the record"
        );
        assert_eq!(
            std::fs::read(&audit).unwrap(),
            b"",
            "aborted dwell must not log"
        );
        assert_eq!(
            std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
            "1"
        );
    }
}

#[test]
fn dwell_elapsed_thaws_while_focused() {
    dwell_case(|_| Some(3), |_| Some(true), Some(("elapsed", 1_000)), 0);
}

#[test]
fn focus_stamp_failure_still_withdraws_the_thawed_record() {
    let (dir, paths, _, entry) = fixture();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    // A non-empty directory at the stamp path makes the atomic rename fail.
    let stamp = wake_stamp_path(&runtime, Some(&entry.pane_id));
    std::fs::create_dir_all(stamp.join("blocker")).unwrap();
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: Some(0),
    };
    let result = wake_focus_with(
        &paths,
        &runtime,
        &request,
        dir.path(),
        || Some(Dwell::Elapsed),
        || Some(true),
        |_| {},
    );
    assert!(matches!(result, Ok(Woken::Thawed { .. })), "{result:?}");
    assert_eq!(
        std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert!(
        hibernate::read(&paths).is_empty(),
        "a thawed agent must not stay recorded as hibernating"
    );
}

#[test]
fn dwell_input_growth_thaws_while_focused() {
    dwell_case(
        |ms| Some(if ms >= 500 { 4 } else { 3 }),
        |_| Some(true),
        Some(("input", 500)),
        0,
    );
}

#[test]
fn dwell_focus_out_growth_aborts_without_writes() {
    dwell_case(
        |ms| Some(if ms >= 500 { 6 } else { 3 }),
        |ms| Some(ms < 500),
        None,
        500,
    );
}

#[test]
fn dwell_departure_at_expiry_aborts_without_writes() {
    dwell_case(|_| Some(3), |ms| Some(ms < 800), None, 1_000);
}

#[test]
fn dwell_settle_growth_is_only_baseline() {
    dwell_case(
        |ms| Some(if ms >= 100 { 4 } else { 3 }),
        |_| Some(true),
        Some(("elapsed", 1_000)),
        0,
    );
}

#[test]
fn dwell_unavailable_tty_still_thaws_at_expiry() {
    dwell_case(|_| None, |_| Some(true), Some(("elapsed", 1_000)), 0);
}

#[test]
fn dwell_failed_focus_sample_thaws() {
    dwell_case(
        |ms| Some(if ms >= 500 { 4 } else { 3 }),
        |_| None,
        Some(("input", 500)),
        0,
    );
}

#[test]
fn dwell_counts_time_before_helper_start() {
    let clock = TestClock(std::cell::Cell::new(600));
    assert_eq!(
        focus_dwell(&clock, || Some(3), || Some(true)),
        Some(Dwell::Elapsed)
    );
    assert_eq!(clock.elapsed_ms(), 1_000);
    let clock = TestClock(std::cell::Cell::new(1_200));
    assert_eq!(
        focus_dwell(
            &clock,
            || panic!("expired dwell needs no queue"),
            || Some(true)
        ),
        Some(Dwell::Elapsed)
    );
    assert_eq!(clock.elapsed_ms(), 1_200);
}

#[test]
fn focus_unrecorded_pane_writes_no_stamp() {
    let (dir, paths, _, entry) = fixture();
    hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: None,
    };
    assert_eq!(
        wake_focus_with(
            &paths,
            &runtime,
            &request,
            dir.path(),
            || panic!("unrecorded pane needs no dwell"),
            || panic!("unrecorded pane needs no focus sample"),
            |_| {},
        )
        .unwrap(),
        Woken::NotHibernating
    );
    assert!(!wake_stamp_path(&runtime, Some(&entry.pane_id)).exists());
    assert!(!paths.audit_path("hibernate.log.jsonl").exists());
}

#[test]
fn focus_rechecked_after_lock_before_thaw() {
    let (dir, paths, _, entry) = fixture();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap();
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: None,
    };
    assert_eq!(
        wake_focus_with(
            &paths,
            &runtime,
            &request,
            dir.path(),
            || Some(Dwell::Elapsed),
            || Some(false),
            |_| {},
        )
        .unwrap(),
        Woken::NotHibernating
    );
    assert_eq!(
        std::fs::read_to_string(entry.scope.join("cgroup.freeze")).unwrap(),
        "1",
        "focus lost after dwell must veto the locked thaw"
    );
    assert!(!wake_stamp_path(&runtime, Some(&entry.pane_id)).exists());
    assert_eq!(hibernate::read(&paths), [entry]);
    assert!(!paths.audit_path("hibernate.log.jsonl").exists());
}

#[test]
fn wake_pane_on_unloaded_entry_withdraws_nudges_and_returns_resuming() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%7".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();

    let entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "unloaded-1".into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 4096,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: None,
    };
    hibernate::record(&paths, entry.clone()).unwrap();

    let woken = wake_pane_with_timeout(
        &paths,
        &runtime,
        &pane,
        dir.path(),
        std::time::Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: entry.kind,
            agent_id: entry.agent_id,
        }
    );
    assert!(hibernate::read(&paths).is_empty());
    let mut buf = [0u8; 8];
    assert!(
        sock.recv(&mut buf).is_ok(),
        "waking an unloaded pane must nudge its control socket"
    );
}

#[test]
fn thaw_pane_on_unloaded_entry_withdraws_without_nudging_and_returns_withdrawn() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%8".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();

    let entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "unloaded-2".into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 4096,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: None,
    };
    hibernate::record(&paths, entry.clone()).unwrap();

    let thawed = thaw_pane_in(&paths, &pane, dir.path()).unwrap();
    assert_eq!(thawed, Thawed::Withdrawn(Box::new(entry)));
    assert!(hibernate::read(&paths).is_empty());
    let mut buf = [0u8; 8];
    assert_eq!(
        sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "thaw_pane on an unloaded entry must not nudge the wrapper to resume"
    );
}

#[test]
fn reconcile_withdraws_dead_wrapper_unloaded_entry_and_keeps_live_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();

    let live = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "live-wrap".into(),
        pane_id: "tmux:%11".parse().unwrap(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let dead = Entry {
        agent_id: "dead-wrap".into(),
        pane_id: "tmux:%12".parse().unwrap(),
        wrapper_pid: Some(999_999_999),
        wrapper_start: Some("1".to_owned()),
        ..live.clone()
    };
    hibernate::record(&paths, live.clone()).unwrap();
    hibernate::record(&paths, dead).unwrap();

    let report = reconcile_in(&paths, &id, dir.path()).unwrap();
    assert_eq!(report.withdrawn, 1);
    assert_eq!(hibernate::read(&paths), [live]);
}

#[test]
fn lock_timeout_wake_does_not_withdraw_unloading_entry() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%13".parse().unwrap();
    let entering = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "entering-1".into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: crate::store::hibernate::Stage::Unloading,
        unloaded_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    hibernate::record(&paths, entering.clone()).unwrap();
    let _lock =
        crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock")).unwrap();

    let woken = wake_pane_with_timeout(
        &paths,
        &runtime,
        &pane,
        dir.path(),
        std::time::Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: entering.kind.clone(),
            agent_id: entering.agent_id.clone(),
        }
    );
    assert_eq!(
        hibernate::read(&paths),
        [entering],
        "no path withdraws an entry that is still entering the unloaded stage"
    );
}

/// Writes `entries` as the merge base's typed rewrite leaves an unload entry: no stage, unload,
/// or wrapper fields, and the empty scope an unload records.
fn write_merge_base_record(paths: &crate::StatePaths, entries: &[(&str, &PaneId)]) {
    let entries: Vec<_> = entries
        .iter()
        .map(|(agent_id, pane)| {
            serde_json::json!({
                "kind": "claude",
                "agent_id": agent_id,
                "pane_id": pane,
                "scope": "",
                "provider_pid": 0,
                "frozen_at": jiff::Timestamp::UNIX_EPOCH,
                "reclaimed_bytes": 4096,
                "anon_at_freeze": 0,
                "step": 0,
                "wake_error": null,
            })
        })
        .collect();
    std::fs::create_dir_all(paths.hibernation.parent().unwrap()).unwrap();
    std::fs::write(
        &paths.hibernation,
        serde_json::to_vec(&serde_json::json!({ "version": 1, "entries": entries })).unwrap(),
    )
    .unwrap();
}

#[test]
fn wake_thaw_and_reconcile_withdraw_an_unload_entry_an_older_binary_stripped() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%30".parse().unwrap();
    let other: PaneId = "tmux:%31".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();
    write_merge_base_record(&paths, &[("stripped-a", &pane), ("stripped-b", &other)]);
    assert!(
        hibernate::read(&paths)
            .iter()
            .all(Entry::is_stripped_unload)
    );

    let woken = wake_pane_with_timeout(
        &paths,
        &runtime,
        &pane,
        dir.path(),
        std::time::Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "stripped-a".into(),
        }
    );
    let mut buf = [0u8; 8];
    assert!(
        sock.recv(&mut buf).is_ok(),
        "the wake nudges the stripped entry's hold"
    );
    assert!(
        crate::harness::hibernate::read_unload_wake_pending(&runtime, &pane).is_none(),
        "a stripped entry names no wrapper to wait on"
    );
    assert_eq!(hibernate::read(&paths).len(), 1);

    let report = reconcile_in(&paths, &id, dir.path()).unwrap();
    assert_eq!(report.withdrawn, 1);
    assert!(hibernate::read(&paths).is_empty());

    write_merge_base_record(&paths, &[("stripped-c", &pane)]);
    assert!(matches!(
        thaw_pane_in(&paths, &pane, dir.path()).unwrap(),
        Thawed::Withdrawn(entry) if entry.agent_id.as_str() == "stripped-c"
    ));
    assert!(hibernate::read(&paths).is_empty());
}

#[test]
fn a_replacements_withdrawal_is_undone_unless_its_bind_confirms_it() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id, &dir.path().join("state")).unwrap();
    let entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "replaced".into(),
        pane_id: "tmux:%34".parse().unwrap(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 4096,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let withdraw = || {
        let thawed = thaw_pane_in(&paths, &entry.pane_id, dir.path()).unwrap();
        assert!(hibernate::read(&paths).is_empty());
        assert!(is_pane_marked_closing(&paths, &entry.pane_id));
        ClosingWithdrawal::new(&paths, Some(thawed))
    };

    hibernate::record(&paths, entry.clone()).unwrap();
    drop(withdraw());
    assert_eq!(
        hibernate::read(&paths),
        std::slice::from_ref(&entry),
        "a replacement that never bound leaves the agent held"
    );
    assert!(!is_pane_marked_closing(&paths, &entry.pane_id));

    withdraw().confirm();
    assert!(hibernate::read(&paths).is_empty());
    assert!(is_pane_marked_closing(&paths, &entry.pane_id));
}

#[test]
fn lock_timeout_wake_resumes_only_the_target_panes_unloaded_entry() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let bind = |pane: &PaneId| {
        let path = runtime.wrapper_control_socket_path(pane);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sock = UnixDatagram::bind(&path).unwrap();
        sock.set_nonblocking(true).unwrap();
        sock
    };
    let target = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "target".into(),
        pane_id: "tmux:%32".parse().unwrap(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let bystander = Entry {
        agent_id: "bystander".into(),
        pane_id: "tmux:%33".parse().unwrap(),
        ..target.clone()
    };
    let target_sock = bind(&target.pane_id);
    let bystander_sock = bind(&bystander.pane_id);
    hibernate::record(&paths, target.clone()).unwrap();
    hibernate::record(&paths, bystander.clone()).unwrap();
    let _lock =
        crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock")).unwrap();

    let woken = wake_pane_with_timeout(
        &paths,
        &runtime,
        &target.pane_id,
        dir.path(),
        std::time::Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: target.kind.clone(),
            agent_id: target.agent_id.clone(),
        }
    );
    assert_eq!(hibernate::read(&paths), [bystander]);
    let mut buf = [0u8; 8];
    assert!(target_sock.recv(&mut buf).is_ok());
    assert_eq!(
        bystander_sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a lock-timeout wake must not cold-start another pane's unloaded agent"
    );
}

#[test]
fn wake_swap_pane_thaws_swap_and_leaves_unloaded_untouched() {
    use std::os::unix::net::UnixDatagram;

    let (dir, paths, _, swap_entry) = fixture();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let unloaded_pane: PaneId = "tmux:%14".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&unloaded_pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();

    let unloaded_entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "unloaded-stay".into(),
        pane_id: unloaded_pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 1024,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    hibernate::record(&paths, unloaded_entry.clone()).unwrap();

    assert!(
        !wake_swap_pane_in(&paths, &unloaded_pane, dir.path()).unwrap(),
        "wake_swap_pane must decline unloaded panes without waking them"
    );
    assert!(
        hibernate::read(&paths).contains(&unloaded_entry),
        "unloaded entry must remain intact"
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "wake_swap_pane must not nudge the unloaded wrapper"
    );

    assert!(
        wake_swap_pane_in(&paths, &swap_entry.pane_id, dir.path()).unwrap(),
        "wake_swap_pane must thaw swap-frozen panes"
    );
    assert_eq!(
        std::fs::read_to_string(swap_entry.scope.join("cgroup.freeze")).unwrap(),
        "0"
    );
    assert_eq!(hibernate::read(&paths), [unloaded_entry]);
}

#[test]
fn wake_pane_on_unloaded_records_pending_marker_and_second_wake_keeps_resuming() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%15".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();

    let entry = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "unloaded-pending".into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 2048,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    hibernate::record(&paths, entry.clone()).unwrap();

    assert_eq!(
        wake_pane_with_timeout(
            &paths,
            &runtime,
            &pane,
            dir.path(),
            std::time::Duration::from_secs(1),
        )
        .unwrap(),
        Woken::Resuming {
            kind: entry.kind.clone(),
            agent_id: entry.agent_id.clone(),
        }
    );
    let pending = read_unload_wake_pending(&runtime, &pane)
        .expect("wake_pane on unloaded entry must record UnloadWakePending before withdrawal");
    assert_eq!(pending.kind, entry.kind);
    assert_eq!(pending.agent_id, entry.agent_id);
    assert_eq!(pending.stamped_at, None);

    // A second concurrent caller arriving after withdrawal but before the provider starts
    // must still observe Woken::Resuming rather than NotHibernating.
    assert_eq!(
        wake_pane_with_timeout(
            &paths,
            &runtime,
            &pane,
            dir.path(),
            std::time::Duration::from_secs(1),
        )
        .unwrap(),
        Woken::Resuming {
            kind: entry.kind,
            agent_id: entry.agent_id,
        }
    );
}

#[test]
fn reconcile_keeping_unloaded_shields_only_listed_dead_unloaded_entries() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();

    let live_unloaded = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "live-unloaded".into(),
        pane_id: "tmux:%20".parse().unwrap(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: crate::store::hibernate::Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let shielded_dead = Entry {
        agent_id: "shielded-dead".into(),
        pane_id: "tmux:%21".parse().unwrap(),
        wrapper_pid: Some(999_999_999),
        wrapper_start: Some("1".to_owned()),
        ..live_unloaded.clone()
    };
    let unshielded_dead = Entry {
        agent_id: "unshielded-dead".into(),
        pane_id: "tmux:%22".parse().unwrap(),
        ..shielded_dead.clone()
    };
    let stranded_unloading = Entry {
        agent_id: "stranded-unloading".into(),
        pane_id: "tmux:%23".parse().unwrap(),
        stage: crate::store::hibernate::Stage::Unloading,
        unloaded_at: None,
        ..shielded_dead.clone()
    };
    let uid = nix::unistd::Uid::current().as_raw();
    let swap_scope = dir.path().join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}swap-1.scope",
        crate::proc::cgroup::scope_prefix(&id)
    ));
    let dead_swap = Entry {
        agent_id: "dead-swap".into(),
        pane_id: "tmux:%24".parse().unwrap(),
        scope: swap_scope,
        provider_pid: 999_999_998,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
        ..live_unloaded.clone()
    };
    for entry in [
        &live_unloaded,
        &shielded_dead,
        &unshielded_dead,
        &stranded_unloading,
        &dead_swap,
    ] {
        hibernate::record(&paths, entry.clone()).unwrap();
    }

    let keep = std::collections::BTreeSet::from([
        (shielded_dead.kind.clone(), shielded_dead.agent_id.clone()),
        (
            stranded_unloading.kind.clone(),
            stranded_unloading.agent_id.clone(),
        ),
        (dead_swap.kind.clone(), dead_swap.agent_id.clone()),
    ]);
    let report = reconcile_in_keeping(&paths, &id, dir.path(), &keep).unwrap();
    assert_eq!(
        report.withdrawn, 3,
        "unshielded dead unloaded, stranded unloading, and dead swap must all be withdrawn"
    );
    let remaining = hibernate::read(&paths);
    assert!(
        remaining.contains(&live_unloaded),
        "live unloaded wrapper must remain"
    );
    assert!(
        remaining.contains(&shielded_dead),
        "shielded dead unloaded entry must remain for rebirth"
    );
    assert_eq!(remaining.len(), 2);
}

#[test]
fn wake_swap_pane_grants_wake_grace_against_immediate_refreeze() {
    let (dir, paths, _, swap_entry) = fixture();
    let runtime =
        crate::RuntimePaths::under(paths.workspace_id.clone(), &dir.path().join("rt")).unwrap();

    let woken = wake_with(
        &paths,
        &runtime,
        &swap_entry.pane_id,
        dir.path(),
        std::time::Duration::from_secs(5),
        WakeTrigger::Sync,
        UnloadedWakePolicy::Decline,
        |_| {},
    )
    .unwrap();
    assert!(
        !matches!(woken, Woken::Resuming { .. }),
        "swap-only wake must thaw a swap-frozen pane, got {woken:?}"
    );
    assert!(
        crate::harness::hibernate::wake_stamp_holds(
            &crate::harness::hibernate::RuntimeReads::new(&runtime),
            Some(&swap_entry.pane_id),
            std::time::Duration::from_secs(180),
            jiff::Timestamp::now(),
        ),
        "swap-only wake must write WakeStamp::Sync so the next idle pass does not refreeze within grace"
    );
}

#[test]
fn wake_pane_returns_resuming_for_unloading_entry_without_withdrawing() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%25".parse().unwrap();
    let entering = Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "entering-wake-1".into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 0,
        stage: crate::store::hibernate::Stage::Unloading,
        unloaded_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    hibernate::record(&paths, entering.clone()).unwrap();

    let woken = wake_pane_with_timeout(
        &paths,
        &runtime,
        &pane,
        dir.path(),
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: entering.kind.clone(),
            agent_id: entering.agent_id.clone(),
        },
        "wake_pane must answer Resuming while an entry is still Unloading"
    );
    assert_eq!(
        hibernate::read(&paths),
        [entering],
        "wake_pane must not withdraw an Unloading entry"
    );
}
