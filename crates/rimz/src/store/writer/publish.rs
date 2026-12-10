use std::time::{Duration, SystemTime};

use tracing::warn;

use crate::store::event::{EventEnvelope, EventKind};

use crate::disk::{lock, paths::StatePaths};

use super::super::{Result, Store, StoreErr, event_log, snapshot};
use super::debounce::sync_log_debounced;

/// A publish failure caused by a corrupt event-log frame — the one failure
/// [`Store::repair_event_log`] heals, distinct from environment errors it
/// cannot.
fn publish_hit_corruption(err: &StoreErr) -> bool {
    matches!(
        err,
        StoreErr::Snapshot(snapshot::SnapshotErr::EventLog(log_err)) if log_err.is_corruption()
    )
}

/// Ceiling on how stale the published checkpoint may grow under sustained
/// writes. Consumers are woken per event and fold the log tail from their own
/// cursor, so the checkpoint is a cold-start accelerator, not the freshness
/// path.
const PUBLISH_INTERVAL: Duration = Duration::from_secs(1);

/// Byte ceiling on the unpublished log tail: the gate forces an early
/// checkpoint once a cold reader would have to fold this much past the stamp,
/// whatever the stamp's age.
const PUBLISH_BYTE_BUDGET: u64 = 64 * 1024;

fn write_publish_stamp(paths: &StatePaths, extent: Option<event_log::LogExtent>) {
    let Some((path, extent)) = paths.checkpoint_publish_stamp().zip(extent) else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec(&extent) {
        let _ = std::fs::write(path, bytes);
    }
}

/// The cheap cadence gate: one open of the ~40-byte stamp decides whether
/// this tail pays the checkpoint, checked pre-lock in `Store::publish_tail`
/// and again under `locks/publish.lock` in `Store::publish_snapshot_now`.
fn publish_due(paths: &StatePaths) -> bool {
    use std::io::Read;

    // Missing or unreadable stamp: never published (or retracted) — due.
    let Some(path) = paths.checkpoint_publish_stamp() else {
        return true;
    };
    let Ok(mut stamp) = std::fs::File::open(path) else {
        return true;
    };
    let Some(age) = stamp
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        // Stamp mtime in the future (clock skew): treat the publish as due.
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
    else {
        return true;
    };
    if age >= PUBLISH_INTERVAL {
        // The interval alone decides the common due verdict — skip the
        // stamp-body read and the log stat.
        return true;
    }
    let mut bytes = Vec::with_capacity(64);
    let Some(extent) = stamp
        .read_to_end(&mut bytes)
        .ok()
        .and_then(|_| serde_json::from_slice::<event_log::LogExtent>(&bytes).ok())
    else {
        return true;
    };
    let log_len = std::fs::metadata(&paths.events_log)
        .map(|meta| meta.len())
        .unwrap_or(0);
    should_publish(age, extent.offset, log_len)
}

/// Pure gate core over the stamp's age and offset beside the live log length.
/// Due when the interval elapsed, the log shrank, or the unpublished tail
/// crossed the byte budget.
fn should_publish(age: Duration, stamp_offset: u64, log_len: u64) -> bool {
    age >= PUBLISH_INTERVAL
        || log_len < stamp_offset
        || log_len - stamp_offset >= PUBLISH_BYTE_BUDGET
}

/// Drop the publish stamp when the log it describes was swapped or cut —
/// rotation, identity rewrite, repair — so the next mutation's gate reads
/// "never published" instead of comparing offsets across two different files.
pub(super) fn retract_publish_stamp(paths: &StatePaths) {
    if let Some(path) = paths.checkpoint_publish_stamp() {
        let _ = std::fs::remove_file(path);
    }
}

impl Store {
    /// The off-lock tail: debounced group fdatasync, then the checkpoint when due.
    /// `force` skips the cadence gate, never the sync.
    pub(super) fn publish_tail(&self, force: bool) {
        sync_log_debounced(&self.inner.paths);
        if force || publish_due(&self.inner.paths) {
            self.publish_snapshot_now(force);
        }
    }

