use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use jiff::Timestamp;

use super::*;
use crate::agents::{AgentState, AgentStatus};
use crate::disk::atomic;
use crate::disk::lock::WorkspaceLock;
use crate::harness::throttle::Host;
use crate::harness::throttle::tests::{FakeHost, agent, workspace};
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};

fn write_launch_reservations_in(
    host: &Arc<dyn Host>,
    seats: &[LaunchReservationSeat],
) -> Result<LaunchReservationGuard, LaunchReservationErr> {
    match reserve_launch_seats_in(host, seats, &[], None)? {
        ReserveOutcome::Reserved(guard) => Ok(guard),
        ReserveOutcome::OverLimit {
            key,
            max,
            per: _,
            count,
        } => {
            panic!("unexpected over-limit without limits: {key} ({count}/{max})")
        }
    }
}

fn write_launch_reservations_locked_in(
    host: &Arc<dyn Host>,
    lock: &WorkspaceLock,
    seats: &[LaunchReservationSeat],
) -> Result<LaunchReservationGuard, LaunchReservationErr> {
    match reserve_launch_seats_locked_in(host, lock, seats, &[], None)? {
        ReserveOutcome::Reserved(guard) => Ok(guard),
        ReserveOutcome::OverLimit {
            key,
            max,
            per: _,
            count,
        } => {
            panic!("unexpected over-limit without limits: {key} ({count}/{max})")
        }
    }
}

