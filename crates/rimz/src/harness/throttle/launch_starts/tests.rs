use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::disk::atomic::testkit::fsync_count;
use crate::disk::lock::WorkspaceLock;
use crate::harness::throttle::launch_reservations::{
    LaunchReservationSeat, ReserveOutcome, reserve_launch_seats_in,
};
use crate::harness::throttle::tests::{FakeHost, workspace};
use crate::harness::throttle::{Host, LaunchReservationGuard, duration_ms};
use crate::ids::AgentSessionId;

const DAY_MS: u64 = 86_400_000;
const HOUR_MS: u64 = 3_600_000;
const RETENTION_MS: u64 = 30 * DAY_MS;

fn reserve(fake: &std::sync::Arc<FakeHost>, seats: &[(&str, &[&str])]) -> LaunchReservationGuard {
    let ws = workspace();
    let req: Vec<LaunchReservationSeat> = seats
        .iter()
        .map(|(id, labels)| LaunchReservationSeat {
            seat_id: AgentSessionId::from(*id),
            workspace_id: ws.clone(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        })
        .collect();
    match reserve_launch_seats_in(&fake.host(), &req, &[], None).expect("reserve seats") {
        ReserveOutcome::Reserved(guard) => guard,
        ReserveOutcome::OverLimit {
            key,
            max,
            per: _,
            count,
        } => {
            panic!("unexpected over-limit: {key} ({count}/{max})")
        }
    }
}

fn start_line(seat_id: &str, started_ms: u64, labels: &[&str]) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "version": 1,
            "seat_id": seat_id,
            "started_ms": started_ms,
            "labels": labels,
        })
    )
}

#[test]
fn commit_appends_durably_with_private_modes_and_is_idempotent_while_drop_skips() {
    let fake = FakeHost::new();
    let starts_path = fake.launch_starts_path();
    let starts_dir = starts_path.parent().expect("starts dir");
    fake.set_now_ms(10_000);

    let empty = reserve(&fake, &[("unlabeled", &[])]);
    empty.commit().expect("empty commit");
    assert!(!starts_dir.exists(), "unlabeled commit must create nothing");

    let dropped = reserve(&fake, &[("dropped-seat", &["gpu"])]);
    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 10_000),
        1,
        "live reservation counts before commit"
    );
    drop(dropped);
    assert!(
        !starts_dir.exists(),
        "dropping an uncommitted guard must not create launch-starts"
    );
    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 10_000),
        0,
        "dropped guard leaves no start"
    );
    assert!(
        !starts_dir.exists(),
        "reading a missing start record must create nothing"
    );

    let guard = reserve(
        &fake,
        &[("seat-1", &["gpu", "fast", "gpu"]), ("seat-2", &["gpu"])],
    );
    fake.set_now_ms(20_000);
    let clone = guard.clone();
    drop(guard);
    assert!(
        !starts_path.exists(),
        "dropping non-last clone must not commit or unlink"
    );

    let before_fsync = fsync_count();
    clone.commit().expect("commit batch");
    let after_fsync = fsync_count();
    assert!(
        after_fsync > before_fsync,
        "commit must issue fsync barriers (before={before_fsync}, after={after_fsync})"
    );
    assert!(
        !fake.launch_reservations_dir().join("seat-1.json").exists()
            && !fake.launch_reservations_dir().join("seat-2.json").exists(),
        "commit must unlink reservation files after durable append"
    );
    assert_eq!(
        std::fs::metadata(starts_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&starts_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let raw_after_first = std::fs::read(&starts_path).expect("read starts");
    clone.commit().expect("second commit is a no-op");
    assert_eq!(
        std::fs::read(&starts_path).expect("read starts again"),
        raw_after_first,
        "repeated commit must not append duplicate lines"
    );

    let lines: Vec<serde_json::Value> = std::str::from_utf8(&raw_after_first)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        vec![
            serde_json::json!({
                "version": 1,
                "seat_id": "seat-1",
                "started_ms": 20_000,
                "labels": ["fast", "gpu"],
            }),
            serde_json::json!({
                "version": 1,
                "seat_id": "seat-2",
                "started_ms": 20_000,
                "labels": ["gpu"],
            }),
        ]
    );

    let snapshot = launch_starts_in(fake.as_ref());
    assert_eq!(
        (
            snapshot.count("gpu", Duration::from_secs(60), 20_000),
            snapshot.count("fast", Duration::from_secs(60), 20_000),
            snapshot.count("missing", Duration::from_secs(60), 20_000),
        ),
        (2, 1, 0)
    );
}