    /// Catch the snapshot caches up to the live log, after the workspace lock
    /// released and the wakeups went out. Serialized on `locks/publish.lock`:
    /// once it holds the lock, a non-forced tail re-reads `publish_due` and
    /// skips when an earlier publisher already satisfied the gate.
    fn publish_snapshot_now(&self, force: bool) {
        if !crate::workspace::record::store_maintenance_allowed(&self.inner.paths.workspace_record)
        {
            return;
        }
        let publish = || -> Result<()> {
            let _guard = lock::WorkspaceLock::acquire(&self.inner.paths.publish_lock)?;
            if !force && !publish_due(&self.inner.paths) {
                return Ok(());
            }
            let snapshot = snapshot::rebuild(&self.inner.paths)?;
            write_publish_stamp(&self.inner.paths, snapshot.reflects_log);
            Ok(())
        };
        let Err(err) = publish() else {
            return;
        };
        if !publish_hit_corruption(&err) {
            warn!(error = %err, "snapshot publish failed after store commit");
            return;
        }
        // The publish closure released its lock above, so the repair's
        // workspace → publish acquisition nests in the canonical order.
        warn!(error = %err, "publish fold hit a corrupt event-log frame; repairing");
        if let Err(err) = self.repair_event_log() {
            warn!(error = %err, "event-log repair failed; run `rimz gc`");
            return;
        }
        // The repair republished without writing a stamp when it cut, so
        // re-running restores the stamp; in the found-intact race a non-forced
        // re-run skips if a peer already stamped a fresh checkpoint, and
        // otherwise covers it at O(0-delta) fold cost.
        if let Err(err) = publish() {
            warn!(error = %err, "snapshot publish failed after event-log repair");
        }
    }

