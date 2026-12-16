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
    let room = (root, state, runtime);
    write_pr_state(&room, "repo", branches, false);
    room
}

fn write_pr_state(room: &Room, repo: &str, branches: serde_json::Value, detached: bool) {
    let root = room.0.to_string_lossy().into_owned();
    let cache = room.2.pr_state_path();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(
        cache,
        serde_json::to_vec(&serde_json::json!({
            "branch_ci": {},
            "path_repos": {&root: repo},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": 1_000}},
            "branches": {"repo": branches},
            "detached": if detached { vec![root] } else { Vec::new() },
        }))
        .unwrap(),
    )
    .unwrap();
}

fn seeded_forge_room(
    dir: &Path,
    name: &str,
    when: &str,
    repo: &str,
    branches: serde_json::Value,
) -> (Room, LoadedTask) {
    let room = seeded_room(dir, name, booking(when), serde_json::json!({}));
    write_pr_state(&room, repo, branches, false);
    let task = LoadedTask::new(
        name,
        booking(when)(&room.0),
        super::super::catalog::TaskSource::Instance,
    );
    (room, task)
}

fn native_ask_signal() -> crate::agents::LifecycleSignal {
    crate::agents::LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: crate::agents::AskKind::Permission,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    }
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
        write_pr_state(&room, repo, serde_json::json!({"x": pr("open")}), detached);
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
    let stats = BTreeMap::from([(name.to_owned(), failed_stats(name, failed_at, None))]);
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
    let entry = |root: &Path| watch_entry(root, None, "exit 3", "@coder", armed_at);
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
    let stats = failed_stats(name, failed_at, None);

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
        watch_entry(
            &room.0,
            None,
            "true",
            "@coder",
            now.timestamp() - jiff::SignedDuration::from_mins(2),
        ),
        super::super::catalog::TaskSource::Instance,
    );
    let lease = signal::acquire_watch_lock(&room.2, watch_name)
        .unwrap()
        .expect("claim watch lease");
    let live_watch = reader.evaluate::<()>(watch_name, &watch_task, TaskInput::default_empty());
    assert_eq!(live_watch.watcher_pid, Some(std::process::id()));
    assert!(!live_watch.watcher_lost);
    assert_eq!(live_watch.attention, None);
    drop(lease);

    let lost_watch = reader.evaluate::<()>(watch_name, &watch_task, TaskInput::default_empty());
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
    let reading = reader.evaluate::<()>("hourly", &task, TaskInput::default_empty());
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
            .evaluate::<()>(name, task, TaskInput::default_empty())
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
        .evaluate::<()>("no-hold", &no_hold, TaskInput::default_empty())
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
            .evaluate::<()>(name, task, TaskInput::default_empty())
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
                TaskInput::default_empty()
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
                    TaskInput::default_empty()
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
                .evaluate::<()>("fanout-non-git", &non_git_task, TaskInput::default_empty())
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
    created_at: Timestamp,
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

    let workflow = run_record(name, &room.0, "live", created_at).with_step(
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
    use crate::agents::LifecycleSignal;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::raised;

    let native_dir = tempfile::tempdir().unwrap();
    let native_name = "trailing-native-ask";
    let (native_room, _) = seed_trailing_checkpoint_room(
        native_dir.path(),
        native_name,
        Timestamp::now(),
        &[
            ("SessionStart", LifecycleSignal::Registered),
            ("PermissionRequest", native_ask_signal()),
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
        Timestamp::now(),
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

fn empty_stats() -> LoopRunStats {
    LoopRunStats {
        runs: 0,
        last: None,
        last_kind: None,
        spend_today_usd: 0.0,
        acting: None,
        heard: None,
        quiet: None,
        last_floor: None,
    }
}

fn watch_entry(
    root: &Path,
    dir: Option<PathBuf>,
    command: &str,
    handle: &str,
    armed_at: Timestamp,
) -> TaskEntry {
    TaskEntry {
        root: root.to_path_buf(),
        dir,
        watch: Some(crate::config::WatchSpec::Command(command.to_owned())),
        wait: Some(crate::config::TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: handle.to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    }
}

fn load_project_task(root: &Path, state: &StatePaths, toml: &str, name: &str) -> LoadedTask {
    let config = root.join(".rimz/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, toml).unwrap();
    TaskCatalog::load_room_lenient(root, state)
        .visible()
        .get(name)
        .cloned()
        .unwrap_or_else(|| panic!("project task `{name}` missing from catalog"))
}

fn load_unreadable_project_task(root: &Path, state: &StatePaths, name: &str) -> LoadedTask {
    let config = root.join(".rimz/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!("[tasks.{name}]\ncron = '0 * * * *'\nargs = ['true']\ntimeout = '1m'\n"),
    )
    .unwrap();
    crate::trust::grant_item(
        root,
        &crate::trust::ItemId::new(crate::trust::ItemKind::Task, name),
    )
    .unwrap();
    std::fs::write(&config, "[[[").unwrap();
    TaskCatalog::load_room_lenient(root, state)
        .visible()
        .get(name)
        .cloned()
        .unwrap_or_else(|| panic!("unreadable project task `{name}` missing from catalog"))
}

fn records_for(
    name: &str,
    source: super::super::catalog::TaskSource,
    root: &Path,
    mutate: impl FnOnce(&mut task_record::TaskRecord),
) -> TaskRecords {
    let mut records = TaskRecords::default();
    let mut record =
        task_record::TaskRecord::new(task_record::Binding::for_task(name, source, root));
    mutate(&mut record);
    records.tasks.insert(id_of(name), record);
    records
}

fn failed_stats(name: &str, at: Timestamp, exit_code: Option<i32>) -> LoopRunStats {
    use super::super::run_log::{CheckRecord, LoopRunMode, LoopRunRecord, LoopRunResult};
    let mut row = LoopRunRecord::new(name, LoopRunResult::Failed, LoopRunMode::Scheduled, 0);
    row.at = at;
    if let Some(code) = exit_code {
        row.check = Some(CheckRecord {
            duration_ms: None,
            agent: None,
            output_path: None,
            code: Some(code),
            timed_out: false,
            output: String::new(),
        });
    }
    LoopRunStats {
        runs: 1,
        last: Some(row.clone()),
        acting: super::super::run_log::acting_run(&[row]),
        last_floor: Some(at),
        ..empty_stats()
    }
}

fn utc_ts(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> Timestamp {
    jiff::civil::date(year, month, day)
        .at(hour, minute, second, 0)
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .unwrap()
        .timestamp()
}

fn arming(
    enabled: bool,
    at: Option<Timestamp>,
    pause_until: Option<Timestamp>,
    strikes: Option<u32>,
) -> super::super::arming::Arming {
    super::super::arming::Arming {
        enabled,
        at,
        pause_until,
        strikes,
    }
}

fn shell_task(
    name: &str,
    root: &Path,
    source: super::super::catalog::TaskSource,
    configure: impl FnOnce(&mut TaskEntry),
) -> LoadedTask {
    let mut entry = TaskEntry {
        root: root.to_path_buf(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    configure(&mut entry);
    LoadedTask::new(name, entry, source)
}

fn eval_room(
    room: &Room,
    recs: &TaskRecords,
    open: bool,
    now: &ZonedDateTime,
    target: (&str, &LoadedTask),
    input: TaskInput<'_, ()>,
) -> TaskReading<()> {
    RoomReader::new(&room.0, Some(&room.1), Some(&room.2), recs, open, now)
        .evaluate(target.0, target.1, input)
}

#[test]
fn status_precedence_table_picks_the_higher_for_every_adjacent_pair() {
    use super::super::catalog::TaskSource::{self, Config, Instance, Project};
    use crate::agents::LifecycleSignal;

    let now = utc_ts(2026, 6, 24, 12, 5, 0).to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let now_ts = now.timestamp();
    let pause_until = now_ts + jiff::SignedDuration::from_hours(1);
    let old = now_ts - jiff::SignedDuration::from_hours(3);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let gone = dir.path().join("missing-dir");
    let empty = TaskRecords::default();
    let hourly = |n, d: &Path, s| shell_task(n, d, s, |e| e.cron = Some("0 * * * *".into()));
    let bare = |n, d: &Path, s, f: fn(&mut TaskEntry)| {
        shell_task(n, d, s, |e| {
            e.args.clear();
            e.timeout = None;
            f(e);
        })
    };

    let ask_dir = tempfile::tempdir().unwrap();
    let (ask_room, _) = seed_trailing_checkpoint_room(
        ask_dir.path(),
        "ask-invalid",
        old,
        &[
            ("SessionStart", LifecycleSignal::Registered),
            ("PermissionRequest", native_ask_signal()),
        ],
    );
    let ask_recs = records_for("ask-invalid", Config, &ask_room.0, |r| {
        r.arming = Some(arming(true, None, None, None));
    });
    let proj_recs = records_for("ask-invalid", Project, &ask_room.0, |_| {});
    let refused_held = load_project_task(
        &ask_room.0,
        &ask_room.1,
        "[tasks.ask-invalid]\nargs = ['true']\n",
        "ask-invalid",
    );
    assert!(refused_held.held().is_some());
    assert!(refused_held.entry().refused.is_some());
    let bad_machine = bare("ask-invalid", &ask_room.0, Config, |e| {
        e.cron = Some("0 * * * *".into());
    });
    for task in [&refused_held, &bad_machine] {
        let r = eval_room(
            &ask_room,
            &ask_recs,
            true,
            &now,
            ("ask-invalid", task),
            TaskInput::default_empty(),
        );
        assert!(matches!(r.status, Status::Invalid(_)));
    }
    let held_valid = load_project_task(
        &ask_room.0,
        &ask_room.1,
        "[tasks.ask-invalid]\ncron = '0 * * * *'\nargs = ['true']\ntimeout = '1m'\n",
        "ask-invalid",
    );
    assert!(held_valid.held().is_some());
    let r = eval_room(
        &ask_room,
        &proj_recs,
        true,
        &now,
        ("ask-invalid", &held_valid),
        TaskInput::default_empty(),
    );
    assert!(matches!(r.status, Status::Asking(_)));
    let recent_fail = failed_stats(
        "ask-invalid",
        now_ts - jiff::SignedDuration::from_mins(1),
        None,
    );
    let ask_fail_task = hourly("ask-invalid", &ask_room.0, Config);
    let fail_in = TaskInput {
        stats: Some(&recent_fail),
        lock: None,
    };
    let parked_failing = eval_room(
        &ask_room,
        &ask_recs,
        true,
        &now,
        ("ask-invalid", &ask_fail_task),
        fail_in,
    );
    assert!(matches!(parked_failing.status, Status::Asking(_)));
    assert_eq!(
        parked_failing.attention,
        Some((Attention::Failing, "✗ failing · 0/3 strikes".into()))
    );

    let fix_dir = tempfile::tempdir().unwrap();
    let fix_room = seeded_room(
        fix_dir.path(),
        "fix",
        |r| hourly("fix", r, Config).entry().clone(),
        serde_json::json!({}),
    );
    for (label, offset, kind, reason) in [
        ("queued", 1, HoldKind::Queue, "queued: 1 start ahead"),
        ("later-disk", 3, HoldKind::Disk, "later disk"),
        (
            "older-store",
            2,
            HoldKind::Store,
            "cannot count open agents: broken",
        ),
    ] {
        let hold = crate::store::workflow_run::Hold::Room {
            reason: reason.into(),
            kind: Some(kind),
            key: None,
        };
        let work = Work::Held {
            since: Timestamp::from_millisecond(offset).unwrap(),
            hold,
        };
        seed_run(
            &fix_room,
            run_record("fix", &fix_room.0, label, now_ts).with_step(1, label, work),
        );
    }
    let fix_recs = records_for("fix", Project, &fix_room.0, |_| {});
    let fix_unheld = hourly("fix", &fix_room.0, Project);
    let fix_held = load_project_task(
        &fix_room.0,
        &fix_room.1,
        "[tasks.fix]\ncron = '0 * * * *'\nargs = ['true']\ntimeout = '1m'\n",
        "fix",
    );
    assert!(fix_held.held().is_some());
    let held_r = eval_room(
        &fix_room,
        &fix_recs,
        false,
        &now,
        ("fix", &fix_held),
        TaskInput::default_empty(),
    );
    assert_eq!(held_r.status, Status::NeedsTrust("task:fix new".into()));
    let needs_fix = eval_room(
        &fix_room,
        &fix_recs,
        false,
        &now,
        ("fix", &fix_unheld),
        TaskInput::default_empty(),
    );
    assert_eq!(
        needs_fix.status,
        Status::NeedsFix("cannot count open agents: broken".into())
    );
    assert_eq!(
        needs_fix.attention,
        Some((Attention::Held, "cannot count open agents: broken".into()))
    );

    for (name, when, repo, branches, expected) in [
        (
            "pr-closed",
            "pr[x]=merged",
            "repo",
            serde_json::json!({"x": pr("closed")}),
            Status::PrClosed("pr[x] closed without merging".into()),
        ),
        (
            "no-forge",
            "pr=merged",
            "<unsupported>",
            serde_json::json!({}),
            Status::NoForge("pr: no supported forge for this checkout".into()),
        ),
    ] {
        let forge_dir = tempfile::tempdir().unwrap();
        let (room, task) = seeded_forge_room(forge_dir.path(), name, when, repo, branches);
        let lock_in = TaskInput {
            stats: None,
            lock: Some(()),
        };
        assert_eq!(
            eval_room(&room, &empty, true, &now, (name, &task), lock_in).status,
            expected,
            "{name}"
        );
    }

    let arm_recs = |n, a| Some(records_for(n, Config, &root, |r| r.arming = Some(a)));
    let bad = bare("t", &root, Config, |e| e.cron = Some("not a cron".into()));
    let unreadable_dir = tempfile::tempdir().unwrap();
    let unreadable_state = StatePaths::for_project_root_under(
        unreadable_dir.path(),
        &unreadable_dir.path().join("home"),
    )
    .unwrap();
    let unreadable =
        load_unreadable_project_task(unreadable_dir.path(), &unreadable_state, "unreadable");
    let unreadable_reason = unreadable
        .held()
        .expect("unreadable refusal")
        .reason()
        .expect("unreadable reason");
    let unreadable_label = format!(
        "task:unreadable unreadable: {}",
        one_line(unreadable_reason)
    );
    let gone_task = |n, src: TaskSource| {
        shell_task(n, &root, src, |e| {
            e.cron = Some("0 * * * *".into());
            e.dir = Some(gone.clone());
        })
    };
    let watch =
        |n, d| LoadedTask::new(n, watch_entry(&root, d, "sleep 10", "coder", old), Instance);
    let cron = hourly("hourly", &root, Config);
    let old_fail = failed_stats("hourly", old, None);
    let pause_recs = arm_recs("t", arming(true, None, Some(pause_until), None));
    let off_recs = arm_recs("t", arming(false, Some(old), None, None));
    let strike_recs = arm_recs("struck", arming(false, Some(old), None, Some(3)));
    let unread_st = Status::NeedsTrust(unreadable_label.clone());
    let blocked_att_str = format!("blocked · {unreadable_label}");
    let blocked_att = Some((Attention::Blocked, blocked_att_str.as_str()));
    let no_room = Status::NoRoom(NoRoomKind::Clock);
    let disabled = Status::Disabled {
        strikes: 3,
        reason: "disabled after 3 strikes".into(),
    };
    let gone_st = Status::CheckoutGone("checkout missing-dir is gone".into());
    let lost_st = Status::Lost("watcher gone · will not wake coder".into());
    let late_3 = Status::Late {
        missed: 3,
        capped: false,
        floor: old,
    };
    let fail_att = Some((Attention::Failing, "✗ failing · 0/3 strikes"));
    let open_o = || (None, true, None, false, None);
    let recs_o = |r| (r, true, None, false, None);
    let paused = Status::Paused { until: pause_until };
    let unread_o = (None, false, None, false, blocked_att);
    let closed_o = (None, false, None, false, None);
    let locked_o = (None, true, None, true, None);
    let run_o = (None, true, Some(&old_fail), true, None);
    let late_o = (None, true, Some(&old_fail), false, fail_att);
    let repo_cron = hourly("repo", &root, Project);
    let gone_repo = gone_task("repo", Project);
    let gone_struck = gone_task("struck", Config);
    let w_gone = watch("watch-gone", Some(gone));
    let w_lost = watch("watch-lost", None);

    for (name, task, status, (recs, open, stats, locked, att)) in [
        ("t", bad.clone(), paused, recs_o(pause_recs)),
        ("t", bad, Status::Off, recs_o(off_recs)),
        ("unreadable", unreadable, unread_st, unread_o),
        ("repo", repo_cron, no_room, closed_o),
        ("repo", gone_repo, Status::NotEnabled, open_o()),
        ("struck", gone_struck, disabled, recs_o(strike_recs)),
        ("watch-gone", w_gone, gone_st, open_o()),
        ("watch-lost", w_lost, lost_st, locked_o),
        ("hourly", cron.clone(), Status::Running, run_o),
        ("hourly", cron.clone(), late_3, late_o),
    ] {
        let recs = recs.as_ref().unwrap_or(&empty);
        let input = TaskInput {
            stats,
            lock: locked.then_some(()),
        };
        let reading =
            RoomReader::new(&root, None, None, recs, open, &now).evaluate(name, &task, input);
        assert_eq!(reading.status, status, "{name}");
        if let Some((cause, reason)) = att {
            assert_eq!(
                reading.attention,
                Some((cause, reason.to_owned())),
                "{name}"
            );
        }
    }

    let no_strikes = shell_task("hourly", &root, Config, |e| {
        e.cron = Some("0 * * * *".into());
        e.max_strikes = Some(0);
    });
    let open = RoomReader::new(&root, None, None, &empty, true, &now);
    let recent_at = now_ts - jiff::SignedDuration::from_mins(2);
    for (task, exit, expected_status, expected_attention) in [
        (&no_strikes, None, "last run failed", "✗ failing"),
        (&no_strikes, Some(2), "exit 2", "✗ failing · exit 2"),
        (&cron, None, "0/3 strikes", "✗ failing · 0/3 strikes"),
        (
            &cron,
            Some(2),
            "0/3 strikes · exit 2",
            "✗ failing · 0/3 strikes · exit 2",
        ),
    ] {
        let stats = failed_stats("hourly", recent_at, exit);
        let reading = open.evaluate(
            "hourly",
            task,
            TaskInput {
                stats: Some(&stats),
                lock: None::<()>,
            },
        );
        assert_eq!(reading.status, Status::Failing(expected_status.into()));
        assert_eq!(
            reading.attention,
            Some((Attention::Failing, expected_attention.into()))
        );
    }
}

#[test]
fn status_no_room_and_waiting_versus_ok_follow_design_rules() {
    use super::super::catalog::TaskSource::{Config, Instance};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let now_ts = utc_ts(2026, 6, 24, 12, 5, 0);
    let now = now_ts.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let empty_records = TaskRecords::default();
    let fired_records = records_for("fired-one", Instance, &root, |r| {
        let mark = FireMark::open(&id_of("fired-one"), task_record::ScopeKind::Worktree);
        r.marks.insert(root.clone(), mark);
    });
    let mk = |n, s, f: &dyn Fn(&mut TaskEntry)| (n, shell_task(n, &root, s, f));
    let mut nudge = watch_entry(&root, None, "", "coder", now_ts);
    nudge.watch = None;
    nudge.wait_meta = None;
    nudge.cron = Some("0 * * * *".into());
    let tasks = BTreeMap::from([
        mk("cron", Config, &|e| e.cron = Some("0 * * * *".into())),
        mk("once", Instance, &|e| {
            e.fire_at = Some(now_ts + jiff::SignedDuration::from_hours(1));
        }),
        mk("forge", Config, &|e| {
            e.when = Some(vec!["ci=passed".into()]);
            e.repeat = true;
        }),
        mk("stage", Config, &|e| {
            e.when = Some(vec!["team.stage=Done".into()]);
            e.repeat = true;
        }),
        mk("fanout", Config, &|e| {
            e.when = Some(vec!["team.stage=Done".into()]);
            e.repeat = true;
            e.each_worktree = true;
        }),
        mk("sig", Config, &|e| {
            e.signal = Some("ci.passed".into());
            e.repeat = true;
        }),
        ("nudge", LoadedTask::new("nudge", nudge, Instance)),
        (
            "fired-one",
            LoadedTask::new("fired-one", booking("pr=merged")(&root), Instance),
        ),
    ]);

    for (open, timer, name, expected) in [
        (false, false, "cron", Status::NoRoom(NoRoomKind::Clock)),
        (false, false, "once", Status::NoRoom(NoRoomKind::Clock)),
        (false, false, "forge", Status::NoRoom(NoRoomKind::Forge)),
        (false, false, "stage", Status::NoRoom(NoRoomKind::Clock)),
        (false, false, "sig", Status::Waiting),
        (false, true, "cron", Status::Ok),
        (false, true, "once", Status::Waiting),
        (false, true, "forge", Status::NoRoom(NoRoomKind::Forge)),
        (false, true, "stage", Status::Waiting),
        (true, false, "cron", Status::Ok),
        (true, false, "fanout", Status::Ok),
        (true, false, "forge", Status::Waiting),
        (true, false, "sig", Status::Waiting),
        (true, false, "once", Status::Waiting),
        (true, false, "nudge", Status::Waiting),
        (false, false, "fired-one", Status::Ok),
    ] {
        let recs = if name == "fired-one" {
            &fired_records
        } else {
            &empty_records
        };
        let status = RoomReader::new(&root, None, None, recs, open, &now)
            .with_timer_active(timer)
            .evaluate(name, &tasks[name], TaskInput::<()>::default_empty())
            .status;
        assert_eq!(status, expected, "open={open} timer={timer} task={name}");
    }
}

#[test]
fn status_late_covers_deferrals_skips_arming_stamps_held_once_rotation_cap_and_fanout() {
    use super::super::catalog::TaskSource::Config;
    use super::super::run_log::{LoopRunMode, LoopRunRecord, LoopRunResult};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let state = StatePaths::for_project_root_under(&root, &dir.path().join("home")).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, &dir.path().join("run"));
    runtime.ensure_dirs().unwrap();
    let now_ts = utc_ts(2026, 6, 24, 12, 5, 0);
    let now = now_ts.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let floor_3h = utc_ts(2026, 6, 24, 9, 0, 10);
    let recent_12_01 = utc_ts(2026, 6, 24, 12, 1, 0);
    let rotated_2h = utc_ts(2026, 6, 24, 10, 1, 0);
    let ten_days_ago = now_ts - jiff::SignedDuration::from_hours(24 * 10);

    let hourly = shell_task("hourly", &root, Config, |e| {
        e.cron = Some("0 * * * *".into())
    });
    let once_cron = shell_task("hourly", &root, Config, |e| {
        e.cron = Some("0 * * * *".into());
        e.once_per_checkout = Some(true);
    });
    let cond = shell_task("cond", &root, Config, |e| {
        e.when = Some(vec!["team.stage=Done".into()]);
        e.repeat = true;
    });
    let every_minute = shell_task("min", &root, Config, |e| e.cron = Some("* * * * *".into()));
    let fanout_cron = shell_task("fan", &root, Config, |e| {
        e.cron = Some("0 * * * *".into());
        e.each_worktree = true;
    });

    let mut deferred_row =
        LoopRunRecord::new("hourly", LoopRunResult::Deferred, LoopRunMode::Scheduled, 0);
    deferred_row.at = now_ts - jiff::SignedDuration::from_mins(1);
    deferred_row.blocking_run = Some(crate::ids::WorkflowRunId::new());
    let deferred_stats = LoopRunStats {
        runs: 5,
        last: Some(deferred_row),
        last_floor: Some(floor_3h),
        ..empty_stats()
    };
    let floor_stats = |runs, floor| LoopRunStats {
        runs,
        last_floor: Some(floor),
        ..empty_stats()
    };
    let skip_stats = floor_stats(2, utc_ts(2026, 6, 24, 12, 0, 1));
    let cap_stats = floor_stats(1, ten_days_ago);

    let empty = TaskRecords::default();
    let pause_recs = records_for("hourly", Config, &root, |r| {
        r.arming = Some(arming(true, None, Some(recent_12_01), None));
    });
    let enable_recs = records_for("hourly", Config, &root, |r| {
        r.arming = Some(arming(true, Some(recent_12_01), None, None));
    });
    let held_once = records_for("hourly", Config, &root, |r| {
        let mark = FireMark::open(&id_of("hourly"), task_record::ScopeKind::Worktree);
        r.marks.insert(root.clone(), mark);
    });
    let evicted = records_for("hourly", Config, &root, |r| {
        r.scheduled
            .insert(task_record::checkout_key(None), floor_3h);
    });
    let fanout_recs = records_for("fan", Config, &root, |r| {
        r.scheduled.insert(
            task_record::checkout_key(Some(Path::new("/wt/a"))),
            floor_3h,
        );
        r.scheduled.insert(
            task_record::checkout_key(Some(Path::new("/wt/b"))),
            recent_12_01,
        );
    });

    let late = |missed, floor| Status::Late {
        missed,
        capped: false,
        floor,
    };
    let capped = Status::Late {
        missed: LATE_SLOT_CAP,
        capped: true,
        floor: ten_days_ago,
    };
    let def_stamp = serde_json::json!({"hourly": now_ts - jiff::SignedDuration::from_mins(1)});
    let old_stamps = serde_json::json!({"hourly": floor_3h, "[\"fan\",\"/wt/a\"]": floor_3h});
    let df = Some(&deferred_stats);

    struct Late<'a> {
        name: &'a str,
        task: &'a LoadedTask,
        recs: &'a TaskRecords,
        stats: Option<&'a LoopRunStats>,
        rot: Option<Timestamp>,
        stamps: Option<serde_json::Value>,
        with_state: bool,
    }
    let hr = |recs, stats, rot, stamps| Late {
        name: "hourly",
        task: &hourly,
        recs,
        stats,
        rot,
        stamps,
        with_state: false,
    };
    let cu = |(name, task), recs, stats| Late {
        name,
        task,
        recs,
        stats,
        rot: None,
        stamps: None,
        with_state: false,
    };
    let mut deferred = hr(&empty, df, None, Some(def_stamp));
    deferred.with_state = true;
    let mut fan_stamped = cu(("fan", &fanout_cron), &empty, None);
    fan_stamped.stamps = Some(old_stamps.clone());
    let (sk, cp) = (Some(&skip_stats), Some(&cap_stats));
    let (r12, r2, os) = (Some(recent_12_01), Some(rotated_2h), Some(old_stamps));

    for (label, expected, c) in [
        ("deferred", late(3, floor_3h), deferred),
        ("skip", Status::Ok, hr(&empty, sk, None, None)),
        ("pause", Status::Ok, hr(&pause_recs, df, None, None)),
        ("enable", Status::Ok, hr(&enable_recs, df, None, None)),
        ("unstamped", Status::Ok, hr(&empty, None, None, None)),
        (
            "once",
            Status::Ok,
            cu(("hourly", &once_cron), &held_once, df),
        ),
        ("cond", Status::Waiting, cu(("cond", &cond), &empty, df)),
        ("rot-new", Status::Ok, hr(&empty, df, r12, None)),
        ("rot-2h", late(2, rotated_2h), hr(&empty, df, r2, None)),
        ("evicted", Status::Ok, hr(&evicted, None, r12, None)),
        ("cap", capped, cu(("min", &every_minute), &empty, cp)),
        (
            "fanout",
            Status::Ok,
            cu(("fan", &fanout_cron), &fanout_recs, None),
        ),
        ("stamped", late(3, floor_3h), hr(&empty, None, None, os)),
        ("fan-stamp", Status::Ok, fan_stamped),
    ] {
        let rt = c.stamps.map(|entries| {
            let path = runtime.lane_path("loop-fire.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, serde_json::to_vec(&entries).unwrap()).unwrap();
            &runtime
        });
        let read = RoomReader::new(
            &root,
            c.with_state.then_some(&state),
            rt,
            c.recs,
            true,
            &now,
        )
        .with_rotated_floor(c.rot)
        .evaluate(
            c.name,
            c.task,
            TaskInput {
                stats: c.stats,
                lock: None::<()>,
            },
        );
        assert_eq!(read.status, expected, "{label}");
        assert_eq!(read.attention, None, "{label}");
        assert!(read.in_progress.is_none(), "{label}");
    }
}

impl<'a, H> TaskInput<'a, H> {
    fn default_empty() -> Self {
        Self {
            stats: None,
            lock: None,
        }
    }
}

#[test]
fn capacity_held_non_executing_run_reads_waiting_and_suppresses_late_and_failing() {
    use crate::harness::schedule::catalog::TaskSource::Config;
    use crate::ids::HoldKind;
    use crate::store::workflow_run::{Hold, Work};

    let now_ts: Timestamp = "2026-06-15T12:30:00Z".parse().unwrap();
    let now = now_ts.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let old = now_ts - jiff::SignedDuration::from_hours(3);
    let dir = tempfile::tempdir().unwrap();
    let hourly_cap = |r: &Path| {
        shell_task("cap", r, Config, |e| {
            e.cron = Some("0 * * * *".into());
        })
    };
    let room = seeded_room(
        dir.path(),
        "cap",
        |r| hourly_cap(r).entry().clone(),
        serde_json::json!({}),
    );
    let hold = Hold::Room {
        reason: "claude: no capacity".into(),
        kind: Some(HoldKind::Capacity),
        key: None,
    };
    let work = Work::Held {
        since: now_ts - jiff::SignedDuration::from_mins(2),
        hold,
    };
    seed_run(
        &room,
        run_record(
            "cap",
            &room.0,
            "cap",
            now_ts - jiff::SignedDuration::from_mins(2),
        )
        .with_step(1, "cap", work),
    );
    let recs = records_for("cap", Config, &room.0, |_| {});
    let task = hourly_cap(&room.0);
    let fail = failed_stats("cap", old, None);
    let reading = eval_room(
        &room,
        &recs,
        true,
        &now,
        ("cap", &task),
        TaskInput {
            stats: Some(&fail),
            lock: None,
        },
    );
    assert_eq!(reading.status, Status::Waiting);
    assert_eq!(reading.attention, None);
    assert!(matches!(
        reading.in_progress,
        Some(InProgress::Run {
            executing: false,
            ..
        })
    ));
}

#[test]
fn causes_status_evaluates_late_only_when_no_higher_status_wins() {
    let ts = Timestamp::from_second(1_700_000_000).unwrap();
    let base = || Causes {
        arm_state: ArmState::Live,
        needs_fix: None,
        checkout_gone: None,
        refused: None,
        needs_trust: None,
        other_invalid: None,
        strikes: None,
        failing: None,
        pr_closed: None,
        no_forge: None,
        lost: None,
        in_progress: false,
        executing: false,
        fired: false,
        ok_when_idle: true,
    };

    let higher: Vec<(&str, Causes, Option<&str>, Option<NoRoomKind>)> = vec![
        (
            "paused",
            Causes {
                arm_state: ArmState::Paused(ts),
                ..base()
            },
            None,
            None,
        ),
        (
            "off",
            Causes {
                arm_state: ArmState::Disabled(DisabledReason::Manual),
                ..base()
            },
            None,
            None,
        ),
        (
            "invalid",
            Causes {
                other_invalid: Some("bad".into()),
                ..base()
            },
            None,
            None,
        ),
        ("asking", base(), Some("waiting"), None),
        (
            "needs-trust",
            Causes {
                needs_trust: Some("new".into()),
                ..base()
            },
            None,
            None,
        ),
        (
            "needs-fix",
            Causes {
                needs_fix: Some("disk".into()),
                ..base()
            },
            None,
            None,
        ),
        ("no-room", base(), None, Some(NoRoomKind::Clock)),
        (
            "not-enabled",
            Causes {
                arm_state: ArmState::Disabled(DisabledReason::NotEnabledHere),
                ..base()
            },
            None,
            None,
        ),
        (
            "disabled",
            Causes {
                arm_state: ArmState::Disabled(DisabledReason::Strikes(3)),
                strikes: Some((3, "disabled after 3 strikes".into())),
                ..base()
            },
            None,
            None,
        ),
        (
            "checkout-gone",
            Causes {
                checkout_gone: Some("gone".into()),
                ..base()
            },
            None,
            None,
        ),
        (
            "lost",
            Causes {
                lost: Some("lost".into()),
                ..base()
            },
            None,
            None,
        ),
        (
            "pr-closed",
            Causes {
                pr_closed: Some("closed".into()),
                ..base()
            },
            None,
            None,
        ),
        (
            "no-forge",
            Causes {
                no_forge: Some("no forge".into()),
                ..base()
            },
            None,
            None,
        ),
        (
            "running",
            Causes {
                in_progress: true,
                executing: true,
                ..base()
            },
            None,
            None,
        ),
    ];

    for (label, causes, parked, no_room) in higher {
        let called = std::cell::Cell::new(false);
        let _ = causes.status(parked, no_room, || {
            called.set(true);
            Some((1, false, ts))
        });
        assert!(!called.get(), "{label} must not evaluate late closure");
    }

    let called = std::cell::Cell::new(false);
    let late = base().status(None, None, || {
        called.set(true);
        Some((2, false, ts))
    });
    assert!(called.get());
    assert_eq!(
        late,
        Status::Late {
            missed: 2,
            capped: false,
            floor: ts,
        }
    );
}

#[test]
fn no_room_with_trouble_carries_open_status_while_healthy_no_room_does_not() {
    use crate::harness::schedule::catalog::TaskSource::Config;

    let now_ts: Timestamp = "2026-06-15T12:30:00Z".parse().unwrap();
    let now = now_ts.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let old = now_ts - jiff::SignedDuration::from_hours(3);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let task = shell_task("job", &root, Config, |e| {
        e.cron = Some("0 * * * *".into());
    });
    let empty = TaskRecords::default();

    let healthy = RoomReader::new(&root, None, None, &empty, false, &now).evaluate(
        "job",
        &task,
        TaskInput::<()>::default_empty(),
    );
    assert_eq!(healthy.status, Status::NoRoom(NoRoomKind::Clock));
    assert_eq!(healthy.attention, None);
    assert_eq!(healthy.open_status, None);

    let strike_recs = records_for("job", Config, &root, |r| {
        r.arming = Some(arming(false, Some(old), None, Some(3)));
    });
    let disabled = RoomReader::new(&root, None, None, &strike_recs, false, &now).evaluate(
        "job",
        &task,
        TaskInput::<()>::default_empty(),
    );
    assert_eq!(disabled.status, Status::NoRoom(NoRoomKind::Clock));
    assert!(matches!(disabled.attention, Some((Attention::Strikes, _))));
    assert!(matches!(
        disabled.open_status,
        Some(Status::Disabled { strikes: 3, .. })
    ));

    let fail = failed_stats("job", old, None);
    let failing = RoomReader::new(&root, None, None, &empty, false, &now).evaluate(
        "job",
        &task,
        TaskInput {
            stats: Some(&fail),
            lock: None::<()>,
        },
    );
    assert_eq!(failing.status, Status::NoRoom(NoRoomKind::Clock));
    assert!(matches!(failing.attention, Some((Attention::Failing, _))));
    assert!(matches!(failing.open_status, Some(Status::Failing(_))));
}