#[test]
fn crash_windows_torn_tail_and_failed_append_preserve_invariants() {
    let fake = FakeHost::new();
    let starts_path = fake.launch_starts_path();
    std::fs::create_dir_all(starts_path.parent().unwrap()).unwrap();
    let seeded = format!(
        "{}not-json\n{{\"version\":0,\"seat_id\":\"v0\",\"started_ms\":1000,\"labels\":[\"gpu\"]}}\n{{\"version\":2,\"seat_id\":\"v2\",\"started_ms\":1000,\"labels\":[\"gpu\"],\"extra\":true}}\n{{\"version\":1,\"seat_id\":\"torn\"",
        start_line("before-torn", 1_000, &["gpu"]),
    );
    std::fs::write(&starts_path, seeded.as_bytes()).unwrap();

    fake.set_now_ms(2_000);
    let guard = reserve(&fake, &[("after-torn", &["gpu"])]);
    guard.commit().expect("append after torn tail");
    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 2_000),
        2,
        "torn tail must be fenced without losing prior or new records"
    );

    let unterminated = format!(
        "{}{{\"version\":1,\"seat_id\":\"no-newline\",\"started_ms\":2500,\"labels\":[\"gpu\"]}}",
        std::fs::read_to_string(&starts_path).unwrap()
    );
    std::fs::write(&starts_path, unterminated.as_bytes()).unwrap();
    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 2_500),
        2,
        "unterminated trailing record must be skipped"
    );

    let crash_after_append = FakeHost::new();
    crash_after_append.become_owner(41);
    crash_after_append.set_now_ms(5_000);
    let held_after_append = reserve(&crash_after_append, &[("crashed-after-append", &["gpu"])]);
    let crash_starts = crash_after_append.launch_starts_path();
    std::fs::create_dir_all(crash_starts.parent().unwrap()).unwrap();
    std::fs::write(
        &crash_starts,
        format!(
            "{}{}",
            start_line("crashed-after-append", 5_000, &["gpu"]),
            start_line("crashed-after-append", 5_001, &["gpu"]),
        ),
    )
    .unwrap();
    let live_count =
        launch_starts_in(crash_after_append.as_ref()).count("gpu", Duration::from_secs(60), 5_500);
    crash_after_append.kill(41);
    let dead_count =
        launch_starts_in(crash_after_append.as_ref()).count("gpu", Duration::from_secs(60), 5_500);
    assert_eq!(
        (live_count, dead_count),
        (1, 1),
        "crash after append before unlink must count once while owner is live or dead"
    );
    drop(held_after_append);

    let crash_before_append = FakeHost::new();
    crash_before_append.become_owner(42);
    crash_before_append.set_now_ms(5_000);
    let held_before_append = reserve(&crash_before_append, &[("crashed-before-append", &["gpu"])]);
    let before_kill = launch_starts_in(crash_before_append.as_ref()).count(
        "gpu",
        Duration::from_secs(1),
        999_999_999,
    );
    crash_before_append.kill(42);
    let after_kill =
        launch_starts_in(crash_before_append.as_ref()).count("gpu", Duration::from_secs(60), 5_000);
    assert_eq!(
        (before_kill, after_kill),
        (1, 0),
        "live reservation counts at any age; crash before append leaves no start once dead"
    );
    drop(held_before_append);

    for (case, setup_blocker) in [
        (
            "starts_file_is_dir",
            Box::new(|host: &FakeHost| {
                let p = host.launch_starts_path();
                std::fs::create_dir_all(&p).unwrap();
                p
            }) as Box<dyn Fn(&FakeHost) -> std::path::PathBuf>,
        ),
        (
            "starts_dir_is_file",
            Box::new(|host: &FakeHost| {
                let dir = host.launch_starts_path().parent().unwrap().to_path_buf();
                std::fs::write(&dir, b"not-a-dir").unwrap();
                dir
            }),
        ),
        (
            "starts_lock_is_dir",
            Box::new(|host: &FakeHost| {
                let lock = host.launch_starts_lock();
                std::fs::create_dir_all(&lock).unwrap();
                lock
            }),
        ),
    ] {
        let host = FakeHost::new();
        let blocked_path = setup_blocker(&host);
        let guard = reserve(&host, &[("fail-seat", &["gpu"])]);
        let res_path = host.launch_reservations_dir().join("fail-seat.json");
        let err = guard
            .commit()
            .expect_err(&format!("{case}: commit must fail"));
        let msg = err.to_string();
        assert!(
            msg.contains(&blocked_path.display().to_string()),
            "{case}: error must name {}, got: {msg}",
            blocked_path.display()
        );
        assert!(
            res_path.is_file(),
            "{case}: failed commit must not unlink reservation while guard stays alive"
        );
        drop(guard);
        assert!(
            !res_path.exists(),
            "{case}: dropping guard after failed commit must unlink reservation"
        );
    }
}