    pub(super) fn wake_sidebars_for_event_best_effort(&self, event: &EventEnvelope) {
        let agent_signal = match event.kind() {
            EventKind::AgentLifecycle(payload) => Some(payload.observation.signal.tag().to_owned()),
            EventKind::AgentAttach(_)
            | EventKind::AgentLaunchWarnings(_)
            | EventKind::AgentTune(_)
            | EventKind::AgentSoftCompactClaimed(_)
            | EventKind::Signal(_)
            | EventKind::AgentLaunch(_)
            | EventKind::Message { .. }
            | EventKind::SessionRebirth
            | EventKind::SessionDeath(_)
            | EventKind::Other { .. } => None,
        };
        if let Err(err) = crate::wakeup::wake_store_delta(
            &self.inner.runtime,
            Some(event.method.clone()),
            agent_signal,
        ) {
            warn!(
                event_id = %event.event_id,
                error = %err,
                "sidebar wakeup failed after store event commit"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentLifecycleObservation, LifecycleSignal};
    use crate::disk::paths::RuntimePaths;
    use crate::ids::{AgentSessionId, WorkspaceId};

    fn lifecycle(workspace_id: &WorkspaceId, agent_id: &str) -> EventEnvelope {
        let observation = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(agent_id)),
            LifecycleSignal::Registered,
        );
        EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &observation,
        )
    }

    fn log_len(store: &Store) -> u64 {
        std::fs::metadata(&store.paths().events_log)
            .expect("events log metadata")
            .len()
    }

    fn open_store(dir: &std::path::Path) -> (WorkspaceId, Store) {
        let workspace_id = WorkspaceId::from_project_root(dir);
        let paths = StatePaths::under(workspace_id.clone(), dir).expect("state paths");
        let runtime = RuntimePaths::under(workspace_id.clone(), dir).expect("runtime paths");
        (
            workspace_id,
            Store::open(paths, runtime).expect("open store"),
        )
    }

    fn set_stamp_mtime(stamp: &std::path::Path, modified: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(stamp)
            .expect("stamp exists")
            .set_modified(modified)
            .expect("set stamp mtime");
    }

    fn pin_stamp_fresh(stamp: &std::path::Path) {
        set_stamp_mtime(stamp, SystemTime::now());
    }

    /// Append behind a freshly pinned stamp so the append's tail skips its
    /// pre-lock gate, leaving an unpublished tail. A stall of
    /// `PUBLISH_INTERVAL` between the pin and the gate read publishes
    /// legitimately, so retry until an attempt leaves the tail unpublished.
    #[track_caller]
    fn append_unpublished(store: &Store, workspace_id: &WorkspaceId, stamp: &std::path::Path) {
        const ATTEMPTS: usize = 5;
        let mut published = Vec::new();
        for attempt in 0..ATTEMPTS {
            pin_stamp_fresh(stamp);
            store
                .append_event(&lifecycle(workspace_id, &format!("unpublished-{attempt}")))
                .expect("append behind fresh stamp");
            match snapshot::read_fresh_latest(store.paths()) {
                None => return,
                Some(latest) => published.push(latest.reflects_log),
            }
        }
        panic!(
            "pre-lock gate published every append behind a fresh stamp in {ATTEMPTS} \
             attempts: {published:?}"
        );
    }

    #[test]
    fn publish_gate_boundaries() {
        for (label, age, stamp_offset, log_len, expected) in [
            (
                "mid-interval with nothing unpublished",
                PUBLISH_INTERVAL - Duration::from_millis(1),
                100,
                100,
                false,
            ),
            ("interval boundary", PUBLISH_INTERVAL, 100, 100, true),
            (
                "under byte budget",
                Duration::ZERO,
                100,
                100 + PUBLISH_BYTE_BUDGET - 1,
                false,
            ),
            (
                "byte budget boundary",
                Duration::ZERO,
                100,
                100 + PUBLISH_BYTE_BUDGET,
                true,
            ),
            ("shrunken log after rotation", Duration::ZERO, 100, 99, true),
            ("fresh tail below budget", Duration::ZERO, 100, 101, false),
        ] {
            assert_eq!(
                should_publish(age, stamp_offset, log_len),
                expected,
                "{label}",
            );
        }
    }

    #[test]
    fn publish_snapshot_now_rechecks_gate_under_lock_unless_forced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace_id, store) = open_store(dir.path());
        let stamp = store
            .paths()
            .checkpoint_publish_stamp()
            .expect("bound publish stamp");

        // First append publishes and seeds the cadence stamp.
        store
            .append_event(&lifecycle(&workspace_id, "first"))
            .expect("first append");
        let first_len = log_len(&store);
        let first_latest = snapshot::read_fresh_latest(store.paths()).expect("first publish lands");
        assert_eq!(
            first_latest.reflects_log.map(|extent| extent.offset),
            Some(first_len),
            "first checkpoint should reflect first append"
        );

        // An append behind a fresh stamp skips pre-lock, leaving the store in
        // the state a tail sees after losing the `publish_lock` race.
        append_unpublished(&store, &workspace_id, &stamp);
        let second_len = log_len(&store);
        let stamp_bytes = std::fs::read(&stamp).expect("read stamp before skip");

        // Re-entering `publish_snapshot_now(false)` (a tail that passed pre-lock
        // and waited on `publish_lock`) re-checks `publish_due` and skips.
        pin_stamp_fresh(&stamp);
        store.publish_snapshot_now(false);
        let after_recheck = snapshot::read_fresh_latest(store.paths());
        assert!(
            after_recheck.is_none(),
            "non-forced publish_snapshot_now must skip when stamp is fresh, got {:?}",
            after_recheck.as_ref().map(|s| s.reflects_log)
        );
        assert_eq!(
            std::fs::read(&stamp).expect("read stamp after skip"),
            stamp_bytes,
            "skipped publish must not rewrite publish.stamp"
        );

        // A forced publish still rebuilds under the lock despite the fresh stamp.
        pin_stamp_fresh(&stamp);
        store.publish_snapshot_now(true);
        let after_force =
            snapshot::read_fresh_latest(store.paths()).expect("forced publish must land");
        assert_eq!(
            after_force.reflects_log.map(|extent| extent.offset),
            Some(second_len),
            "forced checkpoint should reach log end"
        );
    }

    #[test]
    fn publisher_queued_on_publish_lock_rechecks_gate_after_acquiring() {
        const ATTEMPTS: usize = 5;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace_id, store) = open_store(dir.path());
        let stamp = store
            .paths()
            .checkpoint_publish_stamp()
            .expect("bound publish stamp");
        store
            .append_event(&lifecycle(&workspace_id, "first"))
            .expect("first append");

        let mut stalled = Vec::new();
        for _ in 0..ATTEMPTS {
            append_unpublished(&store, &workspace_id, &stamp);
            // A stale stamp makes any gate read taken before the lock read due.
            set_stamp_mtime(&stamp, SystemTime::now() - 2 * PUBLISH_INTERVAL);
            let guard = lock::WorkspaceLock::acquire(&store.inner.paths.publish_lock)
                .expect("hold publish lock");
            let queued = std::thread::spawn({
                let store = store.clone();
                move || store.publish_snapshot_now(false)
            });
            // The held lock keeps the publisher from rebuilding however long it
            // waits; the park only gives it time to read any gate placed above
            // the lock while the stamp is still stale.
            std::thread::sleep(Duration::from_millis(100));
            // The winning publisher's stamp lands while the queued one waits.
            let pinned = std::time::Instant::now();
            pin_stamp_fresh(&stamp);
            drop(guard);
            queued.join().expect("queued publisher thread");
            let waited = pinned.elapsed();
            if waited >= PUBLISH_INTERVAL {
                // The stamp aged past the interval before the re-read could see
                // it, so a rebuild here is correct and the attempt proves nothing.
                stalled.push(waited);
                continue;
            }
            let latest = snapshot::read_fresh_latest(store.paths());
            assert!(
                latest.is_none(),
                "publisher queued on publish_lock must skip once a peer stamped, got {:?}",
                latest.as_ref().map(|s| s.reflects_log)
            );
            return;
        }
        panic!("every attempt stalled past PUBLISH_INTERVAL after the pin: {stalled:?}");
    }
}
