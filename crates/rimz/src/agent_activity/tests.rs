use super::*;
use crate::ids::WorkspaceId;
use tempfile::TempDir;

fn runtime() -> (TempDir, RuntimePaths) {
    let dir = TempDir::new().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime");
    (dir, runtime)
}

#[test]
fn touch_then_read_round_trips_the_identity() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
    let record = read_direct(&runtime, "claude", "sess-1").expect("touch");
    assert_eq!(record.kind, "claude");
    assert_eq!(record.agent_id, "sess-1");
    assert_eq!(record.repeat, None);
}

#[test]
fn touch_records_observation_time() {
    let (_dir, runtime) = runtime();
    let observed_at: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
    touch(
        &runtime,
        "codex",
        "child",
        ToolRun::Call {
            tool: "Bash",
            digest: "same",
        },
        true,
        observed_at,
    )
    .unwrap();
    let record = read_direct(&runtime, "codex", "child").unwrap();
    assert_eq!(record.at, observed_at);
    assert_eq!(record.tool_at, Some(observed_at));
    assert_eq!(record.repeat.unwrap().since, observed_at);
}

#[test]
fn touch_clocks_do_not_regress_on_out_of_order_observations() {
    let (_dir, runtime) = runtime();
    let newer: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
    let older = newer - std::time::Duration::from_secs(1);
    let call = ToolRun::Call {
        tool: "Bash",
        digest: "same",
    };
    touch(&runtime, "codex", "child", call, true, newer).unwrap();
    touch_tool_clock(&runtime, "codex", "child", older).unwrap();
    let record = read_direct(&runtime, "codex", "child").unwrap();
    assert_eq!(record.tool_at, Some(newer));
    assert_eq!(record.at, newer);
    touch(&runtime, "codex", "child", call, true, older).unwrap();
    let record = read_direct(&runtime, "codex", "child").unwrap();
    assert_eq!(record.at, newer);
    assert_eq!(record.tool_at, Some(newer));
    assert_eq!(record.repeat.unwrap().count, 2);
    touch(&runtime, "codex", "child", ToolRun::Reset, false, older).unwrap();
    let record = read_direct(&runtime, "codex", "child").unwrap();
    assert_eq!(record.at, newer);
    assert_eq!(record.tool_at, Some(newer));
    assert_eq!(record.repeat, None);
}

#[test]
fn pre_tool_clock_records_observation_time() {
    let (_dir, runtime) = runtime();
    let observed_at: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
    touch(
        &runtime,
        "codex",
        "child",
        ToolRun::Reset,
        false,
        observed_at,
    )
    .unwrap();
    let tool_at = observed_at + std::time::Duration::from_secs(1);
    touch_tool_clock(&runtime, "codex", "child", tool_at).unwrap();
    let record = read_direct(&runtime, "codex", "child").unwrap();
    assert_eq!(record.tool_at, Some(tool_at));
    assert_eq!(record.at, observed_at);
    touch_tool_clock(&runtime, "codex", "child", observed_at).unwrap();
    assert_eq!(
        read_direct(&runtime, "codex", "child").unwrap().tool_at,
        Some(tool_at)
    );
}

#[test]
fn tool_run_extends_restarts_and_resets() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    let call = ToolRun::Call {
        tool: "Bash",
        digest: "same",
    };
    assert_eq!(
        touch(&runtime, "claude", "sess-1", call, true, at).unwrap(),
        1
    );
    assert_eq!(
        touch(&runtime, "claude", "sess-1", call, true, at).unwrap(),
        2
    );
    let tool_at = read_direct(&runtime, "claude", "sess-1").unwrap().tool_at;
    assert!(tool_at.is_some());
    let repeated = read_direct(&runtime, "claude", "sess-1")
        .unwrap()
        .repeat
        .unwrap();
    assert_eq!(repeated.tool, "Bash");
    assert_eq!(repeated.digest, "same");
    assert_eq!(repeated.count, 2);

    assert_eq!(
        touch(
            &runtime,
            "claude",
            "sess-1",
            ToolRun::Call {
                tool: "Read",
                digest: "different",
            },
            true,
            at,
        )
        .unwrap(),
        1
    );
    let restarted = read_direct(&runtime, "claude", "sess-1")
        .unwrap()
        .repeat
        .unwrap();
    assert_eq!(restarted.tool, "Read");
    assert_eq!(restarted.count, 1);

    assert_eq!(
        touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).unwrap(),
        0
    );
    assert_eq!(
        read_direct(&runtime, "claude", "sess-1").unwrap().repeat,
        None
    );
    assert!(read_direct(&runtime, "claude", "sess-1").unwrap().tool_at >= tool_at);
}