#[test]
fn handoff_race_between_reservation_and_start_reads_counts_once() {
    let between = FakeHost::new();
    between.become_owner(71);
    between.set_now_ms(10_000);
    let guard = reserve(&between, &[("race-between", &["heavy"])]);
    let guard_hook = guard.clone();
    between.on_starts_path(move |host| {
        guard_hook.commit().expect("commit mid-read");
        host.kill(71);
    });
    assert_eq!(
        launch_starts_in(between.as_ref()).count("heavy", Duration::from_secs(60), 10_000),
        1,
        "commit landing between reservation and start reads must count once"
    );
    drop(guard);

    let before = FakeHost::new();
    before.set_now_ms(10_000);
    let guard_before = reserve(&before, &[("race-before", &["heavy"])]);
    let guard_before_hook = guard_before.clone();
    before.on_reservations_dir(move |_| {
        guard_before_hook.commit().expect("commit before res read");
    });
    assert_eq!(
        launch_starts_in(before.as_ref()).count("heavy", Duration::from_secs(60), 10_000),
        1,
        "commit landing before reservation read must count once"
    );
    drop(guard_before);
}

#[test]
fn writers_serialize_on_starts_lock_while_readers_never_block() {
    let fake = FakeHost::new();
    let lock_path = fake.launch_starts_lock();
    let held = WorkspaceLock::acquire(&lock_path).expect("hold starts lock");
    let guard = reserve(&fake, &[("queued-writer", &["gpu"])]);

    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 1_000_000),
        1,
        "reader must not block on held starts.lock"
    );

    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        guard.commit().expect("commit once lock released");
        done_tx.send(()).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "writer must wait while starts.lock is held"
    );
    drop(held);
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer must finish after starts.lock drops");
    writer.join().unwrap();
}

