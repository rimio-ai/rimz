use std::path::Path;
use std::time::Duration;

pub(crate) enum Coalesced<T> {
    Shared(T),
    Produce(ProducerGuard),
    ProduceLocal,
}

pub(crate) enum Coordination<T> {
    Shared(T),
    Produce(ProducerGuard),
    Unavailable,
    ContentionTimeout,
}

pub(crate) struct ProducerGuard {
    _file: super::lock::LockFile,
}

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

pub(crate) fn coordinate<T>(
    lock_path: &Path,
    wait_step: Duration,
    wait_steps: u32,
    fresh: impl Fn() -> Option<T>,
) -> Coordination<T> {
    let Some(mut file) = open_lock(lock_path) else {
        return Coordination::Unavailable;
    };
    match super::lock::try_lock_file(&mut file, lock_path) {
        Ok(()) => match fresh() {
            Some(value) => Coordination::Shared(value),
            None => Coordination::Produce(ProducerGuard {
                _file: super::lock::LockFile(file),
            }),
        },
        Err(std::fs::TryLockError::WouldBlock) => {
            for _ in 0..wait_steps {
                std::thread::sleep(wait_step);
                if let Some(value) = fresh() {
                    return Coordination::Shared(value);
                }
            }
            Coordination::ContentionTimeout
        }
        Err(std::fs::TryLockError::Error(_)) => Coordination::Unavailable,
    }
}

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
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");

        let guard = match coalesce::<()>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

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
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");
        let _held = match coalesce::<u32>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

        let polls = AtomicU32::new(0);
        let outcome = coalesce(&lock, STEP, STEPS, || {
            (polls.fetch_add(1, Ordering::SeqCst) >= 1).then_some(42u32)
        });
        assert!(
            matches!(outcome, Coalesced::Shared(42)),
            "a contender uses the peer's published value rather than producing",
        );
    }

    #[test]
    fn lock_open_failure_produces_locally() {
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