#[test]
fn pre_tool_clock_keeps_the_repeated_tool_run_and_activity() {
    let (_dir, runtime) = runtime();
    let call = ToolRun::Call {
        tool: "Bash",
        digest: "same",
    };
    touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
    assert_eq!(
        read_direct(&runtime, "claude", "sess-1"),
        None,
        "no prior touch to carry"
    );
    for expected in 1..=3 {
        touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
        assert_eq!(
            touch(&runtime, "claude", "sess-1", call, true, Timestamp::now()).unwrap(),
            expected
        );
    }
    let post = read_direct(&runtime, "claude", "sess-1").unwrap();
    touch_tool_clock(&runtime, "claude", "sess-1", Timestamp::now()).unwrap();
    let pre = read_direct(&runtime, "claude", "sess-1").unwrap();
    assert_eq!((pre.at, pre.repeat), (post.at, post.repeat));
    assert!(pre.tool_at > post.tool_at);
}

#[test]
fn anonymous_tool_clock_survives_stop_and_legacy_records() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, true, at).unwrap();
    let tool = read_direct(&runtime, "claude", "sess-1").unwrap();
    assert_eq!(tool.tool_at, Some(tool.at));
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).unwrap();
    assert_eq!(
        read_direct(&runtime, "claude", "sess-1").unwrap().tool_at,
        tool.tool_at
    );
    let legacy: AgentActivity = serde_json::from_str(
        r#"{"kind":"claude","agent_id":"sess-1","at":"2026-05-30T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(legacy.tool_at, None);
}

#[test]
fn legacy_posture_fields_are_ignored() {
    let (_dir, runtime) = runtime();
    std::fs::create_dir_all(&runtime.agent_activity_dir).expect("create activity dir");
    std::fs::write(
        activity_path(&runtime, "claude", "sess-1"),
        br#"{"kind":"claude","agent_id":"sess-1","at":"2026-05-30T00:00:00Z","plan_mode":true,"posture":"plan"}"#,
    )
    .expect("write legacy record");
    let record = read_direct(&runtime, "claude", "sess-1").expect("legacy record");
    assert_eq!(record.kind, "claude");
    assert_eq!(record.agent_id, "sess-1");
    assert_eq!(record.repeat, None);
}

#[test]
fn touch_overwrites_in_place_per_identity() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch");
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, at).expect("touch again");
    assert_eq!(
        std::fs::read_dir(&runtime.agent_activity_dir)
            .expect("read activity dir")
            .count(),
        1
    );
    touch(&runtime, "codex", "sess-1", ToolRun::Reset, false, at).expect("touch codex");
    assert_eq!(
        std::fs::read_dir(&runtime.agent_activity_dir)
            .expect("read activity dir")
            .count(),
        2
    );
}

#[test]
fn read_for_keys_reads_only_requested_identities() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    touch(&runtime, "claude", "sess-live", ToolRun::Reset, false, at).expect("touch live");
    touch(&runtime, "claude", "sess-stale", ToolRun::Reset, false, at).expect("touch stale");
    touch(&runtime, "codex", "sess-stale", ToolRun::Reset, false, at).expect("touch other stale");

    let all = read_for_keys(&runtime, [("claude", "sess-live")]);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].kind, "claude");
    assert_eq!(all[0].agent_id, "sess-live");
}

