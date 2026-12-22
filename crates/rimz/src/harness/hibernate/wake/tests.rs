use std::os::unix::net::UnixDatagram;

use super::*;
use crate::store::hibernate::{self, Entry, Stage};

fn unloaded_entry(agent_id: &str, pane: &PaneId) -> Entry {
    Entry {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: agent_id.into(),
        pane_id: pane.clone(),
        scope: PathBuf::new(),
        provider_pid: 0,
        frozen_at: jiff::Timestamp::UNIX_EPOCH,
        wake_error: None,
        reclaimed_bytes: 4096,
        stage: Stage::Unloaded,
        unloaded_at: Some(jiff::Timestamp::UNIX_EPOCH),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    }
}

fn bind_control_socket(runtime: &crate::RuntimePaths, pane: &PaneId) -> UnixDatagram {
    let sock_path = runtime.wrapper_control_socket_path(pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();
    sock
}

fn fixture() -> (
    tempfile::TempDir,
    crate::StatePaths,
    crate::RuntimePaths,
    UnixDatagram,
    Entry,
) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("runtime")).unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let sock = bind_control_socket(&runtime, &pane);
    let entry = unloaded_entry("session", &pane);
    hibernate::record(&paths, entry.clone()).unwrap();
    (dir, paths, runtime, sock, entry)
}

#[test]
fn helper_wake_records_focus_latency_and_withdraws_unloaded_entry() {
    let (_dir, paths, runtime, sock, entry) = fixture();
    let requested = crate::utils::time::unix_now_ms().saturating_sub(100);
    let woken = wake_with(
        &paths,
        &runtime,
        &entry.pane_id,
        std::time::Duration::ZERO,
        WakeTrigger::Helper {
            requested_at_ms: Some(requested),
            ready: &mut || true,
        },
        WakeMode::Resume,
    )
    .unwrap();
    assert_eq!(
        woken,
        Woken::Resuming {
            kind: entry.kind.clone(),
            agent_id: entry.agent_id.clone(),
        }
    );
    let mut buf = [0u8; 8];
    assert!(sock.recv(&mut buf).is_ok());
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(record["trigger"], "helper");
    assert_eq!(record["dwell"], "elapsed");
    assert!(record["focus_to_thaw_ms"].as_u64().unwrap() >= 100);
    assert!(hibernate::read(&paths).is_empty());
}

#[test]
fn no_op_wake_does_not_create_an_unborn_workspace() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let paths =
        crate::StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    assert_eq!(
        wake_pane_at(&paths, &"tmux:%3".parse().unwrap()).unwrap(),
        Woken::NotHibernating
    );
    assert!(
        !paths.root.exists(),
        "a no-op wake must not materialize an unregistered room directory"
    );
}

#[test]
fn no_op_reconcile_does_not_create_an_unborn_workspace() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let paths =
        crate::StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    reconcile_at(&paths).unwrap();
    assert!(
        !paths.root.exists(),
        "a no-op reconcile must not materialize an unregistered room directory"
    );
}

#[test]
fn room_without_hibernation_state_is_untouched_by_wake() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let paths =
        crate::StatePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    std::fs::create_dir_all(&paths.root).unwrap();
    assert_eq!(
        wake_pane_at(&paths, &"tmux:%3".parse().unwrap()).unwrap(),
        Woken::NotHibernating
    );
    assert_eq!(
        std::fs::read_dir(&paths.root).unwrap().count(),
        0,
        "ordinary pane input must not create hibernation state"
    );
}

