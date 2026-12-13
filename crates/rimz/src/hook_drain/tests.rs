use super::*;

struct FnApplier<F>(F);

fn fn_applier<F>(f: F) -> FnApplier<F>
where
    F: FnMut(
        &Store,
        &HookIngress,
        FrameClaim,
        &WorkspaceLock,
        Instant,
    ) -> anyhow::Result<HookReply>,
{
    FnApplier(f)
}

impl<F> FrameApplier for FnApplier<F>
where
    F: FnMut(
        &Store,
        &HookIngress,
        FrameClaim,
        &WorkspaceLock,
        Instant,
    ) -> anyhow::Result<HookReply>,
{
    fn apply(
        &mut self,
        store: &Store,
        frame: &HookIngress,
        claim: FrameClaim,
        lifetime: &WorkspaceLock,
        deadline: Instant,
        _control: Option<&mut ControlPoll<'_>>,
    ) -> anyhow::Result<HookReply> {
        (self.0)(store, frame, claim, lifetime, deadline)
    }
}

#[derive(Default)]
struct CountingWriter {
    writes: usize,
    bytes: Vec<u8>,
}

impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn wire_frame_is_encoded_with_one_write() {
    let payload = serde_json::json!({
        "through": 42, "reply_for": "event", "stop": false, "text": "line one\nline two",
    });
    let mut writer = CountingWriter::default();
    write_line(&mut writer, &payload).unwrap();
    assert_eq!(writer.bytes.last(), Some(&b'\n'));
    assert_eq!(
        serde_json::from_slice::<Value>(&writer.bytes).unwrap(),
        payload
    );
    assert_eq!(writer.writes, 1);
}

#[test]
fn serialization_failure_writes_no_partial_frame() {
    let mut writer = CountingWriter::default();
    let invalid = BTreeMap::from([((1, 2), "non-string key")]);
    let result = write_line(&mut writer, &invalid);
    assert!(result.is_err(), "{result:?}");
    assert_eq!((writer.writes, writer.bytes), (0, Vec::new()));
}

fn fixture(prefix_frames: usize) -> (tempfile::TempDir, Store, Vec<(HookIngress, u64)>) {
    use crate::disk::paths::{RuntimePaths, StatePaths};
    use crate::ids::{AgentKind, WorkspaceId};
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(id, dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    for _ in 0..prefix_frames + 4 {
        let frame = HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: EventId::new(),
            ts: "2026-01-01T00:00:00Z".parse().unwrap(),
            source: AgentKind::new_unchecked("codex"),
            event: None,
            payload: "x".repeat(1024),
            cwd: "/tmp/project".into(),
            hook_pid: 1234,
            env: BTreeMap::new(),
        };
        let payload = serde_json::to_string(&frame).unwrap();
        writeln!(
            bytes,
            "{} {:08x} {}",
            payload.len(),
            crc32fast::hash(payload.as_bytes()),
            payload
        )
        .unwrap();
        frames.push((frame, bytes.len() as u64));
    }
    fs::create_dir_all(store.paths().hook_ingress_log.parent().unwrap()).unwrap();
    fs::write(&store.paths().hook_ingress_log, bytes).unwrap();
    let (frame, end) = &frames[prefix_frames - 1];
    let lock = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
    ingress::write_cursor(
        store.paths(),
        &ingress::HookDrainCursor {
            applied: *end,
            claimed: *end,
            applied_event_id: Some(frame.event_id.clone()),
            claimed_event_id: Some(frame.event_id.clone()),
            ..Default::default()
        },
        &lock,
    )
    .unwrap();
    (dir, store, frames.split_off(prefix_frames))
}

#[test]
fn ingress_reads_are_independent_of_applied_prefix() {
    let mut reads = Vec::new();
    for prefix in [1, 4096] {
        let (_dir, store, pending) = fixture(prefix);
        let log_dir = store.paths().hook_ingress_log.parent().unwrap();
        let before = crate::store::event_log::testkit::bytes_read_under(log_dir);
        let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
        let mut drain = DrainState::new(&store);
        let run = DrainContext {
            store: &store,
            lifetime: &lifetime,
            socket: None,
            deadline: None,
        };
        drain
            .drain_with(
                &run,
                None,
                &mut fn_applier(|_, _, _, _, _| Ok(HookReply::Silent)),
                |_, _| Ok(false),
            )
            .unwrap();
        let read = crate::store::event_log::testkit::bytes_read_under(log_dir) - before;
        let frame_bytes = pending[1].1 - pending[0].1;
        assert!(
            read <= frame_bytes * 32,
            "prefix {prefix}: read {read} bytes"
        );
        assert_eq!(
            drain.completed.values().next().unwrap().0,
            pending.last().unwrap().1
        );
        reads.push(read);
    }
    assert!(reads[0].abs_diff(reads[1]) <= 1024, "{reads:?}");
}