#[test]
fn keyed_read_serves_an_unchanged_stat_from_cache() {
    let (_dir, runtime) = runtime();
    let t1 = Timestamp::from_second(1_700_000_100).unwrap();
    let t2 = Timestamp::from_second(1_700_000_200).unwrap();
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, t1).expect("touch");
    let first = read_for_keys(&runtime, [("claude", "sess-1")]);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].at, t1);

    let path = activity_path(&runtime, "claude", "sess-1");
    let bytes = std::fs::read(&path).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let swapped = String::from_utf8(bytes)
        .unwrap()
        .replace(&t1.to_string(), &t2.to_string());
    std::fs::write(&path, swapped).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(mtime).unwrap();
    drop(f);
    let cached = read_for_keys(&runtime, [("claude", "sess-1")]);
    assert_eq!(
        cached[0].at, t1,
        "an unchanged file stamp serves the cached parse — one stat, no read"
    );

    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(mtime + std::time::Duration::from_secs(3))
        .unwrap();
    drop(f);
    let fresh = read_for_keys(&runtime, [("claude", "sess-1")]);
    assert_eq!(fresh[0].at, t2);
}

#[test]
fn keyed_read_sees_an_atomic_rewrite_inside_one_timestamp_tick() {
    let (_dir, runtime) = runtime();
    let path = activity_path(&runtime, "claude", "sess-1");
    touch(
        &runtime,
        "claude",
        "sess-1",
        ToolRun::Reset,
        false,
        Timestamp::from_second(100).unwrap(),
    )
    .expect("first touch");
    read_for_keys(&runtime, [("claude", "sess-1")]);
    let _hold_first_inode = std::fs::File::open(&path).unwrap();
    let first = std::fs::metadata(&path).unwrap();

    touch(
        &runtime,
        "claude",
        "sess-1",
        ToolRun::Reset,
        false,
        Timestamp::from_second(101).unwrap(),
    )
    .expect("second touch");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), first.len());
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(first.modified().unwrap()).unwrap();
    drop(f);
    let second = std::fs::metadata(&path).unwrap();
    assert_eq!(
        (second.modified().unwrap(), second.len()),
        (first.modified().unwrap(), first.len()),
        "the rewrite forges the cached (mtime, len), as two writes inside one tick do"
    );

    let reread = read_for_keys(&runtime, [("claude", "sess-1")]);
    assert_eq!(
        reread[0].at,
        Timestamp::from_second(101).unwrap(),
        "the replacement's new inode invalidates the cached parse"
    );
}

#[test]
fn keyed_read_prunes_cache_entries_for_keys_no_longer_queried() {
    let (_dir, runtime) = runtime();
    let t1 = Timestamp::from_second(1_700_000_100).unwrap();
    let t2 = Timestamp::from_second(1_700_000_200).unwrap();
    touch(&runtime, "claude", "sess-dead", ToolRun::Reset, false, t1).expect("touch dead");
    touch(&runtime, "claude", "sess-live", ToolRun::Reset, false, t1).expect("touch live");
    read_for_keys(&runtime, [("claude", "sess-dead"), ("claude", "sess-live")]);
    read_for_keys(&runtime, [("claude", "sess-live")]);

    let path = activity_path(&runtime, "claude", "sess-dead");
    let bytes = std::fs::read(&path).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let swapped = String::from_utf8(bytes)
        .unwrap()
        .replace(&t1.to_string(), &t2.to_string());
    std::fs::write(&path, swapped).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(mtime).unwrap();
    drop(f);

    let reread = read_for_keys(&runtime, [("claude", "sess-dead")]);
    assert_eq!(
        reread[0].at, t2,
        "the pruned key re-parses from disk instead of serving the stale cache"
    );
}

#[test]
fn absent_dir_reads_empty() {
    let (_dir, runtime) = runtime();
    assert!(read_for_keys(&runtime, [("claude", "sess-1")]).is_empty());
}

