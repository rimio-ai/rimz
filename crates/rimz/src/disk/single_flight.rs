//! Cross-process single-flight election.
//!
//! Host and CLI heavy-lane refreshes can ask for the same git or provider data. This helper elects
//! one producer per refresh window so peers reuse its publication instead of stampeding. Sidebar
//! launch gating also uses the election; host-only pane production does not.
//!
//! It owns only the lock-and-poll dance — open an advisory lock, `try_lock` it,
//! and either win (produce + write the shared cache) or lose (poll briefly for
//! the winner's write, then fall back to producing locally without caching).
//! Freshness, production, and publication belong to each caller; only the election is shared.
//!
//! Pure `std`: it imports no store-writer module, so it is safe to call
//! from any subtree (including the sidebar's read-only import graph) and is
//! unit-testable off the hot files.

use std::path::Path;
use std::time::Duration;

/// Outcome of contending for the single-flight lock.
pub(crate) enum Coalesced<T> {
    /// A peer already produced a value this caller can use — read back from the
    /// shared cache, either on the post-win re-check or while polling. Use it
    /// directly; do not produce.
    Shared(T),
    /// This caller won the election: it is the sole producer. Produce the value
    /// and write the shared cache, then drop the held guard to release the
    /// lock. The guard keeps the lock exclusive until then.
    Produce(ProducerGuard),
    /// No producer's result is available — the lock could not be opened, or a
    /// peer held it but never published in time. Produce the value locally but
    /// do NOT write the cache: a wedged producer must not strand this caller,
    /// and a late local write must not clobber the producer's fresher result.
    ProduceLocal,
}

/// Cause-aware election outcome for callers whose contention fallback differs
/// from a genuinely unavailable coordination path.
pub(crate) enum Coordination<T> {
    Shared(T),
    Produce(ProducerGuard),
    Unavailable,
    ContentionTimeout,
}

/// Holds the exclusive single-flight lock for the elected producer. Releases on
/// drop (the flock also auto-releases when the fd closes or the process exits),
/// so the producer keeps it alive across its produce-and-write.
pub(crate) struct ProducerGuard {
    _file: super::lock::LockFile,
}

/// Elect one producer for a refresh window via the advisory lock at
/// `lock_path`. `fresh` reads back a peer-produced value when one is available
/// (returning `None` when nothing usable is cached yet); it is consulted once
/// on a win (a peer may have published between the caller's miss and the lock)
/// and on each poll step while a peer holds the lock.
///
/// The caller checks its own fast path *before* calling this — by the time we
/// contend, the caller has already missed a fresh read.
pub(crate) fn coalesce<T>(
    lock_path: &Path,
    wait_step: Duration,
    wait_steps: u32,
    fresh: impl Fn() -> Option<T>,
) -> Coalesced<T> {
    match coordinate(lock_path, wait_step, wait_steps, fresh) {
        Coordination::Shared(value) => Coalesced::Shared(value),
        Coordination::Produce(guard) => Coalesced::Produce(guard),
        Coordination::Unavailable | Coordination::ContentionTimeout => Coalesced::ProduceLocal,
    }
}

/// Elect one producer while preserving why coordination could not return a
/// shared value. Account discovery uses this to serve stale cache truth behind
/// a live producer without multiplying the cold probe batch.
pub(crate) fn coordinate<T>(
    lock_path: &Path,
    wait_step: Duration,
    wait_steps: u32,
    fresh: impl Fn() -> Option<T>,
) -> Coordination<T> {
    let Some(mut file) = open_lock(lock_path) else {
        // Nowhere to coordinate (e.g. the runtime dir is missing on a bare CLI
        // call): just produce, uncached.
        return Coordination::Unavailable;
    };
    match super::lock::try_lock_file(&mut file, lock_path) {
        // We are the single producer. A peer may have published between our
        // miss and acquiring the lock, so re-check before doing the work.
        Ok(()) => match fresh() {
            Some(value) => Coordination::Shared(value),
            None => Coordination::Produce(ProducerGuard {
                _file: super::lock::LockFile(file),
            }),
        },
        // A peer is producing: poll briefly for its write, then return a typed
        // timeout. Legacy `coalesce` maps that timeout to its local fallback;
        // cause-aware callers may serve stale truth instead.
        Err(std::fs::TryLockError::WouldBlock) => {
            for _ in 0..wait_steps {
                std::thread::sleep(wait_step);
                if let Some(value) = fresh() {
                    return Coordination::Shared(value);
                }
            }
            Coordination::ContentionTimeout
        }
        // The file opened but the platform could not coordinate through it.
        // Preserve the legacy local fallback instead of treating an advisory
        // lock error as proof that a peer is producing.
        Err(std::fs::TryLockError::Error(_)) => Coordination::Unavailable,
    }
}