#[test]
fn applied_frame_count_advances_per_frame_and_resets_on_truncation() {
    let (_dir, store, pending) = fixture(1);
    {
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(&store.paths().hook_ingress_log)
            .unwrap();
        log.write_all(b"3 deadbeef abc\n").unwrap();
        let lock =
            crate::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock).unwrap();
        let mut after_skip = pending[0].0.clone();
        after_skip.event_id = EventId::new();
        ingress::append(store.paths(), &after_skip, &lock).unwrap();
    }
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let mut counts = Vec::new();
    let run = DrainContext {
        store: &store,
        lifetime: &lifetime,
        socket: None,
        deadline: None,
    };
    DrainState::new(&store)
        .drain_with(
            &run,
            None,
            &mut fn_applier(|_, _, _, _, _| Ok(HookReply::Silent)),
            |_, _| {
                counts.push(ingress::read_cursor(store.paths())?.applied_frames);
                Ok(false)
            },
        )
        .unwrap();
    assert_eq!(
        counts,
        (1..=6).map(Some).collect::<Vec<_>>(),
        "applied and skipped frames each advance the count"
    );
    assert_eq!(
        ingress::read_cursor(store.paths()).unwrap().applied_frames,
        Some(0),
        "truncation resets the count to zero"
    );
}

#[test]
fn crash_redo_is_only_the_in_flight_frame() {
    let mut calls = Vec::new();
    let (_dir, store, pending) = fixture(1);
    let old = LogExtent {
        generation: 9,
        offset: 42,
    };
    {
        let lock = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
        let mut cursor = ingress::read_cursor(store.paths()).unwrap();
        cursor.claimed = pending[0].1;
        cursor.claimed_event_id = Some(pending[0].0.event_id.clone());
        cursor.log_extent_at_claim = old;
        ingress::write_cursor(store.paths(), &cursor, &lock).unwrap();
    }
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let run = DrainContext {
        store: &store,
        lifetime: &lifetime,
        socket: None,
        deadline: None,
    };
    DrainState::new(&store)
        .drain_with(
            &run,
            None,
            &mut fn_applier(|store, _, claim, _, _| {
                let cursor = ingress::read_cursor(store.paths())?;
                calls.push((claim.recover_from(), cursor.log_extent_at_claim));
                Ok(HookReply::Silent)
            }),
            |_, _| Ok(false),
        )
        .unwrap();
    assert_eq!(calls.len(), pending.len());
    assert_eq!(calls[0], (Some(old), old));
    for (recover, extent) in &calls[1..] {
        assert_eq!(*recover, None);
        assert_eq!(
            *extent,
            LogExtent {
                generation: 0,
                offset: 0
            }
        );
    }
}