#[test]
fn read_direct_bypasses_and_preserves_the_parse_cache() {
    let (_dir, runtime) = runtime();
    assert_eq!(read_direct(&runtime, "claude", "sess-live"), None);

    let t1 = Timestamp::from_second(1_700_000_100).unwrap();
    let t2 = Timestamp::from_second(1_700_000_200).unwrap();
    touch(&runtime, "claude", "sess-live", ToolRun::Reset, true, t1).expect("touch live");
    touch(&runtime, "claude", "sess-other", ToolRun::Reset, true, t1).expect("touch other");
    read_for_keys(
        &runtime,
        [("claude", "sess-live"), ("claude", "sess-other")],
    );

    let live_path = activity_path(&runtime, "claude", "sess-live");
    let live_mtime = std::fs::metadata(&live_path).unwrap().modified().unwrap();
    let live_bytes = std::fs::read_to_string(&live_path)
        .unwrap()
        .replace(&t1.to_string(), &t2.to_string());
    std::fs::write(&live_path, live_bytes).unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&live_path)
        .unwrap();
    f.set_modified(live_mtime).unwrap();
    drop(f);

    let direct = read_direct(&runtime, "claude", "sess-live").expect("direct read");
    assert_eq!(direct.at, t2);
    assert_eq!(direct.tool_at, Some(t2));

    let other_path = activity_path(&runtime, "claude", "sess-other");
    let other_mtime = std::fs::metadata(&other_path).unwrap().modified().unwrap();
    let other_swapped = std::fs::read_to_string(&other_path)
        .unwrap()
        .replace("sess-other", "sess-99999");
    std::fs::write(&other_path, other_swapped).unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&other_path)
        .unwrap();
    f.set_modified(other_mtime).unwrap();
    drop(f);

    let cached_other = read_for_keys(&runtime, [("claude", "sess-other")]);
    assert_eq!(cached_other[0].agent_id, "sess-other");

    assert_eq!(read_direct(&runtime, "claude", "sess-other"), None);
    std::fs::write(&live_path, b"{ not json").unwrap();
    assert_eq!(read_direct(&runtime, "claude", "sess-live"), None);
}

#[test]
fn keyed_read_caches_corrupt_json_at_the_same_stamp() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::now();
    touch(&runtime, "claude", "sess-bad", ToolRun::Reset, false, at).expect("touch");
    let path = activity_path(&runtime, "claude", "sess-bad");
    let valid = std::fs::read(&path).unwrap();
    let mut malformed = valid.clone();
    malformed[0] = b'!';
    std::fs::write(&path, &malformed).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    assert!(read_for_keys(&runtime, [("claude", "sess-bad")]).is_empty());

    std::fs::write(&path, valid).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(mtime).unwrap();
    drop(f);

    assert!(
        read_for_keys(&runtime, [("claude", "sess-bad")]).is_empty(),
        "same-stamp corrupt JSON stays negative-cached"
    );
}

#[test]
fn keyed_read_does_not_cache_transient_io_errors() {
    let (_dir, runtime) = runtime();
    let path = activity_path(&runtime, "claude", "sess-io");
    std::fs::create_dir_all(&path).unwrap();

    assert!(read_for_keys(&runtime, [("claude", "sess-io")]).is_empty());
    assert!(
        !TOUCH_PARSE_CACHE.with_borrow(|cache| cache.contains_key(&path)),
        "a cold file read error must not negative-cache the stamp"
    );

    std::fs::remove_dir(&path).unwrap();
    let at = Timestamp::from_second(1_700_000_100).unwrap();
    touch(&runtime, "claude", "sess-io", ToolRun::Reset, false, at).expect("touch");
    assert_eq!(read_for_keys(&runtime, [("claude", "sess-io")]).len(), 1);

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();

    assert!(read_for_keys(&runtime, [("claude", "sess-io")]).is_empty());
    assert!(
        !TOUCH_PARSE_CACHE.with_borrow(|cache| cache.contains_key(&path)),
        "a file read error must evict stale state without negative-caching the stamp"
    );

    std::fs::remove_dir(&path).unwrap();
    touch(&runtime, "claude", "sess-io", ToolRun::Reset, false, at).expect("touch again");
    let recovered = read_for_keys(&runtime, [("claude", "sess-io")]);
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].at, at);
}