#[test]
fn wake_records_diagnostic_and_is_idempotent_after_pending_clears() {
    let (_dir, paths, runtime, sock, entry) = fixture();
    assert_eq!(
        wake_pane_with_timeout(
            &paths,
            &runtime,
            &entry.pane_id,
            std::time::Duration::from_secs(1),
        )
        .unwrap(),
        Woken::Resuming {
            kind: entry.kind.clone(),
            agent_id: entry.agent_id.clone(),
        }
    );
    let mut buf = [0u8; 8];
    assert!(sock.recv(&mut buf).is_ok());
    assert!(hibernate::read(&paths).is_empty());
    clear_unload_wake_pending(&runtime, &entry.pane_id);
    assert_eq!(
        wake_pane_with_timeout(
            &paths,
            &runtime,
            &entry.pane_id,
            std::time::Duration::from_secs(1),
        )
        .unwrap(),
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
    assert_eq!(record["reclaimed_bytes"], entry.reclaimed_bytes);
    assert!(record["thaw_ms"].is_number());
    assert!(record["focus_to_thaw_ms"].is_null());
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

fn dwell_case(focused: impl Fn(u64) -> Option<bool>, expected: Option<u64>, aborted_at: u64) {
    let (_dir, paths, runtime, sock, entry) = fixture();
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
        || focus_dwell(&clock, focus),
        focus,
    )
    .unwrap();
    let mut buf = [0u8; 8];
    if let Some(elapsed) = expected {
        assert_eq!(
            clock.elapsed_ms(),
            elapsed,
            "wake must follow the dwell decision"
        );
        assert!(matches!(result, Woken::Resuming { .. }));
        assert!(sock.recv(&mut buf).is_ok());
        assert!(hibernate::read(&paths).is_empty());
        let record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&audit).unwrap()).unwrap();
        assert_eq!(record["trigger"], "helper");
        assert_eq!(record["dwell"], "elapsed");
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
            sock.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn dwell_elapsed_wakes_while_focused() {
    dwell_case(|_| Some(true), Some(1_000), 0);
}

#[test]
fn focus_stamp_failure_still_withdraws_the_woken_record() {
    let (_dir, paths, runtime, sock, entry) = fixture();
    let stamp = wake_stamp_path(&runtime, Some(&entry.pane_id));
    std::fs::create_dir_all(stamp.join("blocker")).unwrap();
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: Some(0),
    };
    let result = wake_focus_with(&paths, &runtime, &request, || true, || Some(true));
    assert!(matches!(result, Ok(Woken::Resuming { .. })), "{result:?}");
    let mut buf = [0u8; 8];
    assert!(sock.recv(&mut buf).is_ok());
    assert!(
        hibernate::read(&paths).is_empty(),
        "a woken agent must not stay recorded as hibernating"
    );
}

#[test]
fn dwell_departure_at_expiry_aborts_without_writes() {
    dwell_case(|ms| Some(ms < 800), None, 1_000);
}

#[test]
fn dwell_failed_focus_sample_wakes() {
    dwell_case(|_| None, Some(1_000), 0);
}

#[test]
fn dwell_counts_time_before_helper_start() {
    let clock = TestClock(std::cell::Cell::new(600));
    assert!(focus_dwell(&clock, || Some(true)));
    assert_eq!(clock.elapsed_ms(), 1_000);
    let clock = TestClock(std::cell::Cell::new(1_200));
    assert!(focus_dwell(&clock, || Some(true)));
    assert_eq!(clock.elapsed_ms(), 1_200);
}

#[test]
fn focus_unrecorded_pane_writes_no_stamp() {
    let (_dir, paths, runtime, _sock, entry) = fixture();
    hibernate::withdraw(&paths, &entry.kind, &entry.agent_id).unwrap();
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
            || panic!("unrecorded pane needs no dwell"),
            || panic!("unrecorded pane needs no focus sample"),
        )
        .unwrap(),
        Woken::NotHibernating
    );
    assert!(!wake_stamp_path(&runtime, Some(&entry.pane_id)).exists());
    assert!(!paths.audit_path("hibernate.log.jsonl").exists());
}

#[test]
fn focus_rechecked_after_lock_before_wake() {
    let (_dir, paths, runtime, sock, entry) = fixture();
    let request = WakeHelperRequest {
        workspace_id: paths.workspace_id.clone(),
        pane_id: entry.pane_id.clone(),
        requested_at_ms: None,
    };
    assert_eq!(
        wake_focus_with(&paths, &runtime, &request, || true, || Some(false)).unwrap(),
        Woken::NotHibernating
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "focus lost after dwell must veto the locked wake"
    );
    assert!(!wake_stamp_path(&runtime, Some(&entry.pane_id)).exists());
    assert_eq!(hibernate::read(&paths), [entry]);
    assert!(!paths.audit_path("hibernate.log.jsonl").exists());
}