#[test]
fn other_boot_frames_drop_before_pending_or_claimed_application() {
    let mut calls = 0usize;
    for claimed in [false, true] {
        let (_dir, store, pending) = pending_boot_fixture(Some("other-boot"), 4);
        let earlier_count = claimed.then_some(7);
        if claimed {
            let lock = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
            let cursor = ingress::HookDrainCursor {
                claimed: pending[0].1,
                claimed_event_id: Some(pending[0].0.event_id.clone()),
                applied_frames: earlier_count,
                ..Default::default()
            };
            ingress::write_cursor(store.paths(), &cursor, &lock).unwrap();
        }
        let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
        let mut drain = DrainState::new(&store);
        drain.boot_id = Some("this-boot".into());
        drain.diag = crate::diag::DiagSink::under(
            store.paths().root.clone(),
            store.paths().workspace_id.clone(),
            "session",
            None,
        );
        let log = drain.diag.log_path().unwrap();
        let mut responses = 0;
        let run = DrainContext {
            store: &store,
            lifetime: &lifetime,
            socket: None,
            deadline: None,
        };
        drain
            .drain_with(
                &run,
                None,
                &mut fn_applier(|_, _, _, _, _| {
                    calls += 1;
                    Ok(HookReply::Silent)
                }),
                |_, _| {
                    let cursor = ingress::read_cursor(store.paths()).unwrap();
                    let (frame, end) = pending.last().unwrap();
                    assert_eq!((cursor.applied, cursor.claimed), (*end, *end));
                    assert_eq!(cursor.applied_event_id.as_ref(), Some(&frame.event_id));
                    assert_eq!(cursor.claimed_event_id.as_ref(), Some(&frame.event_id));
                    assert_eq!(
                        cursor.applied_frames,
                        Some(earlier_count.unwrap_or(0) + pending.len() as u64),
                        "a drop run advances the count by every frame it drops"
                    );
                    responses += 1;
                    Ok(false)
                },
            )
            .unwrap();
        assert_eq!(
            calls, 0,
            "foreign frames must never invoke the processor, including recovery"
        );
        assert_eq!(responses, 1);
        let records = fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0]["event"],
            serde_json::json!({
                "kind": "hook_ingress_dropped",
                "dropped": pending.len(),
                "first_ingress": pending[0].0.event_id,
                "last_ingress": pending.last().unwrap().0.event_id,
            })
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn other_boot_runs_publish_one_cursor_each_and_apply_intervening_frames() {
    use rustix::fs::inotify;

    let mut calls = 0usize;
    for boot in [Some("this-boot"), None] {
        let (_dir, store, mut pending) = pending_boot_fixture(Some("other-boot"), 3);
        {
            let lock =
                crate::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock)
                    .unwrap();
            for boot in [boot, Some("other-boot"), Some("another-boot")] {
                let mut frame = pending[0].0.clone();
                frame.event_id = EventId::new();
                frame.boot_id = boot.map(str::to_owned);
                let end = ingress::append(store.paths(), &frame, &lock).unwrap();
                pending.push((frame, end));
            }
        }
        let watch = inotify::init(inotify::CreateFlags::NONBLOCK).unwrap();
        // Interleaved source events prevent identical target events from coalescing.
        inotify::add_watch(
            &watch,
            store.paths().hook_drain_cursor.parent().unwrap(),
            inotify::WatchFlags::MOVED_FROM | inotify::WatchFlags::MOVED_TO,
        )
        .unwrap();
        let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
        let mut drain = DrainState::new(&store);
        drain.boot_id = Some("this-boot".into());
        drain.diag = crate::diag::DiagSink::under(
            store.paths().root.clone(),
            store.paths().workspace_id.clone(),
            "session",
            None,
        );
        let log = drain.diag.log_path().unwrap();
        let mut responses = Vec::new();
        let run = DrainContext {
            store: &store,
            lifetime: &lifetime,
            socket: None,
            deadline: None,
        };
        drain
            .drain_with(
                &run,
                None,
                &mut fn_applier(|_, frame, claim, _, _| {
                    assert!(matches!(frame.boot_id.as_deref(), Some("this-boot") | None));
                    assert!(!claim.recovering);
                    calls += 1;
                    Ok(HookReply::Silent)
                }),
                |drain, _| {
                    let cursor = ingress::read_cursor(store.paths()).unwrap();
                    assert_eq!(cursor.applied, cursor.claimed);
                    assert_eq!(cursor.applied_event_id, cursor.claimed_event_id);
                    assert_eq!(cursor.applied, drain.applied);
                    assert!(
                        fs::read_to_string(&log)
                            .unwrap()
                            .contains("hook_ingress_dropped")
                    );
                    responses.push(cursor.applied);
                    Ok(cursor.applied == pending.last().unwrap().1)
                },
            )
            .unwrap();
        assert_eq!(responses, vec![pending[2].1, pending[3].1, pending[5].1]);
        let mut buffer = [std::mem::MaybeUninit::uninit(); 4096];
        let mut reader = inotify::Reader::new(&watch, &mut buffer);
        let mut publications = 0;
        loop {
            match reader.next() {
                Ok(event) => {
                    if event.file_name().is_some_and(|name| {
                        name.to_bytes()
                            == store
                                .paths()
                                .hook_drain_cursor
                                .file_name()
                                .unwrap()
                                .as_encoded_bytes()
                    }) {
                        publications += 1;
                    }
                }
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("cursor watch failed: {error}"),
            }
        }
        assert_eq!(
            publications, 4,
            "one write per run, two for the applied frame"
        );
        let records = fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 2);
        for (record, (first, last)) in records.iter().zip([(0, 2), (4, 5)]) {
            assert_eq!(
                record["event"],
                serde_json::json!({
                    "kind": "hook_ingress_dropped",
                    "dropped": last - first + 1,
                    "first_ingress": pending[first].0.event_id,
                    "last_ingress": pending[last].0.event_id,
                })
            );
        }
    }
    assert_eq!(calls, 2);
}

fn pending_boot_fixture(
    boot: Option<&str>,
    count: usize,
) -> (tempfile::TempDir, Store, Vec<(HookIngress, u64)>) {
    let (dir, store, pending) = fixture(1);
    let mut bytes = Vec::new();
    let mut frames = Vec::new();
    for (frame, _) in pending.into_iter().take(count) {
        let mut wire = serde_json::to_value(frame).unwrap();
        wire["boot_id"] = serde_json::json!(boot);
        wire["ts"] = serde_json::json!(jiff::Timestamp::now());
        let payload = serde_json::to_string(&wire).unwrap();
        writeln!(
            bytes,
            "{} {:08x} {}",
            payload.len(),
            crc32fast::hash(payload.as_bytes()),
            payload
        )
        .unwrap();
        frames.push((serde_json::from_value(wire).unwrap(), bytes.len() as u64));
    }
    fs::write(&store.paths().hook_ingress_log, bytes).unwrap();
    fs::remove_file(&store.paths().hook_drain_cursor).unwrap();
    (dir, store, frames)
}

