use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;
use crate::ids::{FireId, TaskId};

thread_local! {
    /// How many times this thread's [`read_room`] calls listed the room's workflow runs.
    pub(super) static RUN_LISTINGS: Cell<usize> = const { Cell::new(0) };
    static TASK_IDS: std::cell::RefCell<BTreeMap<String, TaskId>> = const {
        std::cell::RefCell::new(BTreeMap::new())
    };
}

/// This test's id for task `name`: one per name, fresh per test, so tests in other processes
/// that share the unit-test home never bind the same record.
fn id_of(name: &str) -> TaskId {
    TASK_IDS.with(|ids| {
        ids.borrow_mut()
            .entry(name.to_owned())
            .or_insert_with(TaskId::new)
            .clone()
    })
}

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.insert(path.clone(), None);
                pending.push(path);
            } else {
                files.insert(path.clone(), Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    files
}

/// A booking waiting on `pr[feature]` and `pr[other]`, its room's forge cache holding an
/// open pull request for `feature` and nothing for `other`.
#[test]
fn read_room_reads_a_seeded_room_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let home = dir.path().join("home");
    let state = StatePaths::for_project_root_under(&root, &home).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, &dir.path().join("run"));
    let name = "attention-reader-booking";
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        when: Some(vec!["pr[feature]=merged && pr[other]=merged".to_owned()]),
        root: root.clone(),
        ..TaskEntry::default()
    };
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::workspace::record::write(
        &state,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    super::super::instances::insert(&state, name, &entry).unwrap();
    let cache = runtime.pr_state_path();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let scope = root.to_string_lossy();
    std::fs::write(
        &cache,
        serde_json::to_vec(&serde_json::json!({
            "branch_ci": {},
            "path_repos": {scope.as_ref(): "repo"},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": 1_000}},
            "branches": {"repo": {"feature": {"pr": {"state": "open", "number": 1640}}}},
        }))
        .unwrap(),
    )
    .unwrap();
    let before = tree(dir.path());
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = BTreeMap::new();
    let read = |open| {
        read_room(
            &root,
            &state,
            &runtime,
            ReadContext {
                open,
                stats: &stats,
                now: &now,
            },
        )
        .remove(name)
        .expect("the room's task")
    };

    let open = read(true);
    let closed = read(false);

    assert_eq!(
        open.unmet,
        ["pr[feature]", "pr[other]"],
        "every unmet term, each once, in the condition's order"
    );
    assert_eq!(open.launch, None, "an unfired task has no launch");
    assert_eq!(
        (open.attention, open.fired, open.blocking),
        (
            None,
            false,
            Some(BlockingTerm {
                key: "pr[feature]".to_owned(),
                reading: Some("open".to_owned()),
                pr: Some(1640),
                more: 1,
            })
        ),
        "an unread `pr[other]` raises no cause"
    );
    assert_eq!(
        (closed.attention, closed.blocking),
        (
            None,
            Some(BlockingTerm {
                key: "pr[feature]".to_owned(),
                reading: None,
                pr: None,
                more: 1,
            })
        ),
        "a closed room reads every forge key unread"
    );
    assert!(
        !read_room(
            &root,
            &state,
            &runtime,
            ReadContext {
                open: true,
                stats: &stats,
                now: &now,
            },
        )
        .contains_key("no-such-task")
    );
    assert_eq!(tree(dir.path()), before, "the reader wrote nothing");
}

#[test]
fn parked_replaces_only_a_lost_watcher() {
    assert_eq!(
        [
            None,
            Some(Attention::Lost),
            Some(Attention::Failing),
            Some(Attention::CheckoutGone),
        ]
        .map(parked_overrides),
        [true, true, false, false]
    );
}

/// A room at `dir/project` holding `entry` as task `name`, its forge cache holding `branches`.
fn seeded_room(
    dir: &Path,
    name: &str,
    entry: impl FnOnce(&Path) -> TaskEntry,
    branches: serde_json::Value,
) -> (PathBuf, StatePaths, RuntimePaths) {
    let root = dir.join("project");
    std::fs::create_dir(&root).unwrap();
    let state = StatePaths::for_project_root_under(&root, &dir.join("home")).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, &dir.join("run"));
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::workspace::record::write(
        &state,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    super::super::instances::insert(&state, name, &entry(&root)).unwrap();
    let binding = super::super::task_record::Binding::for_task(
        name,
        super::super::catalog::TaskSource::Instance,
        &root,
    );
    super::super::task_record_store::mutate(|records| {
        records.tasks.insert(
            id_of(name),
            super::super::task_record::TaskRecord::new(binding),
        )
    })
    .unwrap();
    // The clock pass's first sight, before the forge probe, so the readings count.
    let stamps = runtime.lane_path("loop-fire.json");
    std::fs::create_dir_all(stamps.parent().unwrap()).unwrap();
    std::fs::write(
        &stamps,
        serde_json::to_vec(&serde_json::json!({name: Timestamp::UNIX_EPOCH})).unwrap(),
    )
    .unwrap();
    let cache = runtime.pr_state_path();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(
        &cache,
        serde_json::to_vec(&serde_json::json!({
            "branch_ci": {},
            "path_repos": {root.to_string_lossy().as_ref(): "repo"},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": 1_000}},
            "branches": {"repo": branches},
        }))
        .unwrap(),
    )
    .unwrap();
    (root, state, runtime)
}

fn read_seeded(room: &(PathBuf, StatePaths, RuntimePaths), name: &str, open: bool) -> TaskReading {
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    read_room(
        &room.0,
        &room.1,
        &room.2,
        ReadContext {
            open,
            stats: &BTreeMap::new(),
            now: &now,
        },
    )
    .remove(name)
    .expect("the room's task")
}

