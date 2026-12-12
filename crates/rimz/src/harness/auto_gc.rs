//! Producer-side automatic garbage collection: sweep stale state once a day
//! from every open room.
//!
//! The room host reads the workspace's durable sweep stamp and spawns
//! the detached `rimz gc --unattended` helper when a sweep is due. The helper
//! owns the sweep, the assist record, and the stamp write.
//! Heavy passes also probe free space and pace `rimz gc --tmp-floor`; that detached helper alone
//! inventories and evicts units.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::config::GcConfig;
use crate::disk::lock::WorkspaceLock;
use crate::{RuntimePaths, StatePaths};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GcScope {
    Room,
    // Records written before scopes were introduced describe machine sweeps.
    #[default]
    Machine,
}

pub(crate) fn sweep_runtime_claims(runtime: &RuntimePaths) {
    if let Err(err) = crate::store::gc::collect_runtime_claims(runtime) {
        tracing::debug!(error = %err, "runtime claim sweep failed");
    }
}

/// How often a workspace sweeps.
const AUTO_GC_INTERVAL: Duration = Duration::from_secs(24 * 3_600);
/// Producer age before its first sweep, so a reborn room finishes
/// materializing panes before the worktree area judges them.
const AUTO_GC_SETTLE: Duration = Duration::from_secs(5 * 60);
const AUTO_GC_RESPAWN_THROTTLE: Duration = Duration::from_secs(10 * 60);

/// Process-local pacing owned by one long-lived producer.
#[derive(Debug, Default)]
pub(crate) struct AutoGcMemo {
    producer_since: Option<Timestamp>,
    last_attempt: Option<Timestamp>,
    last_floor_attempt: Option<Timestamp>,
    /// Stamps only move forward, so one read inside the interval settles the
    /// rest of the day without touching disk.
    last_swept: Option<Timestamp>,
}

#[derive(Deserialize, Serialize)]
struct Stamp {
    swept_at: Timestamp,
}

/// Spawn the unattended gc helper when this workspace's daily sweep is due.
pub(crate) fn sweep_if_due(
    state_paths: &StatePaths,
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
    config: &GcConfig,
    now: Timestamp,
    memo: &mut AutoGcMemo,
) {
    let producer_since = *memo.producer_since.get_or_insert(now);
    let last_attempt = memo.last_attempt;
    let cached_sweep = &mut memo.last_swept;
    let last_swept = || {
        if let Some(swept) = *cached_sweep
            && !interval_elapsed(swept, now)
        {
            return Some(swept);
        }
        *cached_sweep = read_stamp(&state_paths.auto_gc_stamp);
        *cached_sweep
    };
    if !due(config.auto, last_swept, producer_since, last_attempt, now) {
        return;
    }
    memo.last_attempt = Some(now);
    sweep_runtime_claims(runtime);
    let Some(project_root) = project_root else {
        return;
    };
    let args = [
        "gc".as_ref(),
        "--unattended".as_ref(),
        "--root".as_ref(),
        project_root.as_os_str(),
    ];
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        workspace = %runtime.workspace_id,
        "sidebar: starting automatic gc",
    );
    if let Err(err) = crate::child_process::spawn_detached_rimz(runtime, args, "auto-gc") {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            tags.operation = "auto_gc.spawn",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn automatic gc",
        );
    }
}

/// The stamp is read last, so an idle or opted-out tick never touches disk.
fn due(
    auto: bool,
    last_swept: impl FnOnce() -> Option<Timestamp>,
    producer_since: Timestamp,
    last_attempt: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    auto && elapsed(producer_since, AUTO_GC_SETTLE, now)
        && last_attempt.is_none_or(|attempt| elapsed(attempt, AUTO_GC_RESPAWN_THROTTLE, now))
        && last_swept().is_none_or(|swept| interval_elapsed(swept, now))
}

fn interval_elapsed(swept: Timestamp, now: Timestamp) -> bool {
    elapsed(swept, AUTO_GC_INTERVAL, now)
}

fn elapsed(since: Timestamp, span: Duration, now: Timestamp) -> bool {
    now.as_second() - since.as_second() >= span.as_secs() as i64
}