fn cursor_fsyncs(boot: Option<&str>, own_boot: Option<&str>, finish: bool) -> u64 {
    let (_dir, store, _) = pending_boot_fixture(boot, if finish { 1 } else { 2 });
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let mut drain = DrainState::new(&store);
    drain.boot_id = own_boot.map(str::to_owned);
    let before = crate::disk::atomic::testkit::fsync_count();
    let run = DrainContext {
        store: &store,
        lifetime: &lifetime,
        socket: None,
        deadline: None,
    };
    drain
        .drain_with(
            &run,
            None,
            &mut fn_applier(|_, _, _, _, _| Ok(HookReply::Silent)),
            |_, _| Ok(!finish),
        )
        .unwrap();
    crate::disk::atomic::testkit::fsync_count() - before
}

#[test]
fn same_boot_claim_and_applied_are_cache_class() {
    assert_eq!(
        cursor_fsyncs(Some("this-boot"), Some("this-boot"), false),
        0
    );
}

#[test]
fn unstamped_claim_and_applied_stay_durable() {
    assert_eq!(cursor_fsyncs(None, Some("this-boot"), false), 4);
}

#[test]
fn unknown_drainer_boot_keeps_stamped_claims_durable() {
    assert_eq!(cursor_fsyncs(Some("this-boot"), None, false), 4);
}

#[test]
fn singleton_same_boot_drain_only_syncs_the_truncation() {
    assert_eq!(cursor_fsyncs(Some("this-boot"), Some("this-boot"), true), 1);
}

#[test]
fn receipt_never_claims_unapplied_ingress() {
    let request = Request {
        through: 100,
        reply_for: None,
        epoch: None,
        stop: false,
        lease: false,
    };
    let (_dir, store, _) = fixture(1);
    assert_eq!(DrainState::new(&store).receipt(&request, None).applied, 0);
}

#[test]
fn handover_keeps_raw_lease_open_through_acquire_when_adoption_fails() {
    use std::os::fd::IntoRawFd as _;

    let open = |s: &UnixStream| matches!((&*s).read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
    let fail = |_| Err(io::Error::other("simulated EMFILE"));
    let (peer, lease) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let ok: Result<Option<DrainerLease>, ()> = DrainerLease::handover_with(
        Some(lease.into_raw_fd()),
        fail,
        || {
            assert!(open(&peer), "raw lease closed before after_cloexec");
            Ok(())
        },
        || {
            assert!(open(&peer), "raw lease closed before acquire");
            Ok(None)
        },
    );
    assert!(ok.is_ok() && (&peer).read(&mut [0]).unwrap() == 0);

    let (peer, lease) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let err = DrainerLease::handover_with(
        Some(lease.into_raw_fd()),
        fail,
        || Err("after_cloexec"),
        || unreachable!(),
    );
    assert!(err.err() == Some("after_cloexec") && (&peer).read(&mut [0]).unwrap() == 0);
}

#[test]
fn refresh_command_restores_user_temp_env_over_captured_sandbox_temp() {
    let frame_env = BTreeMap::from([
        ("TMPDIR".to_owned(), "/agent/unit/tmp".to_owned()),
        (
            "CLAUDE_CODE_TMPDIR".to_owned(),
            "/agent/unit/tmp".to_owned(),
        ),
        ("RIMZ_USER_TMPDIR".to_owned(), "/user/tmp".to_owned()),
        (
            "RIMZ_TEMP_ROOT_KEYS".to_owned(),
            "CLAUDE_CODE_TMPDIR".to_owned(),
        ),
    ]);
    let envs = crate::utils::env::with_frame(frame_env, std::path::PathBuf::from("/"), || {
        let mut command = crate::child_process::command("true");
        configure_refresh_command(&mut command, &["agents".to_owned()]);
        command
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<BTreeMap<_, _>>()
    });

    assert_eq!(envs.get("TMPDIR"), Some(&Some("/user/tmp".to_owned())));
    for removed in [
        "CLAUDE_CODE_TMPDIR",
        "RIMZ_USER_TMPDIR",
        "RIMZ_TEMP_ROOT_KEYS",
    ] {
        assert_eq!(
            envs.get(removed).cloned().flatten(),
            None,
            "{removed} must not reach the refresh helper"
        );
    }
}