#[test]
fn read_room_lists_the_rooms_runs_once_for_all_its_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let room = seeded_room(
        dir.path(),
        "first-booking",
        booking("pr[x]=merged"),
        serde_json::json!({"x": pr("open")}),
    );
    for name in ["second-booking", "third-booking"] {
        super::super::instances::insert(&room.1, name, &booking("pr[x]=merged")(&room.0)).unwrap();
    }
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let before = RUN_LISTINGS.get();

    let read = read_room(
        &room.0,
        &room.1,
        &room.2,
        ReadContext {
            open: true,
            stats: &BTreeMap::new(),
            now: &now,
        },
    );

    assert_eq!(
        read.keys().map(String::as_str).collect::<Vec<_>>(),
        ["first-booking", "second-booking", "third-booking"]
    );
    assert_eq!(RUN_LISTINGS.get() - before, 1);
}

#[test]
fn a_blocking_term_counts_each_further_unmet_term() {
    let name = "repeated-term-booking";
    let dir = tempfile::tempdir().unwrap();
    let room = seeded_room(
        dir.path(),
        name,
        booking("pr[x]=merged && pr[x]=merged"),
        serde_json::json!({"x": pr("open")}),
    );
    let blocking = read_seeded(&room, name, true)
        .blocking
        .expect("a blocking term");
    assert_eq!((blocking.key.as_str(), blocking.more), ("pr[x]", 1));
}

fn booking(when: &str) -> impl FnOnce(&Path) -> TaskEntry {
    let when = when.to_owned();
    move |root| TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        when: Some(vec![when]),
        root: root.to_path_buf(),
        ..TaskEntry::default()
    }
}

fn pr(state: &str) -> serde_json::Value {
    serde_json::json!({"pr": {"state": state, "number": 1640}})
}

#[test]
fn a_closed_pull_request_needs_you_only_while_nothing_else_can_meet_the_condition() {
    let name = "closed-pr-booking";
    let cause = |when: &str, branches, open| {
        let dir = tempfile::tempdir().unwrap();
        let room = seeded_room(dir.path(), name, booking(when), branches);
        read_seeded(&room, name, open).attention
    };
    let closed = || serde_json::json!({"x": pr("closed"), "y": pr("open")});
    let expected = Some((
        Attention::PrClosed,
        "pr[x] closed without merging".to_owned(),
    ));
    assert_eq!(cause("pr[x]=merged", closed(), true), expected);
    assert_eq!(
        cause("pr[y]=merged && pr[x]=merged", closed(), true),
        expected
    );
    for (when, branches, open) in [
        ("pr[x]=merged", closed(), false),
        ("pr[x]=merged", serde_json::json!({"x": pr("open")}), true),
        ("pr[x]=merged", serde_json::json!({}), true),
        ("pr[x]=merged || pr[y]=merged", closed(), true),
        ("!(pr[x]=merged) && pr[y]=merged", closed(), true),
    ] {
        assert_eq!(cause(when, branches, open), None, "{when}, open={open}");
    }
    let dir = tempfile::tempdir().unwrap();
    let routine = seeded_room(
        dir.path(),
        name,
        |root| TaskEntry {
            repeat: true,
            ..booking("pr[x]=merged")(root)
        },
        closed(),
    );
    assert_eq!(
        read_seeded(&routine, name, true).attention,
        None,
        "a routine never raises it"
    );
}

#[test]
fn a_live_condition_with_no_supported_forge_needs_you_until_its_reading_returns() {
    let name = "no-forge-booking";
    let cause = |entry: Box<dyn FnOnce(&Path) -> TaskEntry>, repo: &str, detached, open| {
        let dir = tempfile::tempdir().unwrap();
        let room = seeded_room(dir.path(), name, entry, serde_json::json!({}));
        let root = room.0.to_string_lossy().into_owned();
        std::fs::write(
            room.2.pr_state_path(),
            serde_json::to_vec(&serde_json::json!({
                "branch_ci": {},
                "path_repos": {&root: repo},
                "repos": {"repo": {"ok": true, "refreshed_at_ms": 1_000}},
                "branches": {"repo": {"x": pr("open")}},
                "detached": if detached { vec![root.clone()] } else { Vec::new() },
            }))
            .unwrap(),
        )
        .unwrap();
        read_seeded(&room, name, open).attention
    };
    let expected = |key: &str| {
        Some((
            Attention::NoForge,
            format!("{key}: no supported forge for this checkout"),
        ))
    };
    assert_eq!(
        cause(Box::new(booking("pr=merged")), "<unsupported>", false, true),
        expected("pr")
    );
    assert_eq!(
        cause(
            Box::new(booking("pr[x]=merged || ci=passed")),
            "<unsupported>",
            false,
            true
        ),
        expected("pr[x]"),
        "any term that can never be read, inside a mixed expression too"
    );
    let routine = |root: &Path| TaskEntry {
        repeat: true,
        ..booking("ci=passed")(root)
    };
    assert_eq!(
        cause(Box::new(routine), "<unsupported>", false, true),
        expected("ci"),
        "a repeating task raises it too"
    );
    for (repo, detached, open, why) in [
        ("<unsupported>", false, false, "the room is closed"),
        (
            "<unsupported>",
            true,
            true,
            "a detached HEAD is not no forge",
        ),
        ("repo", false, true, "the reading came back"),
    ] {
        assert_eq!(
            cause(Box::new(booking("pr=merged")), repo, detached, open),
            None,
            "{why}"
        );
    }
}

#[test]
fn a_fired_booking_with_a_gone_checkout_is_finished() {
    let name = "gone-checkout-booking";
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("gone");
    let room = seeded_room(
        dir.path(),
        name,
        |root| TaskEntry {
            dir: Some(checkout.clone()),
            ..booking("pr[x]=merged")(root)
        },
        serde_json::json!({}),
    );
    let unfired = read_seeded(&room, name, true);
    assert_eq!(
        (unfired.attention, unfired.fired),
        (
            Some((Attention::CheckoutGone, "checkout gone is gone".to_owned())),
            false
        )
    );
    super::super::task_record_store::mutate(|records| {
        let task = id_of(name);
        let mark = FireMark::open(
            &task,
            crate::harness::schedule::task_record::ScopeKind::Worktree,
        );
        records.get_mut(&task).unwrap().marks.insert(checkout, mark);
    })
    .unwrap();
    let fired = read_seeded(&room, name, true);
    assert_eq!((fired.attention, fired.fired), (None, true));
}