#[test]
fn window_boundary_and_compaction_retention_and_hysteresis() {
    assert_eq!(duration_ms(LAUNCH_START_RETENTION), RETENTION_MS);

    let fake = FakeHost::new();
    let starts_path = fake.launch_starts_path();
    let lock_path = fake.launch_starts_lock();
    let base_now = 10 * RETENTION_MS;
    std::fs::create_dir_all(starts_path.parent().unwrap()).unwrap();

    let boundary_payload = format!(
        "{}{}{}{}",
        start_line("exact-expired", base_now - 60_000, &["w"]),
        start_line("one-ms-inside", base_now - 60_000 + 1, &["w"]),
        start_line("future-skew", base_now + 5_000, &["w"]),
        start_line("other-label", base_now - 1_000, &["other"]),
    );
    std::fs::write(&starts_path, boundary_payload.as_bytes()).unwrap();
    let snap = launch_starts_in(fake.as_ref());
    assert_eq!(
        (
            snap.count("w", Duration::from_secs(60), base_now),
            snap.count("w", Duration::from_secs(61), base_now),
        ),
        (2, 3),
        "window inclusion must use strict started_ms + per > now"
    );

    let small_host = FakeHost::new();
    let small_path = small_host.launch_starts_path();
    std::fs::create_dir_all(small_path.parent().unwrap()).unwrap();
    let ancient = start_line("ancient", base_now - RETENTION_MS - 2 * HOUR_MS, &["c"]);
    std::fs::write(&small_path, ancient.as_bytes()).unwrap();
    let _hold_small_ino = std::fs::File::open(&small_path).unwrap();
    let small_ino = std::fs::metadata(&small_path).unwrap().ino();
    small_host.set_now_ms(base_now);
    reserve(&small_host, &[("fresh", &["c"])])
        .commit()
        .expect("append below floor");
    assert_eq!(
        std::fs::metadata(&small_path).unwrap().ino(),
        small_ino,
        "below size floor must not compact"
    );

    let slack_host = FakeHost::new();
    let slack_path = slack_host.launch_starts_path();
    std::fs::create_dir_all(slack_path.parent().unwrap()).unwrap();
    let mut slack_buf = String::new();
    let pad = "p".repeat(120);
    let inside_slack_ts = base_now - RETENTION_MS - HOUR_MS + 1;
    let mut idx = 0usize;
    while slack_buf.len() <= 520 * 1024 {
        slack_buf.push_str(&start_line(
            &format!("s-{idx}-{pad}"),
            inside_slack_ts,
            &["c"],
        ));
        idx += 1;
    }
    std::fs::write(&slack_path, slack_buf.as_bytes()).unwrap();
    let _hold_slack_ino = std::fs::File::open(&slack_path).unwrap();
    let slack_ino = std::fs::metadata(&slack_path).unwrap().ino();
    slack_host.set_now_ms(base_now);
    reserve(&slack_host, &[("fresh-slack", &["c"])])
        .commit()
        .expect("append inside slack");
    assert_eq!(
        std::fs::metadata(&slack_path).unwrap().ino(),
        slack_ino,
        "oldest record inside retention + slack must not compact"
    );

    let compact_host = FakeHost::new();
    let compact_path = compact_host.launch_starts_path();
    let compact_lock = compact_host.launch_starts_lock();
    std::fs::create_dir_all(compact_path.parent().unwrap()).unwrap();
    let mut buf = String::new();
    let past_slack_ts = base_now - RETENTION_MS - HOUR_MS;
    buf.push_str(&start_line("oldest-past-slack", past_slack_ts, &["c"]));
    buf.push_str(&start_line(
        "expired-exact-30d",
        base_now - RETENTION_MS,
        &["c"],
    ));
    buf.push_str(&start_line(
        "expired-in-slack",
        base_now - RETENTION_MS - 1_000,
        &["c"],
    ));
    buf.push_str("corrupt-line\n");
    let newer_version_line =
        r#"{"version":2,"seat_id":"future-schema","started_ms":1,"extra":true}"#;
    buf.push_str(newer_version_line);
    buf.push('\n');
    let kept_edge_ts = base_now - RETENTION_MS + 1;
    buf.push_str(&start_line("kept-edge", kept_edge_ts, &["edge"]));
    let mut kept_pad_count = 0usize;
    let recent_ts = base_now - 1_000;
    while buf.len() <= 540 * 1024 {
        buf.push_str(&start_line(
            &format!("k-{kept_pad_count}-{pad}"),
            recent_ts,
            &["bulk"],
        ));
        kept_pad_count += 1;
    }
    std::fs::write(&compact_path, buf.as_bytes()).unwrap();
    let _hold_pre_ino = std::fs::File::open(&compact_path).unwrap();
    let pre_ino = std::fs::metadata(&compact_path).unwrap().ino();
    let pre_len = std::fs::metadata(&compact_path).unwrap().len();

    assert_eq!(
        launch_starts_in(compact_host.as_ref()).count("edge", LAUNCH_START_RETENTION, base_now),
        1
    );
    assert_eq!(
        (
            std::fs::metadata(&compact_path).unwrap().ino(),
            std::fs::metadata(&compact_path).unwrap().len(),
            compact_lock.exists(),
        ),
        (pre_ino, pre_len, false),
        "read path must never compact or create starts.lock"
    );

    compact_host.set_now_ms(base_now);
    reserve(&compact_host, &[("trigger-compact", &["c"])])
        .commit()
        .expect("append triggers compaction");
    let post_ino = std::fs::metadata(&compact_path).unwrap().ino();
    assert_ne!(post_ino, pre_ino, "compaction must atomically replace file");
    let post_text = std::fs::read_to_string(&compact_path).unwrap();
    assert!(!post_text.contains("oldest-past-slack"));
    assert!(!post_text.contains("expired-exact-30d"));
    assert!(!post_text.contains("expired-in-slack"));
    assert!(!post_text.contains("corrupt-line"));
    assert!(post_text.contains(newer_version_line));
    assert!(post_text.contains("kept-edge"));
    assert!(post_text.contains("trigger-compact"));
    let post_snap = launch_starts_in(compact_host.as_ref());
    assert_eq!(
        (
            post_snap.count("edge", LAUNCH_START_RETENTION, base_now),
            post_snap.count("c", LAUNCH_START_RETENTION, base_now),
            post_snap.count("bulk", LAUNCH_START_RETENTION, base_now),
        ),
        (1, 1, kept_pad_count),
        "records younger than 30d must survive compaction"
    );

    let _hold_post_ino = std::fs::File::open(&compact_path).unwrap();
    compact_host.set_now_ms(base_now + HOUR_MS - 1);
    reserve(&compact_host, &[("no-repeat-compact", &["c"])])
        .commit()
        .expect("subsequent append inside slack must not re-compact");
    assert_eq!(
        std::fs::metadata(&compact_path).unwrap().ino(),
        post_ino,
        "dense file must not rewrite again until oldest survivor passes retention + slack"
    );
    assert!(!lock_path.exists());
}