fn seat(id: &str, ws: &WorkspaceId, labels: &[&str]) -> LaunchReservationSeat {
    LaunchReservationSeat {
        seat_id: AgentSessionId::from(id),
        workspace_id: ws.clone(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
    }
}

fn labeled_agent(id: &str, status: AgentStatus, labels: &[&str]) -> AgentState {
    let mut row = agent(id, status);
    row.labels = labels.iter().map(|label| (*label).to_owned()).collect();
    row
}

fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(base: &Path, current: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        let Ok(entries) = std::fs::read_dir(current) else {
            return;
        };
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let rel = path.strip_prefix(base).expect("relative").to_path_buf();
            if entry.file_type().expect("file type").is_dir() {
                out.insert(rel, None);
                walk(base, &path, out);
            } else {
                out.insert(rel, Some(std::fs::read(&path).expect("read file")));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn write_round_trips_durable_record_shape_and_skips_unlabeled_seats() {
    let fake = FakeHost::new();
    fake.set_owner(4242, Some("987654321".to_owned()));
    let ws = workspace();

    let _empty = write_launch_reservations_in(&fake.host(), &[seat("launch_unlabeled", &ws, &[])])
        .expect("unlabeled write succeeds");
    assert!(!fake.queue_lock().exists());
    assert!(!fake.launch_reservations_dir().exists());

    let fsyncs_before = atomic::testkit::fsync_count();
    let _guard = write_launch_reservations_in(
        &fake.host(),
        &[
            seat("launch_seat_1", &ws, &["heavy", "acct:work", "heavy"]),
            seat("launch_seat_unlabeled", &ws, &[]),
        ],
    )
    .expect("labeled write succeeds");
    let fsyncs_after = atomic::testkit::fsync_count();

    assert!(
        fsyncs_after >= fsyncs_before + 2,
        "durable reservation write must fsync temp and parent dir (before={fsyncs_before}, after={fsyncs_after})"
    );
    let path = fake.launch_reservations_dir().join("launch_seat_1.json");
    assert!(path.is_file(), "expected reservation file at {path:?}");
    assert_eq!(
        reservation_json_paths(&fake.launch_reservations_dir()).expect("list reservations"),
        vec![path.clone()]
    );
    assert!(
        !fake
            .launch_reservations_dir()
            .join("launch_seat_unlabeled.json")
            .exists()
    );

    let raw = std::fs::read_to_string(&path).expect("read reservation json");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
    assert_eq!(
        parsed,
        serde_json::json!({
            "version": 1,
            "seat_id": "launch_seat_1",
            "workspace_id": ws.as_str(),
            "owner": { "pid": 4242, "start": "987654321" },
            "labels": ["acct:work", "heavy"],
            "created_ms": 1_000_000,
        })
    );

    let census = label_census_in(fake.as_ref(), None);
    assert_eq!(census.count("acct:work"), 1);
    assert_eq!(census.count("heavy"), 1);
    assert_eq!(census.count("missing"), 0);
}

#[test]
fn write_locked_entry_writes_under_caller_lock_and_refuses_foreign_pid_ns() {
    let expected_msg =
        "cannot write a launch reservation from a private PID namespace; rerun outside the sandbox";
    let results: Vec<_> = ["unlocked", "locked"]
        .into_iter()
        .map(|entry| {
            let fake = FakeHost::new();
            let ws = workspace();
            fake.set_allows_maintenance(false);
            let err = if entry == "locked" {
                let lock = WorkspaceLock::acquire(&fake.queue_lock()).expect("lock");
                write_launch_reservations_locked_in(
                    &fake.host(),
                    &lock,
                    &[seat("launch_foreign", &ws, &["heavy"])],
                )
                .expect_err("foreign PID ns must refuse")
            } else {
                write_launch_reservations_in(
                    &fake.host(),
                    &[seat("launch_foreign", &ws, &["heavy"])],
                )
                .expect_err("foreign PID ns must refuse")
            };
            let matches_variant = matches!(err, LaunchReservationErr::ForeignPidNamespace);
            let exists = fake
                .launch_reservations_dir()
                .join("launch_foreign.json")
                .exists();
            (entry, matches_variant, err.to_string(), exists)
        })
        .collect();
    assert_eq!(
        results,
        [
            ("unlocked", true, expected_msg.to_owned(), false),
            ("locked", true, expected_msg.to_owned(), false),
        ]
    );

    let fake = FakeHost::new();
    let ws = workspace();
    let lock = WorkspaceLock::acquire(&fake.queue_lock()).expect("lock");
    let guard = write_launch_reservations_locked_in(
        &fake.host(),
        &lock,
        &[seat("launch_held_lock", &ws, &["gpu"])],
    )
    .expect("write under held lock succeeds");
    drop(lock);
    let path = fake.launch_reservations_dir().join("launch_held_lock.json");
    assert!(path.is_file());
    guard.commit().expect("commit");
    assert!(!path.exists());
}

#[test]
fn release_is_idempotent_and_last_clone_drop_unlinks() {
    let fake = FakeHost::new();
    let ws = workspace();

    let guard = write_launch_reservations_in(
        &fake.host(),
        &[
            seat("launch_a", &ws, &["alpha"]),
            seat("launch_b", &ws, &["beta"]),
        ],
    )
    .expect("write");
    let path_a = fake.launch_reservations_dir().join("launch_a.json");
    let path_b = fake.launch_reservations_dir().join("launch_b.json");
    assert!(path_a.is_file());
    assert!(path_b.is_file());

    let clone = guard.clone();
    drop(guard);
    assert!(path_a.is_file(), "dropping non-last clone keeps file");
    assert!(path_b.is_file(), "dropping non-last clone keeps file");

    clone.commit().expect("commit");
    assert!(!path_a.exists(), "release unlinks file");
    assert!(!path_b.exists(), "release unlinks file");
    clone.commit().expect("commit");
    drop(clone);

    let dropped_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_c", &ws, &["gamma"])])
            .expect("write");
    let path_c = fake.launch_reservations_dir().join("launch_c.json");
    assert!(path_c.is_file());
    drop(dropped_guard);
    assert!(!path_c.exists(), "dropping last unreleased clone unlinks");

    let missing_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_d", &ws, &["delta"])])
            .expect("write");
    let path_d = fake.launch_reservations_dir().join("launch_d.json");
    std::fs::remove_file(&path_d).expect("remove manually");
    missing_guard.commit().expect("commit");
    assert!(!path_d.exists());
}

#[test]
fn dead_owner_filtered_without_mutation_and_unlinked_under_lock_while_foreign_owner_persists() {
    let fake = FakeHost::new();
    let ws = workspace();

    fake.become_owner(10);
    let dead_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_dead", &ws, &["heavy"])])
            .expect("write dead owner");

    fake.become_owner(20);
    let foreign_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_foreign", &ws, &["heavy"])])
            .expect("write foreign owner");

    fake.kill(10);
    fake.mark_foreign(20);

    let dead_path = fake.launch_reservations_dir().join("launch_dead.json");
    let foreign_path = fake.launch_reservations_dir().join("launch_foreign.json");
    let before = tree_snapshot(fake.dir.path());
    let census = label_census_in(fake.as_ref(), None);
    let after = tree_snapshot(fake.dir.path());

    assert_eq!(census.count("heavy"), 1, "foreign counts, dead does not");
    assert_eq!(before, after, "census must leave directory byte-identical");
    assert!(dead_path.is_file(), "census must not unlink dead owner");
    assert!(foreign_path.is_file());

    fake.become_owner(30);
    let live_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_live", &ws, &["heavy"])])
            .expect("next under-lock write");

    assert!(!dead_path.exists(), "under-lock write unlinks dead owner");
    assert!(
        foreign_path.is_file(),
        "under-lock write preserves foreign-namespace owner"
    );
    let census_after = label_census_in(fake.as_ref(), None);
    assert_eq!(census_after.count("heavy"), 2);
    live_guard.commit().expect("commit");
    drop(dead_guard);
    drop(foreign_guard);
}

#[test]
fn reservation_and_open_row_count_once_across_all_identity_forms() {
    let forms = ["provisional_agent_id", "launch_id", "prior_launch_ids"];
    let results: Vec<_> = forms
        .into_iter()
        .map(|form| {
            let fake = FakeHost::new();
            let ws = workspace();
            let _guard = write_launch_reservations_in(
                &fake.host(),
                &[seat("launch_seat_x", &ws, &["heavy", "acct:work"])],
            )
            .expect("write reservation");
            let row = match form {
                "provisional_agent_id" => {
                    labeled_agent("launch_seat_x", AgentStatus::Running, &["heavy"])
                }
                "launch_id" => {
                    let mut row =
                        labeled_agent("provider-session-1", AgentStatus::Running, &["heavy"]);
                    row.launch_id = Some(AgentSessionId::from("launch_seat_x"));
                    row
                }
                "prior_launch_ids" => {
                    let mut row =
                        labeled_agent("provider-session-2", AgentStatus::Running, &["heavy"]);
                    row.launch_id = Some(AgentSessionId::from("launch_newer"));
                    row.prior_launch_ids = vec![AgentSessionId::from("launch_seat_x")];
                    row
                }
                _ => unreachable!(),
            };
            fake.set_agents(&ws, vec![row]);
            let census = label_census_in(fake.as_ref(), None);
            (
                form,
                census.count("heavy"),
                census.count("acct:work"),
                fake.audit_reads.load(Ordering::SeqCst),
            )
        })
        .collect();
    assert_eq!(
        results,
        [
            ("provisional_agent_id", 1, 0, 0),
            ("launch_id", 1, 0, 0),
            ("prior_launch_ids", 1, 0, 0),
        ]
    );
}

#[test]
fn reservation_whose_row_failed_or_ended_does_not_count_while_owner_lives() {
    let cases = [
        "failed_in_snapshot",
        "ended_in_audit_agent_id",
        "ended_in_audit_launch_id",
        "ended_in_audit_prior_launch_ids",
        "failed_expelled_in_audit",
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|case| {
            let fake = FakeHost::new();
            let ws = workspace();
            let _guard =
                write_launch_reservations_in(&fake.host(), &[seat("launch_done", &ws, &["heavy"])])
                    .expect("write");
            match case {
                "failed_in_snapshot" => {
                    let row = labeled_agent("launch_done", AgentStatus::Failed, &["heavy"]);
                    fake.set_agents(&ws, vec![row]);
                }
                "ended_in_audit_agent_id" => {
                    let mut row = labeled_agent("launch_done", AgentStatus::Idle, &["heavy"]);
                    row.ended_at = Some(Timestamp::now());
                    fake.set_agents(&ws, Vec::new());
                    fake.set_audit_agents(&ws, vec![row]);
                }
                "ended_in_audit_launch_id" => {
                    let mut row = labeled_agent("provider-1", AgentStatus::Idle, &["heavy"]);
                    row.launch_id = Some(AgentSessionId::from("launch_done"));
                    row.ended_at = Some(Timestamp::now());
                    fake.set_agents(&ws, Vec::new());
                    fake.set_audit_agents(&ws, vec![row]);
                }
                "ended_in_audit_prior_launch_ids" => {
                    let mut row = labeled_agent("provider-2", AgentStatus::Idle, &["heavy"]);
                    row.launch_id = Some(AgentSessionId::from("launch_other"));
                    row.prior_launch_ids = vec![AgentSessionId::from("launch_done")];
                    row.ended_at = Some(Timestamp::now());
                    fake.set_agents(&ws, Vec::new());
                    fake.set_audit_agents(&ws, vec![row]);
                }
                "failed_expelled_in_audit" => {
                    let mut row = labeled_agent("launch_done", AgentStatus::Failed, &["heavy"]);
                    row.runtime_owner = Some(RuntimeOwner::new(
                        RuntimeOwnerKind::Agent,
                        "dead",
                        u32::MAX,
                        None,
                    ));
                    fake.set_agents(&ws, Vec::new());
                    fake.set_audit_agents(&ws, vec![row]);
                }
                _ => unreachable!(),
            }
            let census = label_census_in(fake.as_ref(), None);
            let expected_audit_reads = usize::from(case != "failed_in_snapshot");
            (
                case,
                census.count("heavy"),
                fake.audit_reads.load(Ordering::SeqCst) == expected_audit_reads,
            )
        })
        .collect();
    assert_eq!(
        results,
        [
            ("failed_in_snapshot", 0, true),
            ("ended_in_audit_agent_id", 0, true),
            ("ended_in_audit_launch_id", 0, true),
            ("ended_in_audit_prior_launch_ids", 0, true),
            ("failed_expelled_in_audit", 0, true),
        ]
    );
}

#[test]
fn census_skips_unreadable_rooms_and_only_reads_audit_when_unmatched_reservation_exists() {
    let fake = FakeHost::new();
    let ws_ok = WorkspaceId::from_project_root(Path::new("/repo-ok"));
    let ws_bad = WorkspaceId::from_project_root(Path::new("/repo-bad"));
    fake.set_agents(
        &ws_ok,
        vec![labeled_agent("open-1", AgentStatus::Running, &["heavy"])],
    );
    fake.rooms
        .lock()
        .unwrap()
        .insert(ws_bad.to_string(), Err("torn log".to_owned()));

    let census = label_census_in(fake.as_ref(), None);
    assert_eq!(census.count("heavy"), 1);
    assert_eq!(
        fake.audit_reads.load(Ordering::SeqCst),
        0,
        "no unmatched reservations means zero audit reads"
    );

    let _guard = write_launch_reservations_in(
        &fake.host(),
        &[
            seat("launch_ok_res", &ws_ok, &["heavy"]),
            seat("launch_bad_res", &ws_bad, &["heavy"]),
        ],
    )
    .expect("write");

    let census_with_res = label_census_in(fake.as_ref(), None);
    assert_eq!(census_with_res.count("heavy"), 3);
    assert_eq!(
        fake.audit_reads.load(Ordering::SeqCst),
        1,
        "audit reads only the readable room with an unmatched reservation"
    );
}

#[test]
fn corrupt_files_ignored_by_census_and_unlinked_under_lock_while_census_is_byte_identical() {
    let fake = FakeHost::new();
    let ws = workspace();
    let dir = fake.launch_reservations_dir();
    std::fs::create_dir_all(&dir).expect("mkdir");

    let corrupt_json = dir.join("corrupt.json");
    std::fs::write(&corrupt_json, b"{\"version\": 1, ").expect("write corrupt");
    let bad_workspace = dir.join("bad_ws.json");
    std::fs::write(
        &bad_workspace,
        serde_json::json!({
            "version": 1,
            "seat_id": "launch_bad_ws",
            "workspace_id": "not-a-ws",
            "owner": { "pid": 1, "start": null },
            "labels": ["heavy"],
            "created_ms": 1,
        })
        .to_string(),
    )
    .expect("write bad ws");
    let future_version = dir.join("future.json");
    std::fs::write(
        &future_version,
        serde_json::json!({
            "version": 99,
            "seat_id": "launch_future",
            "workspace_id": ws.as_str(),
            "owner": { "pid": 1, "start": null },
            "labels": ["future"],
            "created_ms": 1,
        })
        .to_string(),
    )
    .expect("write future");
    let temp_sibling = dir.join("launch_x.json.tmp.1.0123456789abcdef0123456789abcdef");
    std::fs::write(&temp_sibling, b"partial").expect("write temp sibling");
    let dir_named_json = dir.join("unreadable_dir.json");
    std::fs::create_dir(&dir_named_json).expect("mkdir unreadable_dir.json");

    let live_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_good", &ws, &["heavy"])])
            .expect("write live before checking census");
    let before = tree_snapshot(fake.dir.path());
    let census = label_census_in(fake.as_ref(), None);
    let after = tree_snapshot(fake.dir.path());

    assert_eq!(census.count("heavy"), 1);
    assert_eq!(census.count("future"), 0);
    assert_eq!(before, after, "census leaves directory tree byte-identical");
    assert!(!corrupt_json.exists(), "under-lock write unlinked corrupt");
    assert!(
        !bad_workspace.exists(),
        "under-lock write unlinked invalid workspace_id"
    );
    assert!(
        future_version.is_file(),
        "under-lock write preserves unknown future version"
    );
    assert!(
        temp_sibling.is_file(),
        "under-lock write ignores non-json temp sibling"
    );
    assert!(
        dir_named_json.is_dir(),
        "unreadable directory entry does not wedge writes"
    );
    live_guard.commit().expect("commit");

    std::fs::write(&corrupt_json, b"truncated").expect("re-seed corrupt");
    let before_corrupt = tree_snapshot(fake.dir.path());
    let census_corrupt = label_census_in(fake.as_ref(), None);
    let after_corrupt = tree_snapshot(fake.dir.path());
    assert_eq!(census_corrupt.count("heavy"), 0);
    assert_eq!(
        before_corrupt, after_corrupt,
        "census ignores corrupt file without unlinking it"
    );
    assert!(corrupt_json.is_file());

    let next_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_next", &ws, &["heavy"])])
            .expect("next write unlinks corrupt");
    assert!(!corrupt_json.exists());
    next_guard.commit().expect("commit");
}

#[test]
fn excluded_launch_and_non_open_rows_are_omitted_from_census() {
    let fake = FakeHost::new();
    let ws = workspace();

    let mut source_with_launch_id = labeled_agent(
        "provider-src",
        AgentStatus::Running,
        &["heavy", "acct:work"],
    );
    source_with_launch_id.launch_id = Some(AgentSessionId::from("launch_source"));

    let source_without_launch_id =
        labeled_agent("provider-bare", AgentStatus::Idle, &["heavy", "acct:bare"]);

    let open_other = labeled_agent("provider-other", AgentStatus::Waiting, &["heavy"]);

    let mut ended = labeled_agent("ended-row", AgentStatus::Idle, &["heavy"]);
    ended.ended_at = Some(Timestamp::now());

    let failed = labeled_agent("launch_failed", AgentStatus::Failed, &["heavy"]);

    let mut dead = labeled_agent("dead-row", AgentStatus::Running, &["heavy"]);
    dead.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        None,
    ));

    let mut subagent = labeled_agent("sub-1", AgentStatus::Running, &["heavy"]);
    subagent.parent_agent_id = Some(AgentSessionId::from("provider-other"));

    fake.set_agents(
        &ws,
        vec![
            source_with_launch_id,
            source_without_launch_id,
            open_other,
            ended,
            failed,
            dead,
            subagent,
        ],
    );

    let _stale_source_res = write_launch_reservations_in(
        &fake.host(),
        &[seat("launch_source", &ws, &["heavy", "acct:work"])],
    )
    .expect("write");

    let all = label_census_in(fake.as_ref(), None);
    assert_eq!(all.count("heavy"), 3);
    assert_eq!(all.count("acct:work"), 1);
    assert_eq!(all.count("acct:bare"), 1);

    let excl_launch = label_census_in(fake.as_ref(), Some(&AgentSessionId::from("launch_source")));
    assert_eq!(excl_launch.count("heavy"), 2);
    assert_eq!(excl_launch.count("acct:work"), 0);
    assert_eq!(excl_launch.count("acct:bare"), 1);

    let excl_bare = label_census_in(fake.as_ref(), Some(&AgentSessionId::from("provider-bare")));
    assert_eq!(excl_bare.count("heavy"), 2);
    assert_eq!(excl_bare.count("acct:work"), 1);
    assert_eq!(excl_bare.count("acct:bare"), 0);
}

#[test]
fn race_a_commit_and_release_between_room_and_reservation_reads_counts_once() {
    let fake = FakeHost::new();
    let ws = workspace();
    fake.set_agents(&ws, Vec::new());

    let guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_race_a", &ws, &["heavy"])])
            .expect("write");
    let ws_hook = ws.clone();
    let guard_hook = guard.clone();
    fake.on_reservations_dir(move |host| {
        host.set_agents(
            &ws_hook,
            vec![labeled_agent(
                "launch_race_a",
                AgentStatus::Running,
                &["heavy"],
            )],
        );
        guard_hook.commit().expect("commit");
    });

    let census = label_census_in(fake.as_ref(), None);
    assert_eq!(
        census.count("heavy"),
        1,
        "seat committed and released before directory read must count once"
    );
    assert_eq!(
        fake.audit_reads.load(Ordering::SeqCst),
        0,
        "committed snapshot row needs no audit read"
    );
    drop(guard);

    let fake_post = FakeHost::new();
    fake_post.become_owner(77);
    fake_post.set_agents(&ws, Vec::new());

    let guard_post = write_launch_reservations_in(
        &fake_post.host(),
        &[seat("launch_race_a_post", &ws, &["heavy"])],
    )
    .expect("write");
    let ws_post = ws.clone();
    let guard_post_hook = guard_post.clone();
    fake_post.on_after_agents(move |host| {
        host.set_agents(
            &ws_post,
            vec![labeled_agent(
                "launch_race_a_post",
                AgentStatus::Running,
                &["heavy"],
            )],
        );
        guard_post_hook.commit().expect("commit");
        host.kill(77);
    });

    let census_post = label_census_in(fake_post.as_ref(), None);
    assert_eq!(
        census_post.count("heavy"),
        1,
        "seat committed, released, and owner exited after room read must count once"
    );
    assert_eq!(fake_post.audit_reads.load(Ordering::SeqCst), 1);
    drop(guard_post);
}

#[test]
fn race_b_open_row_committing_between_room_and_audit_reads_counts_once() {
    let fake = FakeHost::new();
    let ws = workspace();
    fake.set_agents(&ws, Vec::new());

    let _guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_race_b", &ws, &["heavy"])])
            .expect("write");
    let ws_hook = ws.clone();
    fake.on_before_audit(move |host| {
        host.set_audit_agents(
            &ws_hook,
            vec![labeled_agent(
                "launch_race_b",
                AgentStatus::Running,
                &["heavy"],
            )],
        );
    });

    let census = label_census_in(fake.as_ref(), None);
    assert_eq!(
        census.count("heavy"),
        1,
        "open row committing between room read and audit read must count once"
    );
    assert_eq!(fake.audit_reads.load(Ordering::SeqCst), 1);

    let fake_excl = FakeHost::new();
    fake_excl.set_agents(&ws, Vec::new());
    let _guard_excl = write_launch_reservations_in(
        &fake_excl.host(),
        &[seat("launch_race_b_excl", &ws, &["heavy"])],
    )
    .expect("write");
    let ws_excl = ws.clone();
    fake_excl.on_before_audit(move |host| {
        host.set_audit_agents(
            &ws_excl,
            vec![labeled_agent(
                "launch_race_b_excl",
                AgentStatus::Running,
                &["heavy"],
            )],
        );
    });

    let census_excl = label_census_in(
        fake_excl.as_ref(),
        Some(&AgentSessionId::from("launch_race_b_excl")),
    );
    assert_eq!(
        census_excl.count("heavy"),
        0,
        "excluded open audit row must not count"
    );
    assert_eq!(fake_excl.audit_reads.load(Ordering::SeqCst), 1);
}

#[test]
fn override_molt_replacement_hidden_from_snapshot_counts_once_before_release() {
    let fake = FakeHost::new();
    let ws = workspace();

    let mut source = labeled_agent("provider-src", AgentStatus::Running, &["old"]);
    source.launch_id = Some(AgentSessionId::from("launch_src"));

    let mut replacement = labeled_agent("launch_replacement", AgentStatus::Running, &["new"]);
    replacement.launch_id = Some(AgentSessionId::from("launch_src"));

    let _guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_replacement", &ws, &["new"])])
            .expect("write");
    fake.set_agents(&ws, vec![source.clone()]);
    fake.set_audit_agents(&ws, vec![source, replacement]);

    let census = label_census_in(fake.as_ref(), None);
    assert_eq!(census.count("old"), 1);
    assert_eq!(
        census.count("new"),
        1,
        "open override-molt replacement hidden by snapshot must count once while reservation lives"
    );
    assert_eq!(fake.audit_reads.load(Ordering::SeqCst), 1);

    let excluded = label_census_in(fake.as_ref(), Some(&AgentSessionId::from("launch_src")));
    assert_eq!(excluded.count("old"), 0);
    assert_eq!(excluded.count("new"), 0);
}

#[test]
fn reserve_under_lock_checks_limits_dead_owners_live_reservations_and_exclusion() {
    let fake = FakeHost::new();
    let ws = workspace();

    let mut existing = labeled_agent("provider-src", AgentStatus::Running, &["heavy"]);
    existing.launch_id = Some(AgentSessionId::from("launch_src"));
    fake.set_agents(&ws, vec![existing]);

    let limits = vec![
        LabelLimit {
            key: "heavy".to_owned(),
            max: 2,
            per: None,
        },
        LabelLimit {
            key: "heavy".to_owned(),
            max: 1,
            per: None,
        },
    ];
    let over = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_over", &ws, &["heavy"])],
        &limits,
        None,
    )
    .expect("over-limit is an outcome, not an error");
    assert!(
        matches!(
            over,
            ReserveOutcome::OverLimit {
                ref key,
                max: 1,
                per: None,
                count: 1,
            } if key == "heavy"
        ),
        "tightest max=1 with 1 live row must return OverLimit: {over:?}"
    );
    assert!(
        reservation_json_paths(&fake.launch_reservations_dir())
            .expect("list")
            .is_empty(),
        "over-limit must write no reservation file"
    );

    let excluded_ok = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_molt_repl", &ws, &["heavy"])],
        &limits,
        Some(&AgentSessionId::from("launch_src")),
    )
    .expect("override molt excluding source row must be admitted");
    let ReserveOutcome::Reserved(molt_guard) = excluded_ok else {
        panic!("expected Reserved when source row is excluded, got {excluded_ok:?}");
    };
    molt_guard.commit().expect("commit");

    fake.set_agents(&ws, Vec::new());
    fake.become_owner(9001);
    let dead_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_dead_owner", &ws, &["heavy"])])
            .expect("seed dead reservation");
    fake.kill(9001);

    fake.become_owner(9002);
    let after_dead = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_live_winner", &ws, &["heavy"])],
        &[LabelLimit {
            key: "heavy".to_owned(),
            max: 1,
            per: None,
        }],
        None,
    )
    .expect("dead owner reservation must not hold limit");
    let ReserveOutcome::Reserved(winner_guard) = after_dead else {
        panic!("expected Reserved once dead owner is swept, got {after_dead:?}");
    };
    assert_eq!(
        reservation_json_paths(&fake.launch_reservations_dir()).expect("list"),
        vec![
            fake.launch_reservations_dir()
                .join("launch_live_winner.json")
        ]
    );

    fake.become_owner(9003);
    let blocked = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_challenger", &ws, &["heavy"])],
        &[LabelLimit {
            key: "heavy".to_owned(),
            max: 1,
            per: None,
        }],
        None,
    )
    .expect("live owner reservation must hold limit");
    assert!(
        matches!(
            blocked,
            ReserveOutcome::OverLimit {
                ref key,
                max: 1,
                per: None,
                count: 1,
            } if key == "heavy"
        ),
        "live owner reservation must block challenger: {blocked:?}"
    );
    assert_eq!(
        reservation_json_paths(&fake.launch_reservations_dir()).expect("list"),
        vec![
            fake.launch_reservations_dir()
                .join("launch_live_winner.json")
        ],
        "challenger must not write a reservation file"
    );
    winner_guard.commit().expect("commit");
    drop(dead_guard);
}

