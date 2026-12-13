use super::*;

fn fixture(policy: &str, limit: Option<usize>) -> Env {
    let env = Env::new();
    env.record(&env.project_root);
    let _store = env.store();
    crate::common::room::seed_sidebar_heartbeat(
        &env.runtime_paths(),
        MuxName::Tmux,
        "rimz-test",
        "sidebar",
    );
    write_loop_config(
        &env,
        &format!(
            "[tasks.busy]\nroot={:?}\nargs=['true']\ntimeout='1m'\ncron='0 0 1 1 *'\noverlap={policy:?}\n{}",
            env.project_root,
            limit
                .map(|limit| format!("overlap-limit={limit}\n"))
                .unwrap_or_default()
        ),
    );
    env
}

fn holder(env: &Env) -> std::fs::File {
    hold_loop_run_lock(
        &task_run_lock_path(env, "busy"),
        &RunLockInfo {
            pid: 42_424,
            started_at: Timestamp::now(),
        },
    )
}

fn arrive(env: &Env, from: &str, to: &str) {
    let signal = json!({"name":"trunk.moved", "source":"git", "payload":{"repo":"r", "trunk":"main", "from":from, "to":to}}).to_string();
    loop_ok(env, &["loop", "run", "busy", "--signal-json", &signal]);
}

fn arrive_at(env: &Env, from: &str, to: &str, arrived_at: Timestamp) {
    let signal = json!({"name":"trunk.moved", "source":"git", "payload":{"repo":"r", "trunk":"main", "from":from, "to":to}, "arrived_at":arrived_at}).to_string();
    loop_ok(env, &["loop", "run", "busy", "--signal-json", &signal]);
}

/// Make the first run's check hold until the test writes `allow-exit`.
fn blocking_check(env: &Env) {
    std::fs::write(
        env.project_root.join("check-member.sh"),
        r#"touch check-ready
while ! test -e allow-exit; do sleep 0.025; done
"#,
    )
    .unwrap();
    let check = r#"if mkdir first-check 2>/dev/null; then exec sh check-member.sh; fi"#;
    let path = env.rimz_home().join("loop.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        config.replace(
            "args=['true']\ntimeout='1m'",
            &format!("args=['sh', '-c', {check:?}]\ntimeout='1m'"),
        ),
    )
    .unwrap();
}

/// Fire the run that blocks the task, and wait until its check holds.
fn start_blocker(env: &Env) -> LoopRunRecord {
    arrive(env, "x", "a");
    let fired = fired_record(env, "busy");
    assert_eq!(fired.result, LoopRunResult::Launched, "{fired:?}");
    wait_for_path(&env.project_root.join("check-ready"));
    fired
}