/// Open (creating if needed) the advisory lock file. `None` means the caller
/// cannot coordinate — e.g. the parent runtime dir does not exist — and should
/// produce directly.
fn open_lock(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const STEP: Duration = Duration::from_millis(5);
    const STEPS: u32 = 3;

    #[test]
    fn elects_one_producer_then_frees_on_drop() {
        // The election picks exactly one producer; a second contender while the
        // lock is held cannot also produce, and the lock frees once the
        // producer drops its guard.
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");

        let guard = match coalesce::<()>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

        // A second caller, with nothing published, polls then falls back to an
        // uncached local produce — never a second producer.
        let second = coalesce::<()>(&lock, STEP, STEPS, || None);
        assert!(
            matches!(second, Coalesced::ProduceLocal),
            "a contender must not double-produce while the lock is held",
        );

        drop(guard);
        let third = coalesce::<()>(&lock, STEP, STEPS, || None);
        assert!(
            matches!(third, Coalesced::Produce(_)),
            "the lock frees once the producer drops its guard",
        );
    }

    #[test]
    fn loser_uses_a_peers_published_value() {
        // While a producer holds the lock, a contender whose fresh-read returns
        // a value mid-poll takes that shared value instead of producing.
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");
        let _held = match coalesce::<u32>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

        let polls = AtomicU32::new(0);
        let outcome = coalesce(&lock, STEP, STEPS, || {
            // Publish on the second poll to exercise the wait loop, not just
            // the first read.
            (polls.fetch_add(1, Ordering::SeqCst) >= 1).then_some(42u32)
        });
        assert!(
            matches!(outcome, Coalesced::Shared(42)),
            "a contender uses the peer's published value rather than producing",
        );
    }

    #[test]
    fn lock_open_failure_produces_locally() {
        // A lock path under a non-existent directory cannot be opened, so the
        // caller produces directly rather than coordinating.
        let missing = Path::new("/nonexistent-rimz-single-flight-dir/x.lock");
        let outcome = coalesce::<()>(missing, STEP, STEPS, || None);
        assert!(
            matches!(outcome, Coalesced::ProduceLocal),
            "an unopenable lock falls back to a local, uncached produce",
        );
    }

    #[test]
    fn a_winner_serves_a_value_published_before_it_locked() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");

        let outcome = coalesce(&lock, STEP, STEPS, || Some(7u32));
        assert!(
            matches!(outcome, Coalesced::Shared(7)),
            "a winner whose fresh read finds a peer publication must serve it",
        );
        assert!(
            matches!(
                coalesce::<u32>(&lock, STEP, STEPS, || None),
                Coalesced::Produce(_)
            ),
            "serving a fresh value on a win must leave no lock held",
        );
    }

    #[test]
    fn cause_aware_election_distinguishes_unavailable_from_contention() {
        let dir = tempfile::tempdir().unwrap();
        let missing_dir = dir.path().join("missing");
        let missing = missing_dir.join("x.lock");
        assert!(matches!(
            coordinate::<()>(&missing, STEP, STEPS, || None),
            Coordination::Unavailable
        ));
        assert!(!missing_dir.exists());

        let lock = dir.path().join("x.lock");
        let _guard = match coordinate::<()>(&lock, STEP, STEPS, || None) {
            Coordination::Produce(guard) => guard,
            _ => panic!("first caller must produce"),
        };
        assert!(matches!(
            coordinate::<()>(&lock, STEP, STEPS, || None),
            Coordination::ContentionTimeout
        ));
        assert!(matches!(
            coalesce::<()>(&lock, STEP, STEPS, || None),
            Coalesced::ProduceLocal
        ));
    }
}