type Room = (PathBuf, StatePaths, RuntimePaths);

/// A workflow run a fire of `task` started in `checkout` at `created_at`: live, or ended
/// when `state` is `failed`.
fn run_record(task: &str, checkout: &Path, state: &str, created_at: Timestamp) -> Record {
    let mut run = Record::sample(crate::ids::WorkflowRunId::new(), checkout)
        .task_started(task, FireId::new(&id_of(task)));
    run.created_at = created_at;
    if state == "failed" {
        run.ended = Some(crate::store::workflow_run::Ended {
            ending: crate::store::workflow_run::Ending::Canceled,
            at: created_at,
            open: Vec::new(),
        });
    }
    run
}

/// A run whose one step the room holds.
fn sleeping(run: Record) -> Record {
    let since = run.created_at;
    run.with_step(
        1,
        "recheck",
        Work::Held {
            since,
            hold: crate::store::workflow_run::Hold::Room {
                reason: "capacity".to_owned(),
                kind: Some(HoldKind::Capacity),
                key: None,
            },
        },
    )
}

fn seed_run(room: &Room, run: Record) {
    let paths = room.1.workflow_run(&run.id);
    std::fs::create_dir_all(&paths.home).unwrap();
    std::fs::write(&paths.record, serde_json::to_vec(&run).unwrap()).unwrap();
}

#[test]
fn a_run_in_progress_holds_back_only_the_failure_it_follows() {
    let name = "retried-check";
    let failed_at = Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let mut failed = super::super::run_log::LoopRunRecord::new(
        name,
        super::super::run_log::LoopRunResult::Failed,
        super::super::run_log::LoopRunMode::Manual,
        0,
    );
    failed.at = failed_at;
    let stats = BTreeMap::from([(
        name.to_owned(),
        LoopRunStats {
            runs: 1,
            last: Some(failed.clone()),
            last_kind: None,
            spend_today_usd: 0.0,
            acting: super::super::run_log::acting_run(&[failed]),
            heard: None,
            quiet: None,
        },
    )]);
    let cause = |seed: &dyn Fn(&Room)| {
        let dir = tempfile::tempdir().unwrap();
        let room = seeded_room(
            dir.path(),
            name,
            |root| TaskEntry {
                root: root.to_path_buf(),
                args: vec!["false".to_owned()],
                timeout: Some("1m".to_owned()),
                cron: Some("0 * * * *".to_owned()),
                max_strikes: Some(0),
                ..TaskEntry::default()
            },
            serde_json::json!({}),
        );
        seed(&room);
        let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
        read_room(
            &room.0,
            &room.1,
            &room.2,
            ReadContext {
                open: false,
                stats: &stats,
                now: &now,
            },
        )
        .remove(name)
        .expect("the room's task")
        .attention
        .map(|(cause, _)| cause)
    };
    let later = failed_at + jiff::SignedDuration::from_mins(1);
    let earlier = failed_at - jiff::SignedDuration::from_mins(1);
    assert_eq!(
        cause(&|room| seed_run(room, run_record(name, &room.0, "active", later))),
        None,
        "the retry is in progress"
    );
    assert_eq!(
        cause(&|room| seed_run(room, sleeping(run_record(name, &room.0, "active", later)))),
        None,
        "the retry waits inside its run"
    );
    for (case, seed) in [
        ("no run", Box::new(|_: &Room| {}) as Box<dyn Fn(&Room)>),
        (
            "the retry ended",
            Box::new(|room: &Room| seed_run(room, run_record(name, &room.0, "failed", later))),
        ),
        (
            "a sibling started before the failure",
            Box::new(|room: &Room| seed_run(room, run_record(name, &room.0, "active", earlier))),
        ),
        (
            "a run started at the failure's instant",
            Box::new(|room: &Room| seed_run(room, run_record(name, &room.0, "active", failed_at))),
        ),
        (
            "another task's run",
            Box::new(|room: &Room| {
                seed_run(room, run_record("other-task", &room.0, "active", later))
            }),
        ),
    ] {
        assert_eq!(cause(&*seed), Some(Attention::Failing), "{case}");
    }
}

#[test]
fn a_run_in_progress_is_the_lock_or_an_active_run_after_the_acting_result() {
    let root = Path::new("/repo");
    let acting_at = Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let after = |minutes| acting_at + jiff::SignedDuration::from_mins(minutes);
    let waiting = sleeping(run_record("task", root, "active", after(1)));
    let executing = [
        run_record("task", root, "active", after(3)),
        run_record("task", root, "active", after(2)),
    ];
    let read = |lock: Option<u32>, runs: &[Record], acting_at| {
        run_in_progress(lock, runs, Some(&id_of("task")), acting_at)
    };
    assert_eq!(
        read(None, std::slice::from_ref(&waiting), Some(acting_at)),
        Some(InProgress::Run {
            since: after(1),
            executing: false,
        }),
        "a run that only waits is in progress but not executing"
    );
    let runs = [&[waiting][..], &executing[..]].concat();
    assert_eq!(
        read(None, &runs, Some(acting_at)),
        Some(InProgress::Run {
            since: after(2),
            executing: true,
        }),
        "the earliest executing run outranks a waiting one"
    );
    assert_eq!(read(None, &runs, Some(after(3))), None);
    assert_eq!(
        read(Some(7), &[], Some(after(3))),
        Some(InProgress::Locked(7)),
        "the held run lock is a run in progress, with or without a run record"
    );
    assert_eq!(read(Some(7), &runs, None), Some(InProgress::Locked(7)));
    // With no acting result (a first fire), every live run of the task counts, and the
    // exclusions that need no cutoff still hold.
    let first = [
        run_record("task", root, "failed", after(-9)),
        run_record("other-task", root, "active", after(-9)),
        run_record("task", root, "active", after(-8)),
    ];
    assert_eq!(
        read(None, &first, None),
        Some(InProgress::Run {
            since: after(-8),
            executing: true,
        }),
        "a first fire's run reads in progress"
    );
    assert_eq!(read(None, &first[..2], None), None, "ended, foreign");
    assert!(InProgress::<u32>::Locked(7).executing());
    assert!(
        !InProgress::<u32>::Run {
            since: acting_at,
            executing: false
        }
        .executing()
    );
}