#[test]
fn lingering_reservation_for_started_seat_expires_with_window_while_unstarted_counts_at_any_age() {
    let fake = FakeHost::new();
    let starts_path = fake.launch_starts_path();
    fake.set_now_ms(10_000);

    let started_guard = reserve(&fake, &[("started-seat", &["gpu"])]);
    let unstarted_guard = reserve(&fake, &[("unstarted-seat", &["pending-only"])]);
    std::fs::create_dir_all(starts_path.parent().unwrap()).unwrap();
    std::fs::write(&starts_path, start_line("started-seat", 10_000, &["gpu"])).unwrap();

    let snap = launch_starts_in(fake.as_ref());
    let window = Duration::from_secs(60);
    let observed = vec![
        (
            "in_window_dedup",
            snap.count("gpu", window, 10_000 + 59_999),
        ),
        (
            "exact_window_expiry",
            snap.count("gpu", window, 10_000 + 60_000),
        ),
        (
            "past_window_expiry",
            snap.count("gpu", window, 10_000 + 120_000),
        ),
        (
            "unstarted_any_age",
            snap.count("pending-only", Duration::from_secs(1), 999_999_999),
        ),
    ];
    assert_eq!(
        observed,
        vec![
            ("in_window_dedup", 1),
            ("exact_window_expiry", 0),
            ("past_window_expiry", 0),
            ("unstarted_any_age", 1),
        ],
        "a lingering reservation whose seat already started must expire with its start window while an unstarted reservation still counts at any age"
    );

    drop(started_guard);
    drop(unstarted_guard);
}

#[test]
fn append_to_existing_starts_file_issues_data_sync_barrier() {
    let fake = FakeHost::new();
    let starts_path = fake.launch_starts_path();
    fake.set_now_ms(10_000);

    reserve(&fake, &[("seat-first", &["gpu"])])
        .commit()
        .expect("creating commit");
    let _hold_ino = std::fs::File::open(&starts_path).unwrap();
    let ino_before = std::fs::metadata(&starts_path).unwrap().ino();

    fake.set_now_ms(20_000);
    let second = reserve(&fake, &[("seat-second", &["gpu"])]);
    let before = fsync_count();
    second.commit().expect("existing-file commit");
    let after = fsync_count();

    assert_eq!(
        after - before,
        1,
        "appending to an existing start record below compaction floor must issue one data sync (before={before}, after={after})"
    );
    assert_eq!(
        std::fs::metadata(&starts_path).unwrap().ino(),
        ino_before,
        "below compaction floor commit must append in place without compacting"
    );
    assert_eq!(
        launch_starts_in(fake.as_ref()).count("gpu", Duration::from_secs(60), 20_000),
        2
    );
}