/// Wait until `count` of the task's runs have ended quiet, which a passing check does, and
/// return the last one's row.
fn wait_for_quiet(env: &Env, count: u64) -> LoopRunRecord {
    let deadline = Instant::now() + LOOP_RUNNER_DEADLINE;
    loop {
        match quiet_fires(env, "busy") {
            Some((quiet, last)) if quiet >= count => return last,
            found => assert!(
                Instant::now() < deadline,
                "{found:?} of {count} quiet runs: {:?}",
                read_loop_run_records(env)
            ),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn results(rows: &[LoopRunRecord]) -> Vec<LoopRunResult> {
    rows.iter().map(|row| row.result).collect()
}

#[test]
fn skip_records_an_overlap_naming_the_blocking_run() {
    let env = fixture("skip", None);
    blocking_check(&env);
    let blocker = start_blocker(&env);
    arrive(&env, "a", "b");
    let row = last_loop_record(&env);
    assert_eq!(row.result, LoopRunResult::Overlapped);
    let run = blocker.run_id.as_deref().unwrap();
    assert_eq!(
        row.error.as_deref(),
        Some(format!("run {run} still active — skipped").as_str())
    );
    assert_eq!(
        row.blocking_run
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some(run)
    );
    assert!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    std::fs::write(env.project_root.join("allow-exit"), "").unwrap();
    assert_eq!(
        wait_for_loop_report(&env, "busy").result,
        LoopRunResult::Completed
    );
}

#[test]
fn concurrent_fires_admit_one_run() {
    let env = fixture("skip", None);
    blocking_check(&env);
    let signal = |to: usize| {
        json!({"name":"trunk.moved", "source":"git", "payload":{"repo":"r", "trunk":"main", "from":"x", "to":to.to_string()}}).to_string()
    };
    let fires: Vec<_> = (0..4)
        .map(|to| {
            env.rimz()
                .args(["loop", "run", "busy", "--signal-json", &signal(to)])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for fire in fires {
        let output = fire.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // The admitted fire's run writes no launch row; the three refused fires each write one.
    let rows = read_loop_run_records(&env);
    assert_eq!(results(&rows), [LoopRunResult::Overlapped; 3], "{rows:?}");
    let runs = rimz::store::workflow_run::list(env.store().paths()).unwrap();
    assert_eq!(runs.len(), 1, "one workflow run for four fires: {runs:?}");
    wait_for_path(&env.project_root.join("check-ready"));
    std::fs::write(env.project_root.join("allow-exit"), "").unwrap();
    wait_for_quiet(&env, 1);
    let starts = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None)
        .iter()
        .map(|record| serde_json::to_value(record).unwrap())
        .filter(|assist| assist["assist"] == "workflow_start")
        .count();
    assert_eq!(
        starts, 0,
        "the admitted run is quiet, so it records no start"
    );
}

/// A settle pass that read a refused fire's mark before the fire withdrew it writes nothing for
/// that fire: its overlap is its one row, and no strike moves.
#[test]
fn a_settle_pass_leaves_a_fire_that_withdrew_its_mark_alone() {
    let env = fixture("skip", None);
    blocking_check(&env);
    start_blocker(&env);
    let opened = crate::common::DeliveryRendezvous::new(&env, "after-open");
    let signal = json!({"name":"trunk.moved", "source":"git", "payload":{"repo":"r", "trunk":"main", "from":"a", "to":"b"}}).to_string();
    let refused = env
        .rimz()
        .args(["loop", "run", "busy", "--signal-json", &signal])
        .env("RIMZ_TEST_LOOP_AFTER_OPEN_FIRE", &opened.path)
        .spawn()
        .unwrap();
    let mut release_fire = opened.arrive();
    let read = crate::common::DeliveryRendezvous::new(&env, "marks-read");
    let settle = env
        .rimz()
        .args(["loop", "settle"])
        .env("RIMZ_TEST_LOOP_SETTLE_AFTER_MARKS", &read.path)
        .spawn()
        .unwrap();
    let mut release_settle = read.arrive();
    release_fire.write_all(&[1]).unwrap();
    assert!(refused.wait_with_output().unwrap().status.success());
    release_settle.write_all(&[1]).unwrap();
    assert!(settle.wait_with_output().unwrap().status.success());
    let rows = read_loop_run_records(&env);
    assert_eq!(results(&rows), [LoopRunResult::Overlapped], "{rows:?}");
    assert_eq!(read_loop_strikes(&env).get(&machine_task_key("busy")), None);
    std::fs::write(env.project_root.join("allow-exit"), "").unwrap();
    wait_for_quiet(&env, 1);
}

/// Each fire of a command task whose checkout is gone is one failed fire: the next one finds no
/// open mark to settle as a second, and `once-per-checkout` does not remember it.
#[test]
fn a_fire_whose_checkout_is_gone_strikes_once() {
    let signal = json!({"name":"trunk.moved", "source":"git", "payload":{"repo":"r", "trunk":"main", "from":"a", "to":"b"}}).to_string();
    let outcomes = [false, true].map(|once| {
        let env = fixture("skip", None);
        let gone = env.home_root.join("gone");
        let path = env.rimz_home().join("loop.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            path,
            format!("{config}dir={gone:?}\nonce-per-checkout={once}\n"),
        )
        .unwrap();
        for _ in 0..2 {
            env.rimz()
                .args(["loop", "run", "busy", "--signal-json", &signal])
                .output()
                .unwrap();
            loop_ok(&env, &["loop", "settle"]);
        }
        let errors: Vec<_> = read_loop_run_records(&env)
            .into_iter()
            .map(|row| (row.result, row.error.unwrap_or_default()))
            .collect();
        let strikes = read_loop_strikes(&env)
            .get(&machine_task_key("busy"))
            .copied();
        (once, errors, strikes, gone)
    });
    let expected = outcomes.clone().map(|(once, _, _, gone)| {
        let error = format!(
            "task checkout {}: No such file or directory (os error 2)",
            gone.display()
        );
        let row = (LoopRunResult::Errored, error);
        (once, vec![row.clone(), row], Some(2), gone)
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn replace_cancels_and_starts_only_once_the_blocker_is_terminal() {
    let env = fixture("replace", None);
    let config_path = env.rimz_home().join("loop.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("{config}\nmax-strikes=1\n")).unwrap();
    blocking_check(&env);
    let blocker = start_blocker(&env);
    arrive(&env, "a", "b");
    // The detached cancel appends the blocker's row whenever it lands, so read by position.
    let row = read_loop_run_records(&env).swap_remove(0);
    assert_eq!(row.result, LoopRunResult::Deferred);
    assert!(
        row.error
            .as_deref()
            .unwrap()
            .ends_with("still active — canceling it for this trigger"),
        "{row:?}"
    );
    assert_eq!(
        row.blocking_run.as_ref().map(ToString::to_string),
        blocker.run_id,
        "a deferred replace names the run it cancels"
    );
    // The replacement's passing check is a quiet run, which its summary row stands for.
    let replacement = wait_for_quiet(&env, 1);
    let rows = read_loop_run_records(&env);
    assert_eq!(
        results(&rows),
        [LoopRunResult::Deferred, LoopRunResult::Canceled],
        "{rows:?}"
    );
    assert_eq!(rows[1].run_id, blocker.run_id);
    assert_eq!(replacement.signal.as_ref().unwrap().payload["to"], "b");
    let id = blocker.run_id.as_deref().unwrap().parse().unwrap();
    let old = rimz::store::workflow_run::load(&run_paths(&env, &env.project_root, &id))
        .unwrap()
        .unwrap();
    let ended = old.ended.as_ref().expect("the blocker ended");
    assert_eq!(ended.ending, rimz::store::workflow_run::Ending::Canceled);
    // A report row's `at` is its run's end and its duration runs from the run's creation, in
    // whole milliseconds, so this start is at most 1 ms after the true one.
    let started = replacement
        .at
        .checked_sub(jiff::SignedDuration::from_millis(
            replacement.duration_ms.unwrap() as i64,
        ))
        .unwrap();
    assert!(
        ended.at <= started,
        "the replacement started before its blocker ended: {old:?} {replacement:?}"
    );
    assert!(
        read_loop_strikes(&env).is_empty(),
        "a replaced run is canceled, which never strikes, even at max-strikes=1"
    );
}

#[test]
fn stop_cancels_the_run_and_its_report_drains_the_waiting_trigger() {
    let env = fixture("coalesce", None);
    blocking_check(&env);
    let blocker = start_blocker(&env);
    arrive(&env, "a", "b");
    assert_eq!(last_loop_record(&env).result, LoopRunResult::Deferred);
    let output = loop_ok(&env, &["loop", "stop", "busy"]);
    assert!(
        output.contains(blocker.run_id.as_deref().unwrap()),
        "{output}"
    );
    let drained = wait_for_quiet(&env, 1);
    let rows = read_loop_run_records(&env);
    assert_eq!(
        results(&rows),
        [LoopRunResult::Deferred, LoopRunResult::Canceled],
        "{rows:?}"
    );
    assert_eq!(drained.signal.as_ref().unwrap().payload["to"], "b");
}

#[test]
fn workflow_cancel_collects_the_run_it_ends_before_it_returns() {
    let env = fixture("skip", None);
    blocking_check(&env);
    let blocker = start_blocker(&env);
    let run = blocker.run_id.clone().unwrap();
    loop_ok(&env, &["workflow", "cancel", &run]);
    let rows = read_loop_run_records(&env);
    assert_eq!(
        rows.iter()
            .filter(|row| row.run_id.as_deref() == Some(run.as_str()))
            .map(|row| row.result)
            .collect::<Vec<_>>(),
        [LoopRunResult::Canceled],
        "{rows:?}"
    );
    std::fs::write(env.project_root.join("allow-exit"), "").unwrap();
}

#[test]
fn a_queue_drains_each_trigger_in_turn_and_refuses_past_its_limit() {
    let env = fixture("queue", Some(2));
    blocking_check(&env);
    let blocker = start_blocker(&env);
    for (from, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
        arrive(&env, from, to);
    }
    let rows = read_loop_run_records(&env);
    assert_eq!(
        results(&rows),
        [
            LoopRunResult::Deferred,
            LoopRunResult::Deferred,
            LoopRunResult::Overlapped,
        ]
    );
    let run = blocker.run_id.as_deref().unwrap();
    assert_eq!(
        rows[2].error.as_deref(),
        Some(format!("run {run} still active — queue full (2/2), skipped").as_str())
    );
    std::fs::write(env.project_root.join("allow-exit"), "").unwrap();
    // The blocker and both drained runs pass quiet; the queue serves `b` and then `c`, so the
    // last quiet run is `c`'s, and no run logs a row.
    let last = wait_for_quiet(&env, 3);
    assert_eq!(last.signal.as_ref().unwrap().payload["to"], "c");
    assert_eq!(read_loop_run_records(&env).len(), 3);
}

fn show(env: &Env, name: &str) -> serde_json::Value {
    serde_json::from_str(&loop_ok(env, &["loop", "show", name, "--json"])).unwrap()
}

#[test]
fn coalesce_records_each_arrival_and_drains_the_merged_newest_trigger() {
    let env = fixture("coalesce", None);
    let lock = holder(&env);
    arrive(&env, "a", "b");
    arrive(&env, "b", "c");
    let records = read_loop_run_records(&env);
    assert_eq!(
        records
            .iter()
            .map(|row| row.result.label())
            .collect::<Vec<_>>(),
        ["deferred", "deferred"]
    );
    let text = loop_ok(&env, &["loop", "show", "busy"]);
    assert!(
        text.contains("  2 fires waiting · one run follows when the active run ends\n"),
        "{text}"
    );
    let backlog = &show(&env, "busy")["backlog"];
    assert_eq!(backlog["policy"], "coalesce");
    assert!(backlog["limit"].is_null());
    assert!(backlog["stopping"].is_null());
    assert_eq!(backlog["triggers"][0]["signal"]["payload"]["from"], "a");
    assert_eq!(backlog["triggers"][0]["signal"]["payload"]["to"], "c");
    assert_eq!(backlog["triggers"][0]["absorbed"], 1);
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    assert_eq!(
        read_loop_run_records(&env).len(),
        2,
        "busy drainer writes no row"
    );
    lock.unlock().unwrap();
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    assert_eq!(
        wait_for_loop_report(&env, "busy").result,
        LoopRunResult::Completed
    );
    let rows = read_loop_run_records(&env);
    assert_eq!(rows.len(), 2, "the served run is quiet: {rows:?}");
    let served = wait_for_quiet(&env, 1);
    assert_eq!(served.absorbed, 1);
    assert_eq!(
        serde_json::to_value(&served.signal).unwrap(),
        backlog["triggers"][0]["signal"]
    );
    assert!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    assert_eq!(
        read_loop_run_records(&env).len(),
        2,
        "empty drainer writes no row"
    );
}

#[test]
fn coalesce_drains_the_latest_fired_signal_when_runners_arrive_backwards() {
    let env = fixture("coalesce", None);
    let lock = holder(&env);
    arrive_at(&env, "b", "c", Timestamp::from_second(2).unwrap());
    arrive_at(&env, "a", "b", Timestamp::from_second(1).unwrap());
    lock.unlock().unwrap();
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    let record = fired_record(&env, "busy");
    assert_eq!(record.absorbed, 1);
    assert_eq!(
        record.signal.unwrap().payload,
        *json!({"repo":"r", "trunk":"main", "from":"a", "to":"c"})
            .as_object()
            .unwrap()
    );
}

#[test]
fn queue_drains_in_firing_order_when_runners_arrive_backwards() {
    let env = fixture("queue", None);
    let lock = holder(&env);
    arrive_at(&env, "b", "c", Timestamp::from_second(2).unwrap());
    arrive_at(&env, "a", "b", Timestamp::from_second(1).unwrap());
    lock.unlock().unwrap();
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    // Each drained run's collection starts the next, so `c`, fired last, runs last.
    let last = wait_for_quiet(&env, 2);
    assert_eq!(last.signal.as_ref().unwrap().payload["to"], "c");
    assert_eq!(last.absorbed, 0);
}

#[test]
fn queue_is_fifo_full_is_overlapped_and_release_starts_the_next_process() {
    let env = fixture("queue", Some(2));
    let lock = holder(&env);
    for (from, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
        arrive(&env, from, to);
    }
    let records = read_loop_run_records(&env);
    assert_eq!(
        records
            .iter()
            .map(|row| row.result.label())
            .collect::<Vec<_>>(),
        ["deferred", "deferred", "overlapped"]
    );
    assert!(
        records[2]
            .error
            .as_deref()
            .unwrap()
            .contains("queue full (2/2), skipped")
    );
    let text = loop_ok(&env, &["loop", "show", "busy"]);
    assert!(
        text.contains("  2 fires queued (limit 2) · each runs in turn when the active run ends\n"),
        "{text}"
    );
    let value = show(&env, "busy");
    assert_eq!(value["backlog"]["limit"], 2);
    lock.unlock().unwrap();
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    let last = wait_for_quiet(&env, 2);
    assert_eq!(last.signal.as_ref().unwrap().payload["to"], "c");
    assert_eq!(read_loop_run_records(&env).len(), 3);
    assert!(
        serde_json::to_value(&records[0])
            .unwrap()
            .get("absorbed")
            .is_none()
    );
    assert!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn fresh_arrival_reconciles_waiting_triggers_and_manual_overlap_never_enqueues() {
    let env = fixture("coalesce", None);
    let lock = holder(&env);
    arrive(&env, "a", "b");
    assert_eq!(last_loop_record(&env).result.label(), "deferred");
    let text = loop_ok(&env, &["loop", "fire", "busy"]);
    assert!(
        text.contains("stop it with `rimz loop stop busy`"),
        "{text}"
    );
    assert_eq!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    lock.unlock().unwrap();
    let before = run_mark(&env, "busy");
    arrive(&env, "b", "c");
    let record = fired_record(&env, "busy");
    let payload = json!({"repo":"r", "trunk":"main", "from":"a", "to":"c"});
    assert_eq!(
        record.signal.unwrap().payload,
        *payload.as_object().unwrap()
    );
    // The served run is quiet; its summary row keeps the fire's facts.
    let served = wait_for_loop_report_after(&env, "busy", before);
    assert_eq!(served.absorbed, 1, "{served:?}");
    assert_eq!(
        serde_json::to_value(&served.signal.unwrap().payload).unwrap(),
        payload
    );
}

#[test]
fn drain_drops_a_task_removed_by_hand_edit_without_a_row() {
    let env = fixture("coalesce", None);
    write_loop_config(&env, "");
    assert_unrunnable_drain_discards_backlog(&env);
}

#[test]
fn drain_drops_a_task_broken_by_hand_edit_without_a_row() {
    let env = fixture("coalesce", None);
    write_loop_config(
        &env,
        &format!(
            "[tasks.busy]\nroot={:?}\nargs=['true']\ntimeout='1m'\nfire-at='2030-01-01T00:00:00Z'\noverlap='coalesce'\n",
            env.project_root
        ),
    );
    assert_unrunnable_drain_discards_backlog(&env);
}

#[test]
fn drain_drops_definitions_that_cannot_enqueue_without_a_row() {
    for definition in [
        "args=['true']\ntimeout='1m'\ncron='0 * * * *'",
        "args=['true']\ntimeout='1m'\ncron='0 * * * *'\noverlap='skip'",
        "agent='claude'\nprompt='work'\ncron='0 * * * *'\nstay=true\neach-worktree=true",
        "args=['true']\ntimeout='1m'\nwhen=['pr=merged']",
        "wait={kind='claude',session='s',handle='@claude'}\ncron='0 * * * *'\nprompt='work'",
        "workflow='missing'\ncron='0 * * * *'",
        "args=['true']\ntimeout='1m'",
    ] {
        let env = fixture("coalesce", None);
        write_loop_config(
            &env,
            &format!("[tasks.busy]\nroot={:?}\n{definition}\n", env.project_root),
        );
        assert_unrunnable_drain_discards_backlog(&env);
    }
}

fn assert_unrunnable_drain_discards_backlog(env: &Env) {
    use rimz::harness::schedule::backlog;

    let paths = env.store().paths().clone();
    let now = Timestamp::now();
    let waiting = json!({
        "triggers": [
            {"arrived_at": now, "signal": null, "absorbed": 0},
            {"arrived_at": now, "signal": null, "absorbed": 0}
        ],
        "stopping": {"pid": 42_424, "started_at": now, "cause": "replace"}
    });
    let path = paths.root.join("records/loop-backlog.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_vec(&json!({
            "version": 1,
            "tasks": {"busy": waiting, "other": waiting}
        }))
        .unwrap(),
    )
    .unwrap();
    let output = env
        .rimz()
        .arg("--root")
        .arg(&env.project_root)
        .args(["loop", "run", "busy", "--drain"])
        .current_dir(&env.home_root)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "an unrunnable drain must discard its backlog and exit 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(read_loop_run_records(env).is_empty(), "drop writes no row");
    let remaining = backlog::load(&paths).unwrap();
    assert!(!remaining.tasks.contains_key("busy"));
    assert_eq!(remaining.tasks.len(), 1, "other task backlogs must survive");
    assert_eq!(
        serde_json::to_value(&remaining.tasks["other"]).unwrap(),
        waiting
    );
}

#[test]
fn paused_drain_drops_triggers_without_a_row() {
    let env = fixture("queue", Some(2));
    let lock = holder(&env);
    arrive(&env, "a", "b");
    arrive(&env, "b", "c");
    assert_eq!(last_loop_record(&env).result.label(), "deferred");
    loop_ok(&env, &["loop", "pause", "busy", "--for", "1h"]);
    lock.unlock().unwrap();
    loop_ok(&env, &["loop", "run", "busy", "--drain"]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !show(&env, "busy")["backlog"]["triggers"]
        .as_array()
        .unwrap()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "paused backlog did not drain");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(read_loop_run_records(&env).len(), 2);
}

#[test]
fn catalog_rename_moves_backlog_and_redefinition_and_removal_clear_it() {
    for operation in ["rename", "replace", "remove"] {
        let env = fixture("coalesce", None);
        let lock = holder(&env);
        arrive(&env, "a", "b");
        assert_eq!(last_loop_record(&env).result.label(), "deferred");
        match operation {
            "rename" => {
                loop_ok(&env, &["loop", "rename", "busy", "renamed"]);
                assert_eq!(
                    show(&env, "renamed")["backlog"]["triggers"]
                        .as_array()
                        .unwrap()
                        .len(),
                    1
                );
            }
            "replace" => {
                loop_ok(
                    &env,
                    &[
                        "loop",
                        "add",
                        "busy",
                        "--cron",
                        "0 * * * *",
                        "--overlap",
                        "coalesce",
                        "--",
                        "true",
                    ],
                );
                assert!(
                    show(&env, "busy")["backlog"]["triggers"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                );
            }
            _ => {
                loop_ok(&env, &["loop", "remove", "busy"]);
            }
        }
        assert!(
            !rimz::harness::schedule::backlog::load(env.store().paths())
                .unwrap()
                .tasks
                .contains_key("busy")
        );
        lock.unlock().unwrap();
    }
}

#[test]
fn overlap_flags_persist_for_machine_and_project_tasks() {
    for project in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let mut flags = vec![
            "loop",
            "add",
            "busy",
            "--cron",
            "0 * * * *",
            "--overlap",
            "queue",
            "--overlap-limit",
            "3",
            "--",
            "true",
        ];
        if project {
            flags.push("--project");
        }
        let output = env.rimz().args(&flags).output().unwrap();
        assert!(
            output.status.success(),
            "overlap flags must be accepted: {output:?}"
        );
        let entry = &show(&env, "busy")["entry"];
        assert_eq!(entry["overlap"], "queue");
        assert_eq!(entry["overlap-limit"], 3);
    }
}

#[test]
fn add_refuses_overlap_on_unsupported_shapes_and_invalid_limits() {
    let env = Env::new();
    // A repeating condition task overlaps on its live run.
    loop_ok(
        &env,
        &[
            "loop",
            "add",
            "when",
            "--overlap",
            "coalesce",
            "--when",
            "team.stage=Done",
            "--repeat",
            "--",
            "true",
        ],
    );
    let output = env
        .rimz()
        .args([
            "loop",
            "add",
            "busy",
            "--overlap",
            "coalesce",
            "--at",
            "07:00",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("--overlap") && error.contains("one-shot"),
        "{error}"
    );
    for (flags, reason) in [
        (vec!["--overlap-limit", "2"], "queue"),
        (
            vec!["--overlap", "queue", "--overlap-limit", "0"],
            "at least 1",
        ),
    ] {
        let output = env
            .rimz()
            .args(
                [
                    vec!["loop", "add", "busy", "--cron", "0 * * * *"],
                    flags,
                    vec!["--", "true"],
                ]
                .concat(),
            )
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("--overlap-limit") && error.contains(reason),
            "{error}"
        );
    }
}

#[test]
fn loaded_machine_and_project_tasks_refuse_invalid_overlap_fields() {
    for project in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let fields = "[tasks.busy]\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'\noverlap='coalesce'\noverlap-limit=2\n";
        if project {
            std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
            std::fs::write(env.project_root.join(".rimz/config.toml"), fields).unwrap();
        } else {
            write_loop_config(&env, &format!("{fields}root={:?}\n", env.project_root));
        }
        let text = loop_ok(&env, &["loop", "show", "busy"]);
        assert!(
            text.contains("overlap-limit") && text.contains("queue"),
            "{text}"
        );
    }
    let side_by_side = "`allow` needs fires that run side by side";
    for (row, reason) in [
        (
            "args=['true']\ntimeout='1m'",
            format!("{side_by_side}, and a shell task holds one unfinished run per checkout"),
        ),
        (
            "kind='workflow'\ntarget='smoke'",
            format!("{side_by_side}, and a workflow task holds one unfinished run per checkout"),
        ),
        (
            "kind='team'\ntarget='forge'",
            format!("{side_by_side}, and a team task's fires launch the same team into one lane"),
        ),
        (
            "kind='agent'\ntarget='claude'\nonce-per-checkout=true",
            "`allow` launches later fires beside earlier ones, and `once-per-checkout` starts \
             nothing more in a checkout this task launched in"
                .to_owned(),
        ),
    ] {
        for project in [false, true] {
            let env = Env::new();
            env.record(&env.project_root);
            let fields = format!("[tasks.busy]\n{row}\ncron='0 * * * *'\noverlap='allow'\n");
            if project {
                std::fs::create_dir_all(env.project_root.join(".rimz")).unwrap();
                std::fs::write(env.project_root.join(".rimz/config.toml"), fields).unwrap();
            } else {
                write_loop_config(&env, &format!("{fields}root={:?}\n", env.project_root));
            }
            let text = loop_ok(&env, &["loop", "show", "busy"]);
            assert!(
                text.contains(&format!("loop task `busy` sets `overlap`; {reason}")),
                "{row}: {text}"
            );
            let fired = env.rimz().args(["loop", "fire", "busy"]).output().unwrap();
            assert!(!fired.status.success(), "{row}: {fired:?}");
            assert!(
                read_loop_run_records(&env)
                    .iter()
                    .all(|record| record.result != LoopRunResult::Launched),
                "{row}: an invalid row never launches"
            );
        }
    }
}

#[test]
fn drain_leaves_held_project_task_backlog_and_strikes_untouched() {
    let env = fixture("coalesce", None);
    let lock = holder(&env);
    arrive(&env, "a", "b");
    write_loop_config(&env, "");
    let project_config_path = env.project_root.join(".rimz/config.toml");
    let project_config =
        "[tasks.busy]\nargs=['true']\ntimeout='1m'\ncron='0 0 1 1 *'\noverlap='coalesce'\n";
    std::fs::create_dir_all(project_config_path.parent().unwrap()).unwrap();
    std::fs::write(&project_config_path, project_config).unwrap();
    loop_ok(&env, &["loop", "enable", "busy"]);
    let machine = task_records(&env)
        .named(&machine_task_key("busy"))
        .unwrap()
        .0
        .clone();
    let backlog = env
        .state_path_for(&env.project_root)
        .root
        .join("records/loop-backlog.json");
    let mut waiting: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&backlog).unwrap()).unwrap();
    let triggers = waiting["tasks"]
        .as_object_mut()
        .unwrap()
        .remove(machine.as_str())
        .unwrap();
    let project_id = task_id(&env, "busy");
    waiting["tasks"][project_id.as_str()] = triggers;
    std::fs::write(&backlog, serde_json::to_vec(&waiting).unwrap()).unwrap();
    lock.unlock().unwrap();

    for _ in 0..4 {
        let output = env
            .rimz()
            .args(["loop", "run", "busy", "--drain"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "draining a held project task exits cleanly: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let rows = read_loop_run_records(&env);
    assert_eq!(
        rows.len(),
        1,
        "draining a held project task records no error row: {rows:?}"
    );
    let record = task_records(&env)
        .get(&project_id)
        .expect("project task record")
        .clone();
    assert_eq!(record.strikes, 0, "held drain must not record strikes");
    assert!(
        record.arming.as_ref().is_some_and(|arming| arming.enabled),
        "held drain must keep task enabled: {record:?}"
    );
    assert_eq!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "held drain must keep waiting backlog triggers"
    );

    loop_ok(&env, &["trust", "grant", "task:busy"]);
    std::fs::write(&project_config_path, "[tasks.busy\nnot valid toml\n").unwrap();
    let unreadable_drain = env
        .rimz()
        .args(["loop", "run", "busy", "--drain"])
        .output()
        .unwrap();
    assert!(
        unreadable_drain.status.success(),
        "draining an unreadable held project task exits cleanly: {}",
        String::from_utf8_lossy(&unreadable_drain.stderr)
    );
    assert_eq!(
        read_loop_run_records(&env).len(),
        1,
        "unreadable held drain records no error row"
    );
    let waiting_after_unreadable: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&backlog).unwrap()).unwrap();
    assert_eq!(
        waiting_after_unreadable["tasks"][project_id.as_str()]["triggers"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "unreadable held drain must keep waiting backlog triggers"
    );

    std::fs::write(&project_config_path, project_config).unwrap();
    let granted_drain = env
        .rimz()
        .args(["loop", "run", "busy", "--drain"])
        .output()
        .unwrap();
    assert!(
        granted_drain.status.success(),
        "draining after readability and grant succeeds: {}",
        String::from_utf8_lossy(&granted_drain.stderr)
    );
    assert_eq!(
        wait_for_loop_report(&env, "busy").result,
        LoopRunResult::Completed
    );
    let served = wait_for_quiet(&env, 1);
    assert_eq!(served.task, "busy");
    assert_eq!(read_loop_run_records(&env).len(), 1);
    assert!(
        show(&env, "busy")["backlog"]["triggers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