#[test]
fn read_room_suppresses_lost_attention_when_shell_verdict_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let name = "shell-recorded-verdict";
    let armed_at = Timestamp::now() - jiff::SignedDuration::from_mins(2);
    let entry = |root: &Path| TaskEntry {
        root: root.to_path_buf(),
        watch: Some(crate::config::WatchSpec::Command("exit 3".to_owned())),
        wait: Some(crate::config::TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let room = seeded_room(dir.path(), name, entry, serde_json::json!({}));
    assert_eq!(
        read_seeded(&room, name, true).attention,
        Some((
            Attention::Lost,
            "watcher gone · will not wake @coder".to_owned()
        )),
        "a missing watcher past grace without verdict.json needs attention"
    );

    let stored = entry(&room.0);
    let output = signal::wait_output_path(&room.1, name, &stored);
    for verdict in [
        crate::harness::signal::WatchVerdict::Exited {
            code: Some(3),
            elapsed_ms: 450,
        },
        crate::harness::signal::WatchVerdict::TimedOut { elapsed_ms: 2_000 },
    ] {
        signal::publish_wait_verdict(&output, armed_at, &verdict).unwrap();
        let before = tree(dir.path());
        assert_eq!(
            read_seeded(&room, name, true).attention,
            None,
            "recorded terminal verdict suppresses Attention::Lost: {verdict:?}"
        );
        assert_eq!(tree(dir.path()), before, "read_room writes nothing");
    }

    // Sidecars from an earlier arming, non-shell-terminal variants, or corrupt JSON keep Lost.
    signal::publish_wait_verdict(
        &output,
        armed_at - jiff::SignedDuration::from_secs(5),
        &crate::harness::signal::WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 50,
        },
    )
    .unwrap();
    assert_eq!(
        read_seeded(&room, name, true)
            .attention
            .map(|(cause, _)| cause),
        Some(Attention::Lost),
        "mismatched armed_at sidecar preserves Attention::Lost"
    );

    for non_terminal in [
        crate::harness::signal::WatchVerdict::Running { elapsed_ms: 100 },
        crate::harness::signal::WatchVerdict::Lost {
            detail: "gone".to_owned(),
            elapsed_ms: 100,
        },
    ] {
        signal::publish_wait_verdict(&output, armed_at, &non_terminal).unwrap();
        assert_eq!(
            read_seeded(&room, name, true)
                .attention
                .map(|(cause, _)| cause),
            Some(Attention::Lost),
            "non-shell-terminal sidecar preserves Attention::Lost"
        );
    }

    std::fs::write(signal::wait_verdict_path(&output), b"{bad json").unwrap();
    assert_eq!(
        read_seeded(&room, name, true)
            .attention
            .map(|(cause, _)| cause),
        Some(Attention::Lost),
        "corrupt sidecar preserves Attention::Lost"
    );
}