#[test]
fn reserve_under_lock_checks_windowed_starts_coexists_with_concurrent_and_keeps_past_starts_on_exclude()
 {
    let fake = FakeHost::new();
    let ws = workspace();
    let hour = std::time::Duration::from_secs(3_600);
    let day = std::time::Duration::from_secs(86_400);
    fake.set_now_ms(10 * 86_400_000);

    let seed_guard =
        write_launch_reservations_in(&fake.host(), &[seat("launch_src", &ws, &["heavy"])])
            .expect("seed start");
    seed_guard.commit().expect("commit seed start");

    let mut live = labeled_agent("provider-src", AgentStatus::Running, &["heavy"]);
    live.launch_id = Some(AgentSessionId::from("launch_src"));
    fake.set_agents(&ws, vec![live]);

    let excluded_window_over = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_molt_repl", &ws, &["heavy"])],
        &[
            LabelLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: None,
            },
            LabelLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: Some(hour),
            },
        ],
        Some(&AgentSessionId::from("launch_src")),
    )
    .expect("over-limit is an outcome, not an error");
    assert!(
        matches!(
            excluded_window_over,
            ReserveOutcome::OverLimit {
                ref key,
                max: 1,
                per: Some(window),
                count: 1,
            } if key == "heavy" && window == hour
        ),
        "exclude_launch must exempt concurrent census only, not past starts in windows: {excluded_window_over:?}"
    );
    assert!(
        reservation_json_paths(&fake.launch_reservations_dir())
            .expect("list")
            .is_empty(),
        "windowed over-limit must write no reservation file"
    );

    fake.set_now_ms(10 * 86_400_000 + 3_600_000);
    let day_still_blocked = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_after_hour", &ws, &["heavy"])],
        &[
            LabelLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: Some(hour),
            },
            LabelLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: Some(day),
            },
        ],
        None,
    )
    .expect("over-limit on day window");
    assert!(
        matches!(
            day_still_blocked,
            ReserveOutcome::OverLimit {
                ref key,
                max: 1,
                per: Some(window),
                count: 1,
            } if key == "heavy" && window == day
        ),
        "expired 1h window must pass while 1d window still blocks: {day_still_blocked:?}"
    );

    let admitted_after_hour = reserve_launch_seats_in(
        &fake.host(),
        &[seat("launch_after_hour_ok", &ws, &["heavy"])],
        &[
            LabelLimit {
                key: "heavy".to_owned(),
                max: 1,
                per: Some(hour),
            },
            LabelLimit {
                key: "heavy".to_owned(),
                max: 2,
                per: Some(day),
            },
        ],
        None,
    )
    .expect("must admit once 1h window rolls over and 1d allows 2");
    let ReserveOutcome::Reserved(guard) = admitted_after_hour else {
        panic!("expected Reserved, got {admitted_after_hour:?}");
    };
    guard.commit().expect("commit");
}