pub(crate) fn tmp_floor_if_due(
    state_paths: &StatePaths,
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
    config: &GcConfig,
    now: Timestamp,
    memo: &mut AutoGcMemo,
) {
    let Some(root) = project_root else {
        return;
    };
    floor_if_due(
        config,
        now,
        &mut memo.last_floor_attempt,
        || crate::disk::usage::disk_space(&state_paths.root),
        || {
            crate::child_process::spawn_detached_rimz(
                runtime,
                [
                    "gc".as_ref(),
                    "--tmp-floor".as_ref(),
                    "--root".as_ref(),
                    root.as_os_str(),
                ],
                "tmp-floor",
            )
        },
    );
}

fn floor_if_due(
    config: &GcConfig,
    now: Timestamp,
    last_attempt: &mut Option<Timestamp>,
    probe: impl FnOnce() -> std::io::Result<crate::disk::usage::DiskSpace>,
    spawn: impl FnOnce() -> std::io::Result<()>,
) {
    if !config.auto || last_attempt.is_some_and(|at| !elapsed(at, AUTO_GC_RESPAWN_THROTTLE, now)) {
        return;
    }
    let result = probe().and_then(|space| {
        let floor = config
            .tmp_floor_bytes(space.total)
            .map_err(std::io::Error::other)?;
        if space.free >= floor {
            return Ok(());
        }
        *last_attempt = Some(now);
        spawn()
    });
    if let Err(error) = result {
        *last_attempt = Some(now);
        tracing::debug!(%error, "tmp-floor trigger failed; retrying after throttle");
    }
}

/// When an unattended sweep last ran; unreadable reads as never.
fn read_stamp(path: &Path) -> Option<Timestamp> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<Stamp>(&bytes)
        .ok()
        .map(|stamp| stamp.swept_at)
}

/// Record an unattended sweep attempt so the next one waits a full interval.
pub fn write_stamp(paths: &StatePaths, swept_at: Timestamp) -> Result<()> {
    write_stamp_at(&paths.auto_gc_stamp, swept_at)
}

fn write_stamp_at(path: &Path, swept_at: Timestamp) -> Result<()> {
    crate::disk::atomic::write_temp_then_rename(path, &Stamp { swept_at })
        .with_context(|| format!("writing {}", path.display()))
}

/// Elect one helper for the daily machine sweep; hold the guard through stamping.
pub fn claim_machine_sweep(now: Timestamp) -> Option<WorkspaceLock> {
    claim_machine_sweep_with(&crate::disk::paths::machine_auto_gc_stamp(), now, || {
        match WorkspaceLock::try_acquire(&RuntimePaths::shared().shared_auto_gc_lock()) {
            Ok(guard) => guard,
            Err(err) => {
                tracing::debug!(error = %err, "machine gc election unavailable");
                None
            }
        }
    })
}

/// Record a machine sweep attempt, including failed attempts.
pub fn write_machine_stamp(swept_at: Timestamp) -> Result<()> {
    write_stamp_at(&crate::disk::paths::machine_auto_gc_stamp(), swept_at)
}