#[test]
fn wake_pane_on_unloaded_entry_withdraws_nudges_and_returns_resuming() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%7".parse().unwrap();
    let sock = bind_control_socket(&runtime, &pane);

    let entry = unloaded_entry("unloaded-1", &pane);
    hibernate::record(&paths, entry.clone()).unwrap();

    let woken =
        wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::from_secs(1)).unwrap();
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
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%8".parse().unwrap();
    let sock = bind_control_socket(&runtime, &pane);

    let entry = unloaded_entry("unloaded-2", &pane);
    hibernate::record(&paths, entry.clone()).unwrap();

    let thawed = thaw_pane_in(&paths, &pane).unwrap();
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
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id, &dir.path().join("state")).unwrap();

    let live = unloaded_entry("live-wrap", &"tmux:%11".parse().unwrap());
    let dead = Entry {
        agent_id: "dead-wrap".into(),
        pane_id: "tmux:%12".parse().unwrap(),
        wrapper_pid: Some(999_999_999),
        wrapper_start: Some("1".to_owned()),
        ..live.clone()
    };
    hibernate::record(&paths, live.clone()).unwrap();
    hibernate::record(&paths, dead).unwrap();

    let report = reconcile_at(&paths).unwrap();
    assert_eq!(report.withdrawn, 1);
    assert_eq!(hibernate::read(&paths), [live]);
}

#[test]
fn lock_timeout_wake_does_not_withdraw_unloading_entry() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%13".parse().unwrap();
    let entering = Entry {
        stage: Stage::Unloading,
        unloaded_at: None,
        ..unloaded_entry("entering-1", &pane)
    };
    hibernate::record(&paths, entering.clone()).unwrap();
    let _lock =
        crate::disk::lock::WorkspaceLock::acquire(&paths.lock_path("hibernate.lock")).unwrap();

    let woken = wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::ZERO).unwrap();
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
fn wake_thaw_and_reconcile_release_an_unload_entry_an_older_binary_stripped() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%30".parse().unwrap();
    let other: PaneId = "tmux:%31".parse().unwrap();
    let sock = bind_control_socket(&runtime, &pane);
    let other_sock = bind_control_socket(&runtime, &other);
    write_merge_base_record(&paths, &[("stripped-a", &pane), ("stripped-b", &other)]);
    assert!(hibernate::read_with_legacy(&paths).1);

    let woken =
        wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::from_secs(1)).unwrap();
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
        other_sock.recv(&mut buf).is_ok(),
        "one-time release drops and nudges all stripped legacy entries"
    );
    assert!(!hibernate::read_with_legacy(&paths).1);
    assert!(hibernate::read(&paths).is_empty());

    write_merge_base_record(&paths, &[("stripped-c", &pane)]);
    assert_eq!(thaw_pane_in(&paths, &pane).unwrap(), Thawed::NotHibernating);
    assert!(!hibernate::read_with_legacy(&paths).1);
    assert_eq!(
        sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "closing a pane with a stripped legacy entry must mark it closing without nudging"
    );

    clear_pane_closing(&paths, &pane);
    write_merge_base_record(&paths, &[("stripped-d", &other)]);
    reconcile_at(&paths).unwrap();
    assert!(!hibernate::read_with_legacy(&paths).1);
    assert!(hibernate::read(&paths).is_empty());
}