#[test]
fn keyed_read_rejects_record_whose_identity_does_not_match_key() {
    let (_dir, runtime) = runtime();
    let at = Timestamp::from_second(1_700_000_100).unwrap();
    touch(&runtime, "claude", "sess-other", ToolRun::Reset, false, at).expect("touch other");
    touch(
        &runtime,
        "codex",
        "sess-wrong-kind",
        ToolRun::Reset,
        false,
        at,
    )
    .expect("touch codex");

    let wrong_id_path = activity_path(&runtime, "claude", "sess-wrong-id");
    let wrong_id_bytes = std::fs::read(activity_path(&runtime, "claude", "sess-other")).unwrap();
    std::fs::write(&wrong_id_path, &wrong_id_bytes).unwrap();
    assert!(
        read_for_keys(&runtime, [("claude", "sess-wrong-id")]).is_empty(),
        "non-deferred keyed read must reject a mismatched agent_id"
    );
    assert!(
        read_for_keys_with_holds(&runtime, [("claude", "sess-wrong-id", true)]).is_empty(),
        "deferred keyed read must reject a mismatched agent_id"
    );

    let wrong_kind_path = activity_path(&runtime, "claude", "sess-wrong-kind");
    let wrong_kind_bytes =
        std::fs::read(activity_path(&runtime, "codex", "sess-wrong-kind")).unwrap();
    std::fs::write(&wrong_kind_path, &wrong_kind_bytes).unwrap();
    assert!(
        read_for_keys(&runtime, [("claude", "sess-wrong-kind")]).is_empty(),
        "non-deferred keyed read must reject a mismatched kind"
    );
    assert!(
        read_for_keys_with_holds(&runtime, [("claude", "sess-wrong-kind", true)]).is_empty(),
        "deferred keyed read must reject a mismatched kind"
    );
}

#[test]
fn touch_tool_clock_skips_rewrite_when_tool_at_does_not_advance() {
    let (_dir, runtime) = runtime();
    let newer: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
    let older = newer - std::time::Duration::from_secs(1);
    let later = newer + std::time::Duration::from_secs(1);
    touch(&runtime, "claude", "sess-1", ToolRun::Reset, true, newer).expect("touch");

    let path = activity_path(&runtime, "claude", "sess-1");
    let _hold_first_inode = std::fs::File::open(&path).unwrap();
    let stamp = || FileStamp::from_metadata(&std::fs::metadata(&path).expect("metadata"));
    let before = stamp();

    touch_tool_clock(&runtime, "claude", "sess-1", newer).expect("equal tool clock");
    assert_eq!(
        stamp(),
        before,
        "equal observed_at must not rewrite the touch file"
    );

    touch_tool_clock(&runtime, "claude", "sess-1", older).expect("older tool clock");
    assert_eq!(
        stamp(),
        before,
        "older observed_at must not rewrite the touch file"
    );

    touch_tool_clock(&runtime, "claude", "sess-1", later).expect("newer tool clock");
    assert_ne!(
        stamp(),
        before,
        "newer observed_at must rewrite the touch file"
    );
    assert_eq!(
        read_direct(&runtime, "claude", "sess-1")
            .expect("updated record")
            .tool_at,
        Some(later)
    );
}

#[test]
fn touch_new_repeat_since_does_not_regress_on_out_of_order_observations() {
    let (_dir, runtime) = runtime();
    let newer: Timestamp = "2026-10-15T07:23:04.139Z".parse().unwrap();
    let older = newer - std::time::Duration::from_secs(10);

    touch(
        &runtime,
        "claude",
        "sess-1",
        ToolRun::Call {
            tool: "Read",
            digest: "digest-a",
        },
        true,
        newer,
    )
    .expect("newer call");
    touch(
        &runtime,
        "claude",
        "sess-1",
        ToolRun::Call {
            tool: "Edit",
            digest: "digest-b",
        },
        true,
        older,
    )
    .expect("older call with new digest");
    let record = read_direct(&runtime, "claude", "sess-1").expect("record");
    assert_eq!(
        record.repeat.as_ref().map(|repeat| repeat.since),
        Some(newer),
        "new repeat run must not move since backward behind prior.at/prior.repeat.since"
    );

    touch(&runtime, "claude", "sess-1", ToolRun::Reset, false, newer).expect("reset");
    touch(
        &runtime,
        "claude",
        "sess-1",
        ToolRun::Call {
            tool: "Bash",
            digest: "digest-c",
        },
        true,
        older,
    )
    .expect("older call after reset");
    let after_reset = read_direct(&runtime, "claude", "sess-1").expect("record after reset");
    assert_eq!(
        after_reset.repeat.as_ref().map(|repeat| repeat.since),
        Some(newer),
        "new repeat run after reset must not move since backward behind prior.at"
    );
}