#[test]
fn room_reader_evaluate_yields_timing_resets_lock_holder_and_watcher_fields() {
    let dir = tempfile::tempdir().unwrap();
    let name = "window-and-lock-task";
    let reset_at: Timestamp = "2099-06-15T12:00:00Z".parse().unwrap();
    let entry = |root: &Path| TaskEntry {
        root: root.to_path_buf(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["window.5h.left>=40".to_owned()]),
        provider: Some(crate::ids::AgentKind::new_unchecked("claude")),
        repeat: true,
        ..TaskEntry::default()
    };
    let room = seeded_room(dir.path(), name, entry, serde_json::json!({}));
    super::super::task_record_store::mutate(|records| {
        records.get_mut(&id_of(name)).unwrap().strikes = 2;
    })
    .unwrap();
    // Seed a spent 5h window resetting at `reset_at` in the room's runtime cache.
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let key = crate::ids::LoginKey::default_for(claude);
    let cache_path = crate::agents::account::RateLimitsCache::shared_path(&room.2);
    std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &cache_path,
        &crate::agents::account::RateLimitsCache {
            entries: [(
                key.into(),
                crate::agents::account::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![crate::agents::RateLimitWindow {
                            duration_mins: Some(300),
                            used_percentage: Some(92),
                            observed_at: Some(Timestamp::now()),
                            resets_at: Some(reset_at),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    )
    .unwrap();

    let records = task_record::load().unwrap();
    let catalog = TaskCatalog::load_room_lenient(&room.0, &room.1);
    let task = &catalog.visible()[name];
    let now = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let failed_at = now.timestamp() - jiff::SignedDuration::from_mins(2);
    let mut failed = super::super::run_log::LoopRunRecord::new(
        name,
        super::super::run_log::LoopRunResult::Failed,
        super::super::run_log::LoopRunMode::Manual,
        0,
    );
    failed.at = failed_at;
    let stats = LoopRunStats {
        runs: 1,
        last: Some(failed.clone()),
        last_kind: None,
        spend_today_usd: 0.0,
        acting: super::super::run_log::acting_run(&[failed]),
        heard: None,
        quiet: None,
    };

    let reader = RoomReader::new(&room.0, Some(&room.1), Some(&room.2), &records, true, &now);
    let held = reader.evaluate(
        name,
        task,
        TaskInput {
            stats: Some(&stats),
            lock: Some("holder-token"),
        },
    );
    assert_eq!(held.id.as_ref(), Some(&id_of(name)));
    assert_eq!(held.run_dir, room.0);
    assert_eq!(held.strikes, 2);
    assert_eq!(held.in_progress, Some(InProgress::Locked("holder-token")));
    assert_eq!(
        held.attention, None,
        "a caller-supplied held lock holds back Attention::Failing"
    );
    assert_eq!(
        held.resets.get("window.5h.left"),
        Some(&reset_at),
        "unmet window condition surfaces its reset instant"
    );
    assert!(
        matches!(held.timing.state(), TaskTimingState::Waiting { .. }),
        "condition timing must be observed: {:?}",
        held.timing.state()
    );

    let idle = reader.evaluate::<&str>(
        name,
        task,
        TaskInput {
            stats: Some(&stats),
            lock: None,
        },
    );
    assert_eq!(idle.in_progress, None);
    assert_eq!(
        idle.attention.as_ref().map(|(cause, _)| *cause),
        Some(Attention::Failing),
        "without a held lock or active run, failing surfaces"
    );

    // Watch task: live watch lease surfaces `watcher_pid` and suppresses `watcher_lost`;
    // once the lease drops past grace, `watcher_pid` clears and `watcher_lost` surfaces.
    let watch_name = "watched-shell";
    let watch_task = LoadedTask::new(
        watch_name,
        TaskEntry {
            root: room.0.clone(),
            watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
            wait: Some(crate::config::TaskTarget {
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                session: "session".into(),
                handle: "@coder".to_owned(),
            }),
            wait_meta: Some(crate::config::WaitMeta {
                armed_at: now.timestamp() - jiff::SignedDuration::from_mins(2),
                delay: None,
                reader: Some("coder".to_owned()),
                joined_until: None,
            }),
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Instance,
    );
    let lease = signal::acquire_watch_lock(&room.2, watch_name)
        .unwrap()
        .expect("claim watch lease");
    let live_watch = reader.evaluate::<()>(
        watch_name,
        &watch_task,
        TaskInput {
            stats: None,
            lock: None,
        },
    );
    assert_eq!(live_watch.watcher_pid, Some(std::process::id()));
    assert!(!live_watch.watcher_lost);
    assert_eq!(live_watch.attention, None);
    drop(lease);

    let lost_watch = reader.evaluate::<()>(
        watch_name,
        &watch_task,
        TaskInput {
            stats: None,
            lock: None,
        },
    );
    assert_eq!(lost_watch.watcher_pid, None);
    assert!(lost_watch.watcher_lost);
    assert_eq!(
        lost_watch.attention,
        Some((
            Attention::Lost,
            "watcher gone · will not wake @coder".to_owned()
        ))
    );
}

#[test]
fn room_reader_handles_absent_state_and_runtime_without_listing_workflows() {
    let root = PathBuf::from("/repo");
    let task = LoadedTask::new(
        "hourly",
        TaskEntry {
            root: root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            cron: Some("0 * * * *".to_owned()),
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );
    let records = TaskRecords::default();
    let now = Timestamp::from_second(1_700_000_000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let before = RUN_LISTINGS.get();
    let reader = RoomReader::new(&root, None, None, &records, false, &now);
    let reading = reader.evaluate::<()>(
        "hourly",
        &task,
        TaskInput {
            stats: None,
            lock: None,
        },
    );
    assert_eq!(reading.run_dir, root);
    assert_eq!(reading.id, None);
    assert!(reading.resets.is_empty());
    assert_eq!(reading.watcher_pid, None);
    assert!(!reading.watcher_lost);
    assert_eq!(reading.attention, None);
    assert_eq!(RUN_LISTINGS.get() - before, 0);
}

#[test]
fn room_reader_shows_durably_latched_true_condition_as_fired_with_empty_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join(".rimz/team")).unwrap();
    std::fs::write(root.join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    let home = dir.path().join("home");
    let state = StatePaths::for_project_root_under(&root, &home).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, &dir.path().join("run"));
    runtime.ensure_dirs().unwrap();
    let now = Timestamp::from_second(1_700_000_000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let prior = Timestamp::from_second(1_699_999_940).unwrap();

    let no_hold = LoadedTask::new(
        "no-hold",
        TaskEntry {
            root: root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            repeat: true,
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );
    let with_hold = LoadedTask::new(
        "with-hold",
        TaskEntry {
            root: root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            hold: Some("5m".to_owned()),
            repeat: true,
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );
    let mismatched = LoadedTask::new(
        "mismatched",
        TaskEntry {
            root: root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            repeat: true,
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );

    let mut records = TaskRecords::default();
    let mut stamps = BTreeMap::new();
    for (name, task, latch) in [
        (
            "no-hold",
            &no_hold,
            task_record::ConditionLatch {
                when: "team.stage=Done".to_owned(),
                hold: None,
                run_dir: no_hold.entry().run_dir(),
            },
        ),
        (
            "with-hold",
            &with_hold,
            task_record::ConditionLatch {
                when: "team.stage=Done".to_owned(),
                hold: Some(std::time::Duration::from_secs(300)),
                run_dir: with_hold.entry().run_dir(),
            },
        ),
        (
            "mismatched",
            &mismatched,
            task_record::ConditionLatch {
                when: "team.stage=Review".to_owned(),
                hold: None,
                run_dir: mismatched.entry().run_dir(),
            },
        ),
    ] {
        let id = id_of(name);
        let mut record = task_record::TaskRecord::new(task.binding(name));
        record.condition_latches.insert(String::new(), latch);
        records.tasks.insert(id.clone(), record);
        stamps.insert(id.to_string(), prior);
    }
    // Stamped in `loop-fire.json` (armed) with no `loop-when.json` cache at all.
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("loop-fire.json"),
        &stamps,
    )
    .unwrap();

    let reader = RoomReader::new(&root, Some(&state), Some(&runtime), &records, false, &now);
    let eval = |name, task| {
        reader
            .evaluate::<()>(
                name,
                task,
                TaskInput {
                    stats: None,
                    lock: None,
                },
            )
            .timing
            .state()
    };
    assert_eq!(
        eval("no-hold", &no_hold),
        TaskTimingState::Fired,
        "matching durable latch must display as Fired even with an empty cache"
    );
    assert_eq!(
        eval("with-hold", &with_hold),
        TaskTimingState::Fired,
        "matching durable latch on a held condition must display as Fired, not Holding"
    );
    assert!(
        matches!(eval("mismatched", &mismatched), TaskTimingState::Due(_)),
        "mismatched durable latch must not display as Fired: {:?}",
        eval("mismatched", &mismatched)
    );

    // When the condition reads false, the durable latch must not mask Waiting.
    std::fs::write(root.join(".rimz/team/blackboard.md"), "Stage: Review\n").unwrap();
    let reader = RoomReader::new(&root, Some(&state), Some(&runtime), &records, false, &now);
    let waiting = reader
        .evaluate::<()>(
            "no-hold",
            &no_hold,
            TaskInput {
                stats: None,
                lock: None,
            },
        )
        .timing
        .state();
    assert!(
        matches!(waiting, TaskTimingState::Waiting { .. }),
        "false reading must display as Waiting even while durable latch is still set: {waiting:?}"
    );
}

#[test]
fn room_reader_reads_fanout_fired_when_every_owned_checkout_is_latched() {
    let git = |dir: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join(".rimz/team")).unwrap();
    std::fs::write(root.join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "--allow-empty", "-qm", "initial"]);
    let add_worktree = |name: &str| {
        let checkout = dir.path().join(name);
        git(
            &root,
            &["worktree", "add", "-qb", name, checkout.to_str().unwrap()],
        );
        let checkout = checkout.canonicalize().unwrap();
        let marker = crate::worktree::WorktreeMarker {
            loop_fire: None,
            external: None,
            version: 4,
            name: name.into(),
            branch: name.into(),
            base_branch: Some("main".into()),
            from_pr: None,
            base_ref: "main".into(),
            repo_root: root.clone(),
            worktree_path: checkout.clone(),
            created_at: Timestamp::now(),
            pr_head: None,
        };
        let git_dir = PathBuf::from(git(&checkout, &["rev-parse", "--absolute-git-dir"]));
        std::fs::write(
            git_dir.join("rimz-worktree.json"),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        checkout
    };
    let alpha = add_worktree("alpha");
    let beta = add_worktree("beta");
    let home = dir.path().join("home");
    let state = StatePaths::for_project_root_under(&root, &home).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, &dir.path().join("run"));
    runtime.ensure_dirs().unwrap();
    let now = Timestamp::from_second(1_700_000_000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let prior = Timestamp::from_second(1_699_999_940).unwrap();

    let fanout = |name: &str, when: &str, hold: Option<&str>| {
        LoadedTask::new(
            name,
            TaskEntry {
                root: root.clone(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                when: Some(vec![when.to_owned()]),
                hold: hold.map(str::to_owned),
                repeat: true,
                each_worktree: true,
                ..TaskEntry::default()
            },
            super::super::catalog::TaskSource::Config,
        )
    };
    let all_durable = fanout("fanout-all-durable", "team.stage=Done", None);
    let all_hold = fanout("fanout-all-hold", "team.stage=Done", Some("5m"));
    let all_forge = fanout("fanout-all-forge", "pr=merged", None);
    let partial = fanout("fanout-partial", "team.stage=Done", None);
    let mismatched = fanout("fanout-mismatched", "team.stage=Done", None);
    let paused = fanout("fanout-paused", "team.stage=Done", None);
    let cached_only = fanout("fanout-cached-only", "team.stage=Done", None);

    let latch_for = |task: &LoadedTask| {
        let Trigger::Condition { expr, hold } = &task.trigger().as_ref().unwrap().trigger else {
            panic!("expected condition trigger");
        };
        task_record::ConditionLatch::of(expr, *hold, &task.entry().run_dir())
    };
    let mut records = TaskRecords::default();
    let mut stamps = BTreeMap::new();
    for (name, task, latches, arming) in [
        (
            "fanout-all-durable",
            &all_durable,
            vec![
                (
                    task_record::checkout_key(Some(&alpha)),
                    latch_for(&all_durable),
                ),
                (
                    task_record::checkout_key(Some(&beta)),
                    latch_for(&all_durable),
                ),
            ],
            None,
        ),
        (
            "fanout-all-hold",
            &all_hold,
            vec![
                (
                    task_record::checkout_key(Some(&alpha)),
                    latch_for(&all_hold),
                ),
                (task_record::checkout_key(Some(&beta)), latch_for(&all_hold)),
            ],
            None,
        ),
        (
            "fanout-all-forge",
            &all_forge,
            vec![
                (
                    task_record::checkout_key(Some(&alpha)),
                    latch_for(&all_forge),
                ),
                (
                    task_record::checkout_key(Some(&beta)),
                    latch_for(&all_forge),
                ),
            ],
            None,
        ),
        (
            "fanout-partial",
            &partial,
            vec![(task_record::checkout_key(Some(&alpha)), latch_for(&partial))],
            None,
        ),
        (
            "fanout-mismatched",
            &mismatched,
            vec![
                (
                    task_record::checkout_key(Some(&alpha)),
                    latch_for(&mismatched),
                ),
                (
                    task_record::checkout_key(Some(&beta)),
                    task_record::ConditionLatch {
                        when: "team.stage=Review".to_owned(),
                        hold: None,
                        run_dir: mismatched.entry().run_dir(),
                    },
                ),
            ],
            None,
        ),
        (
            "fanout-paused",
            &paused,
            vec![
                (task_record::checkout_key(Some(&alpha)), latch_for(&paused)),
                (task_record::checkout_key(Some(&beta)), latch_for(&paused)),
            ],
            Some(super::super::arming::Arming {
                enabled: true,
                at: None,
                pause_until: Some(now.timestamp() + jiff::SignedDuration::from_mins(10)),
                strikes: None,
            }),
        ),
        (
            "fanout-cached-only",
            &cached_only,
            vec![(
                task_record::checkout_key(Some(&alpha)),
                latch_for(&cached_only),
            )],
            None,
        ),
    ] {
        let id = id_of(name);
        let mut record = task_record::TaskRecord::new(task.binding(name));
        record.arming = arming;
        for (ck, latch) in latches {
            record.condition_latches.insert(ck, latch);
        }
        records.tasks.insert(id.clone(), record);
        stamps.insert(id.to_string(), prior);
    }
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("loop-fire.json"),
        &stamps,
    )
    .unwrap();
    let Trigger::Condition { expr, hold } = &cached_only.trigger().as_ref().unwrap().trigger else {
        panic!("expected condition trigger");
    };
    let cached_id = id_of("fanout-cached-only");
    let cached_clock = when::WhenState {
        fingerprint: Some((expr.to_string(), *hold, cached_only.entry().run_dir())),
        since: prior,
        fired: true,
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("loop-when.json"),
        &BTreeMap::from([(fire::scope_key(cached_id.as_str(), &beta), cached_clock)]),
    )
    .unwrap();

    let before = tree(dir.path());
    let reader = RoomReader::new(&root, Some(&state), Some(&runtime), &records, false, &now);
    let eval = |name, task| {
        reader
            .evaluate::<()>(
                name,
                task,
                TaskInput {
                    stats: None,
                    lock: None,
                },
            )
            .timing
            .state()
    };
    assert_eq!(
        eval("fanout-all-durable", &all_durable),
        TaskTimingState::Fired
    );
    assert_eq!(eval("fanout-all-hold", &all_hold), TaskTimingState::Fired);
    assert_eq!(eval("fanout-all-forge", &all_forge), TaskTimingState::Fired);
    assert_eq!(
        eval("fanout-cached-only", &cached_only),
        TaskTimingState::Fired
    );
    assert!(
        matches!(eval("fanout-partial", &partial), TaskTimingState::Due(_)),
        "partial latch must keep today's reading: {:?}",
        eval("fanout-partial", &partial)
    );
    assert!(
        matches!(
            eval("fanout-mismatched", &mismatched),
            TaskTimingState::Due(_)
        ),
        "mismatched latch must keep today's reading: {:?}",
        eval("fanout-mismatched", &mismatched)
    );
    assert!(
        matches!(eval("fanout-paused", &paused), TaskTimingState::Paused(_)),
        "paused fan-out task must stay Paused: {:?}",
        eval("fanout-paused", &paused)
    );
    assert_eq!(tree(dir.path()), before, "reader must write nothing");

    let empty_runtime = RuntimePaths::for_state_under(&state, &dir.path().join("run-rebooted"));
    empty_runtime.ensure_dirs().unwrap();
    let rebooted = RoomReader::new(
        &root,
        Some(&state),
        Some(&empty_runtime),
        &records,
        false,
        &now,
    );
    assert_eq!(
        rebooted
            .evaluate::<()>(
                "fanout-all-durable",
                &all_durable,
                TaskInput {
                    stats: None,
                    lock: None,
                },
            )
            .timing
            .state(),
        TaskTimingState::Fired,
        "rebooted room with empty runtime lanes must still read Fired when all owned checkouts hold durable latches"
    );

    let no_wt_dir = tempfile::tempdir().unwrap();
    let no_wt_root = no_wt_dir.path().join("repo");
    std::fs::create_dir_all(no_wt_root.join(".rimz/team")).unwrap();
    std::fs::write(no_wt_root.join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    git(&no_wt_root, &["init", "-q", "-b", "main"]);
    git(&no_wt_root, &["commit", "--allow-empty", "-qm", "initial"]);
    let no_wt_state =
        StatePaths::for_project_root_under(&no_wt_root, &no_wt_dir.path().join("home")).unwrap();
    let no_wt_runtime = RuntimePaths::for_state_under(&no_wt_state, &no_wt_dir.path().join("run"));
    no_wt_runtime.ensure_dirs().unwrap();
    let no_wt_task = LoadedTask::new(
        "fanout-no-worktrees",
        TaskEntry {
            root: no_wt_root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            repeat: true,
            each_worktree: true,
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &no_wt_runtime.lane_path("loop-fire.json"),
        &BTreeMap::from([("fanout-no-worktrees".to_owned(), prior)]),
    )
    .unwrap();
    let no_wt_records = TaskRecords::default();
    let no_wt_reader = RoomReader::new(
        &no_wt_root,
        Some(&no_wt_state),
        Some(&no_wt_runtime),
        &no_wt_records,
        false,
        &now,
    );
    assert!(
        matches!(
            no_wt_reader
                .evaluate::<()>(
                    "fanout-no-worktrees",
                    &no_wt_task,
                    TaskInput {
                        stats: None,
                        lock: None,
                    },
                )
                .timing
                .state(),
            TaskTimingState::Due(_)
        ),
        "empty owned worktree set must keep today's reading"
    );

    let non_git_dir = tempfile::tempdir().unwrap();
    let non_git_root = non_git_dir.path().join("plain");
    std::fs::create_dir_all(non_git_root.join(".rimz/team")).unwrap();
    std::fs::write(
        non_git_root.join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    let non_git_state =
        StatePaths::for_project_root_under(&non_git_root, &non_git_dir.path().join("home"))
            .unwrap();
    let non_git_runtime =
        RuntimePaths::for_state_under(&non_git_state, &non_git_dir.path().join("run"));
    non_git_runtime.ensure_dirs().unwrap();
    let non_git_task = LoadedTask::new(
        "fanout-non-git",
        TaskEntry {
            root: non_git_root.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            repeat: true,
            each_worktree: true,
            ..TaskEntry::default()
        },
        super::super::catalog::TaskSource::Config,
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &non_git_runtime.lane_path("loop-fire.json"),
        &BTreeMap::from([("fanout-non-git".to_owned(), prior)]),
    )
    .unwrap();
    let non_git_records = TaskRecords::default();
    let non_git_reader = RoomReader::new(
        &non_git_root,
        Some(&non_git_state),
        Some(&non_git_runtime),
        &non_git_records,
        false,
        &now,
    );
    assert!(
        matches!(
            non_git_reader
                .evaluate::<()>(
                    "fanout-non-git",
                    &non_git_task,
                    TaskInput {
                        stats: None,
                        lock: None,
                    },
                )
                .timing
                .state(),
            TaskTimingState::Due(_)
        ),
        "unreadable owned set must keep today's reading"
    );
}

#[track_caller]
fn seed_trailing_checkpoint_room(
    dir: &Path,
    name: &str,
    trailing: &[(&str, crate::agents::LifecycleSignal)],
) -> (Room, crate::store::Store) {
    use crate::agents::{AgentLifecycleObservation, PermissionMode};
    use crate::ids::{AgentKind, AgentSessionId};
    use crate::store::Store;
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::run::RunRecord;

    let room = seeded_room(
        dir,
        name,
        |root| TaskEntry {
            root: root.to_path_buf(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            cron: Some("0 * * * *".to_owned()),
            ..TaskEntry::default()
        },
        serde_json::json!({}),
    );
    let store = Store::open(room.1.clone(), room.2.clone()).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&room.0, None).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from(format!("asking-{name}"));
    let launch_id = format!("launch-{name}");

    store
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: session.clone(),
                launch_id: Some(launch_id.clone().into()),
                agent_name: "asker".to_owned(),
                agent_name_explicit: true,
                launch: Default::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(room.0.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    assert!(
        store.paths().latest_snapshot().unwrap().is_file(),
        "initial append must publish latest.json"
    );
    assert!(
        crate::store::snapshot::read_fresh_latest(store.paths()).is_some(),
        "initial latest.json must be fresh"
    );

    for (event, signal) in trailing {
        let mut observation = AgentLifecycleObservation::new(Some(session.clone()), signal.clone());
        observation.worktree_path = Some(room.0.display().to_string());
        crate::store::event_log::append(
            &store.paths().events_log,
            &EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                workspace.session_name.clone(),
                "claude",
                *event,
                &observation,
            ),
        )
        .unwrap();
    }
    assert!(
        crate::store::snapshot::read_fresh_latest(store.paths()).is_none(),
        "trailing events must make read_fresh_latest decline latest.json"
    );

    let mut run = RunRecord::new(
        workspace.workspace_id,
        kind,
        PermissionMode::Auto,
        "go".to_owned(),
        room.0.clone(),
    );
    run.launch_id = Some(launch_id.into());
    run.agent_id = Some(session);
    crate::harness::run::create(store.paths(), &run).unwrap();

    let workflow = run_record(name, &room.0, "live", Timestamp::now()).with_step(
        1,
        "needs a look",
        Work::Launch {
            launches: vec![run.run_id.to_string()],
            handle: None,
        },
    );
    seed_run(&room, workflow);
    (room, store)
}

#[test]
fn read_room_folds_asking_agent_when_checkpoint_trails_log() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{AskKind, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::raised;

    let native_dir = tempfile::tempdir().unwrap();
    let native_name = "trailing-native-ask";
    let (native_room, _) = seed_trailing_checkpoint_room(
        native_dir.path(),
        native_name,
        &[
            ("SessionStart", LifecycleSignal::Registered),
            (
                "PermissionRequest",
                LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: AskKind::Permission,
                    ask_id: None,
                    detail: None,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                },
            ),
        ],
    );
    let before_native = tree(native_dir.path());
    let native_reading = read_seeded(&native_room, native_name, true);
    assert_eq!(
        tree(native_dir.path()),
        before_native,
        "folding on a checkpoint miss must write nothing"
    );
    let (cause, reason) = native_reading
        .attention
        .expect("native asking step behind a trailing checkpoint must park");
    assert_eq!(cause, Attention::Parked);
    assert!(
        reason.contains("step 1 asking: needs a look"),
        "native reason: {reason}"
    );

    let raised_dir = tempfile::tempdir().unwrap();
    let raised_name = "trailing-raised-ask";
    let (raised_room, raised_store) = seed_trailing_checkpoint_room(
        raised_dir.path(),
        raised_name,
        &[("SessionStart", LifecycleSignal::Registered)],
    );
    let now = Timestamp::now();
    raised::raise(
        raised_store.paths(),
        raised::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from(format!("asking-{raised_name}")),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: now,
                basis_at: now,
                opened_at: Some(now),
                raised_by: None,
                text: Some("need a ruling".to_owned()),
                brief: Some("need a ruling".to_owned()),
            },
        },
    )
    .unwrap();
    let before_raised = tree(raised_dir.path());
    let raised_reading = read_seeded(&raised_room, raised_name, true);
    assert_eq!(
        tree(raised_dir.path()),
        before_raised,
        "attaching a raised ask after folding must write nothing"
    );
    let (cause, reason) = raised_reading
        .attention
        .expect("open raised ask behind a trailing checkpoint must park");
    assert_eq!(cause, Attention::Parked);
    assert!(
        reason.contains("step 1 asking: needs a look"),
        "raised reason: {reason}"
    );
}