#[test]
fn a_replacements_withdrawal_is_undone_unless_its_bind_confirms_it() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id, &dir.path().join("state")).unwrap();
    let entry = unloaded_entry("replaced", &"tmux:%34".parse().unwrap());
    let withdraw = || {
        let thawed = thaw_pane_in(&paths, &entry.pane_id).unwrap();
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
fn lock_timeout_wake_resumes_only_the_target_panes_unloaded_entry_and_records_diagnostic() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let target = unloaded_entry("target", &"tmux:%32".parse().unwrap());
    let bystander = unloaded_entry("bystander", &"tmux:%33".parse().unwrap());
    let target_sock = bind_control_socket(&runtime, &target.pane_id);
    let bystander_sock = bind_control_socket(&runtime, &bystander.pane_id);
    hibernate::record(&paths, target.clone()).unwrap();
    hibernate::record(&paths, bystander.clone()).unwrap();
    let lock_path = paths.lock_path("hibernate.lock");
    let _lock = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();

    let woken =
        wake_pane_with_timeout(&paths, &runtime, &target.pane_id, std::time::Duration::ZERO)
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
    let log = std::fs::read_to_string(paths.audit_path("hibernate.log.jsonl")).unwrap();
    let records: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let wakes: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "wake")
        .collect();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0]["trigger"], "lock_timeout");
    assert_eq!(wakes[0]["agent_id"], target.agent_id.as_str());
    let diagnostic = records.last().unwrap();
    assert_eq!(diagnostic["event"], "wake_lock_timeout");
    assert_eq!(diagnostic["workspace_id"], paths.workspace_id.as_str());
    assert_eq!(diagnostic["pane_id"], target.pane_id.to_string());
    assert_eq!(diagnostic["lock_path"], lock_path.to_str().unwrap());
    assert_eq!(diagnostic["withdrawn"], 1);
}

#[test]
fn ensure_loaded_pane_declines_unloaded_without_waking_and_admits_loaded() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let unloaded_pane: PaneId = "tmux:%14".parse().unwrap();
    let loaded_pane: PaneId = "tmux:%16".parse().unwrap();
    let sock = bind_control_socket(&runtime, &unloaded_pane);

    let unloaded_entry = unloaded_entry("unloaded-stay", &unloaded_pane);
    hibernate::record(&paths, unloaded_entry.clone()).unwrap();

    assert!(
        !ensure_loaded_pane(&store, &unloaded_pane).unwrap(),
        "ensure_loaded_pane must decline unloaded panes without waking them"
    );
    assert!(
        hibernate::read(&paths).contains(&unloaded_entry),
        "unloaded entry must remain intact"
    );
    let mut buf = [0u8; 8];
    assert_eq!(
        sock.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "ensure_loaded_pane must not nudge the unloaded wrapper"
    );
    assert!(
        ensure_loaded_pane(&store, &loaded_pane).unwrap(),
        "ensure_loaded_pane must admit loaded panes"
    );
}

#[test]
fn wake_pane_on_unloaded_records_pending_marker_and_second_wake_keeps_resuming() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%15".parse().unwrap();
    let _sock = bind_control_socket(&runtime, &pane);

    let entry = unloaded_entry("unloaded-pending", &pane);
    hibernate::record(&paths, entry.clone()).unwrap();

    assert_eq!(
        wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::from_secs(1),)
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

    assert_eq!(
        wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::from_secs(1),)
            .unwrap(),
        Woken::Resuming {
            kind: entry.kind,
            agent_id: entry.agent_id,
        }
    );
}

#[test]
fn reconcile_keeping_unloaded_shields_only_listed_dead_unloaded_entries() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id, &dir.path().join("state")).unwrap();

    let live_unloaded = unloaded_entry("live-unloaded", &"tmux:%20".parse().unwrap());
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
        stage: Stage::Unloading,
        unloaded_at: None,
        ..shielded_dead.clone()
    };
    for entry in [
        &live_unloaded,
        &shielded_dead,
        &unshielded_dead,
        &stranded_unloading,
    ] {
        hibernate::record(&paths, entry.clone()).unwrap();
    }

    let keep = std::collections::BTreeSet::from([
        (shielded_dead.kind.clone(), shielded_dead.agent_id.clone()),
        (
            stranded_unloading.kind.clone(),
            stranded_unloading.agent_id.clone(),
        ),
    ]);
    let report = reconcile_keeping_unloaded_at(&paths, &keep).unwrap();
    assert_eq!(
        report.withdrawn, 2,
        "unshielded dead unloaded and stranded unloading must both be withdrawn"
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
fn wake_pane_returns_resuming_for_unloading_entry_without_withdrawing() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let pane: PaneId = "tmux:%25".parse().unwrap();
    let entering = Entry {
        stage: Stage::Unloading,
        unloaded_at: None,
        ..unloaded_entry("entering-wake-1", &pane)
    };
    hibernate::record(&paths, entering.clone()).unwrap();

    let woken =
        wake_pane_with_timeout(&paths, &runtime, &pane, std::time::Duration::from_secs(5)).unwrap();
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