fn claim_machine_sweep_with(
    stamp: &Path,
    now: Timestamp,
    acquire: impl FnOnce() -> Option<WorkspaceLock>,
) -> Option<WorkspaceLock> {
    let due = || read_stamp(stamp).is_none_or(|swept| interval_elapsed(swept, now));
    if !due() {
        return None;
    }
    let guard = acquire()?;
    due().then_some(guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(1_000_000 + minutes * 60).expect("timestamp")
    }

    #[test]
    fn floor_trigger_throttles_spawns_and_first_attempt_failures() {
        use crate::disk::usage::DiskSpace;
        use std::cell::Cell;
        for failure in [None, Some("probe"), Some("spawn")] {
            let config = GcConfig {
                tmp_floor_min: "0".into(),
                ..GcConfig::default()
            };
            let probes = Cell::new(0);
            let spawns = Cell::new(0);
            let mut last_attempt = None;
            for minute in [0, 1, 9, 10] {
                floor_if_due(
                    &config,
                    at(minute),
                    &mut last_attempt,
                    || {
                        probes.set(probes.get() + 1);
                        if failure == Some("probe") {
                            return Err(std::io::Error::other("statvfs"));
                        }
                        Ok(DiskSpace {
                            free: 1,
                            total: 100,
                        })
                    },
                    || {
                        spawns.set(spawns.get() + 1);
                        if failure == Some("spawn") {
                            return Err(std::io::Error::other("spawn"));
                        }
                        Ok(())
                    },
                );
            }
            assert_eq!(
                probes.get(),
                2,
                "{failure:?}: no per-pass retry after a first failure"
            );
            assert_eq!(spawns.get(), if failure == Some("probe") { 0 } else { 2 });
        }
    }

    #[test]
    fn floor_trigger_honours_auto_zero_floor_and_free_space_ties() {
        for (auto, percent, free) in [(false, 10, 1), (true, 0, 0), (true, 10, 10)] {
            let config = GcConfig {
                auto,
                tmp_floor_percent: percent,
                tmp_floor_min: "0".into(),
                ..GcConfig::default()
            };
            let mut last_attempt = None;
            let probed = std::cell::Cell::new(false);
            floor_if_due(
                &config,
                at(0),
                &mut last_attempt,
                || {
                    probed.set(true);
                    Ok(crate::disk::usage::DiskSpace { free, total: 100 })
                },
                || panic!("disabled or unbreached floor must not spawn"),
            );
            assert_eq!(probed.get(), auto);
            assert!(last_attempt.is_none());
        }
    }

    #[test]
    fn machine_claim_obeys_interval_and_lock() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("stamp.json");
        let lock = dir.path().join("gc.lock");
        let claim = |now| {
            claim_machine_sweep_with(&stamp, now, || WorkspaceLock::try_acquire(&lock).unwrap())
        };
        let guard = claim(at(0)).expect("absent stamp permits election");
        assert!(claim(at(0)).is_none(), "another helper holds the lock");
        drop(guard);
        crate::disk::atomic::write_temp_then_rename(&stamp, &Stamp { swept_at: at(0) }).unwrap();
        assert!(claim(at(24 * 60 - 1)).is_none());
        assert!(claim(at(24 * 60)).is_some());
    }

    #[test]
    fn machine_claim_rechecks_stamp_under_lock() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("stamp.json");
        let lock = dir.path().join("gc.lock");
        let acquired = std::cell::Cell::new(false);
        let claim = claim_machine_sweep_with(&stamp, at(0), || {
            acquired.set(true);
            crate::disk::atomic::write_temp_then_rename(&stamp, &Stamp { swept_at: at(0) })
                .unwrap();
            WorkspaceLock::try_acquire(&lock).unwrap()
        });
        assert!(acquired.get(), "first read found no stamp");
        assert!(claim.is_none(), "another helper stamped before acquisition");
        assert!(WorkspaceLock::try_acquire(&lock).unwrap().is_some());
    }

    #[test]
    fn due_waits_for_settle_interval_and_throttle() {
        let day = 24 * 60;
        for (auto, swept, since, spawn, now, expected, case) in [
            (
                true,
                None,
                at(0),
                None,
                at(5),
                true,
                "first sweep after settle",
            ),
            (true, None, at(0), None, at(4), false, "still settling"),
            (false, None, at(0), None, at(60), false, "auto off"),
            (
                true,
                Some(at(0)),
                at(0),
                None,
                at(day - 1),
                false,
                "swept today",
            ),
            (
                true,
                Some(at(0)),
                at(0),
                None,
                at(day),
                true,
                "a day since the sweep",
            ),
            (
                true,
                None,
                at(0),
                Some(at(10)),
                at(19),
                false,
                "helper still running",
            ),
            (
                true,
                None,
                at(0),
                Some(at(10)),
                at(20),
                true,
                "throttle elapsed",
            ),
        ] {
            assert_eq!(due(auto, || swept, since, spawn, now), expected, "{case}");
        }
    }

    #[test]
    fn stamp_round_trips_and_unreadable_reads_as_never() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = StatePaths::under(
            WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace id"),
            dir.path(),
        )
        .expect("paths");
        std::fs::create_dir_all(&paths.root).expect("workspace dir");
        assert_eq!(read_stamp(&paths.auto_gc_stamp), None);

        write_stamp(&paths, at(3)).expect("write stamp");
        assert_eq!(read_stamp(&paths.auto_gc_stamp), Some(at(3)));

        std::fs::write(&paths.auto_gc_stamp, b"not json").expect("corrupt stamp");
        assert_eq!(read_stamp(&paths.auto_gc_stamp), None);
    }

    struct FailDetachedGuard;

    impl FailDetachedGuard {
        fn enabled() -> Self {
            crate::child_process::FAIL_DETACHED_RIMZ.set(true);
            Self
        }
    }

    impl Drop for FailDetachedGuard {
        fn drop(&mut self) {
            crate::child_process::FAIL_DETACHED_RIMZ.set(false);
        }
    }

    fn plant_stale_heartbeat(runtime: &RuntimePaths, hex_tail: &str) -> std::path::PathBuf {
        use std::time::SystemTime;

        use crate::ids::{MuxName, SidebarInstanceId};
        use crate::wakeup::heartbeat::{SIDEBAR_HEARTBEAT_TTL, SidebarHeartbeat};

        runtime.ensure_dirs().expect("runtime dirs");
        let id =
            SidebarInstanceId::parse(&format!("sb_{hex_tail:0>32}")).expect("valid instance id");
        let heartbeat = SidebarHeartbeat::new(
            runtime.workspace_id.clone(),
            id.clone(),
            MuxName::Tmux,
            "session",
            runtime.sock_dir.join(format!("event.{}.sock", id.short())),
            None,
        );
        let path = runtime.sidebar_heartbeat_path(&id);
        std::fs::write(&path, serde_json::to_vec(&heartbeat).expect("json"))
            .expect("write heartbeat");
        let old = SystemTime::now() - SIDEBAR_HEARTBEAT_TTL - Duration::from_secs(1);
        let old = nix::sys::time::TimeSpec::from_duration(
            old.duration_since(SystemTime::UNIX_EPOCH).expect("epoch"),
        );
        nix::sys::stat::utimensat(
            nix::fcntl::AT_FDCWD,
            &path,
            &old,
            &old,
            nix::sys::stat::UtimensatFlags::NoFollowSymlink,
        )
        .expect("set stale mtime");
        path
    }

    #[test]
    fn sweep_if_due_paces_runtime_claim_pass_across_missing_root_failed_spawn_and_success() {
        for (case, has_root, fail_spawn) in [
            ("missing project root", false, false),
            ("failed spawn", true, true),
            ("successful spawn", true, false),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let workspace_id =
                WorkspaceId::parse("ws_0123456789abcdef01234567").expect("workspace id");
            let state_paths =
                StatePaths::under(workspace_id.clone(), &dir.path().join("state")).expect("state");
            let runtime =
                RuntimePaths::under(workspace_id, &dir.path().join("runtime")).expect("runtime");
            std::fs::create_dir_all(&state_paths.root).expect("state dir");
            runtime.ensure_dirs().expect("runtime dirs");
            let root = dir.path().join("project");
            let project_root = has_root.then_some(root.as_path());
            let config = GcConfig::default();
            let mut memo = AutoGcMemo::default();
            let _fail_guard = fail_spawn.then(FailDetachedGuard::enabled);

            let first = plant_stale_heartbeat(&runtime, "01");
            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(0),
                &mut memo,
            );
            assert!(
                first.exists(),
                "{case}: settling pass must not sweep claims"
            );

            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(5),
                &mut memo,
            );
            assert!(!first.exists(), "{case}: due pass must sweep stale claims");

            let second = plant_stale_heartbeat(&runtime, "02");
            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(6),
                &mut memo,
            );
            assert!(
                second.exists(),
                "{case}: second pass inside throttle must skip claim sweep"
            );

            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(14),
                &mut memo,
            );
            assert!(
                second.exists(),
                "{case}: pass before throttle boundary must skip claim sweep"
            );

            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(15),
                &mut memo,
            );
            assert!(
                !second.exists(),
                "{case}: pass after throttle must run claim sweep again"
            );

            write_stamp(&state_paths, at(15)).expect("write daily stamp");
            let third = plant_stale_heartbeat(&runtime, "03");
            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(25),
                &mut memo,
            );
            assert!(
                third.exists(),
                "{case}: daily stamp must suppress sweep after throttle elapses"
            );

            sweep_if_due(
                &state_paths,
                &runtime,
                project_root,
                &config,
                at(15 + 24 * 60),
                &mut memo,
            );
            assert!(
                !third.exists(),
                "{case}: sweep must run again once daily interval elapses"
            );
        }
    }
}
