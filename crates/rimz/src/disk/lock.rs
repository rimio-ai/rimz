//! Path-scoped workspace state/cache advisory lock.
//!
//! Resolutions and pushes take this lock briefly so that snapshot rebuilds
//! and per-file state or cache RMW sequences cannot interleave.
//!
//! To learn whether another process holds a lock file, probe it with
//! `crate::disk::lease::probe`: it shares its directory gate with GC's free-lock
//! removal, whose momentary exclusive try a bare try-lock reads as a holder.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Writers are short-lived CLI processes; matching the mux command timeout bounds
// a wedged holder without interrupting legitimate cold snapshot rebuilds.
pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_RETRY: Duration = Duration::from_millis(1);
const FAST_LOCK_WAIT: Duration = Duration::from_millis(25);
const MAX_LOCK_BACKOFF: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
pub enum LockErr {
    #[error("could not open lock file {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not acquire workspace lock {path}: {source}")]
    Acquire {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "timed out after {waited:?} acquiring workspace lock {path}; a stuck rimz process may hold it (run `fuser {path}` to find it)"
    )]
    Timeout { path: PathBuf, waited: Duration },
}

pub type Result<T> = std::result::Result<T, LockErr>;

/// Holds an exclusive advisory lock for the workspace. The lock is released
/// when the guard is dropped (or the process exits).
pub struct WorkspaceLock {
    file: File,
    path: PathBuf,
}

/// Admission claim or lifetime hold for a workspace's room.
pub struct RoomLock {
    file: File,
    path: PathBuf,
}

impl RoomLock {
    /// Try an exclusive admission claim within the caller's wait bound.
    pub fn claim(path: &Path, wait: Duration) -> Result<Option<Self>> {
        let mut file = open_lock_file(path)?;
        match acquire_file_with_timeout(&mut file, path, wait, File::try_lock) {
            Ok(()) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Err(LockErr::Timeout { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Hold a lock shared while a pane-resident supervisor lives: the room, or its
    /// supervisor lock.
    pub fn hold(path: &Path) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        acquire_file_with_timeout(&mut file, path, LOCK_TIMEOUT, File::try_lock_shared)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// Downgrade admission so newborn supervisors can hold the room too.
    pub fn share(&mut self) -> Result<()> {
        acquire_file_with_timeout(
            &mut self.file,
            &self.path,
            LOCK_TIMEOUT,
            File::try_lock_shared,
        )
    }
}

impl Drop for RoomLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Shared, blocking append guard; excludes exclusive reads and rewrites.
pub struct SharedAppendLock {
    file: File,
}

impl SharedAppendLock {
    /// Lock the current named inode, reopening if GC unlinked it while waiting.
    pub fn acquire(path: &Path) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        lock_current(&mut file, path, |file| {
            file.lock_shared().map_err(std::fs::TryLockError::Error)
        })
        .map_err(|source| LockErr::Acquire {
            path: path.to_path_buf(),
            source: io::Error::from(source),
        })?;
        Ok(Self { file })
    }
}

impl Drop for SharedAppendLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl WorkspaceLock {
    /// Attempt acquisition, creating the lock with an exact mode despite umask.
    /// The caller prepares the parent directory.
    pub fn try_acquire_mode(path: &Path, mode: u32) -> Result<Option<Self>> {
        let mut file = open_lock_inode(path, Some(mode)).map_err(|source| LockErr::Open {
            path: path.to_path_buf(),
            source,
        })?;
        match lock_current_mode(&mut file, path, File::try_lock, Some(mode)) {
            Ok(()) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(source)) => Err(LockErr::Acquire {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Block until the lock is held, creating the lock file and its parent
    /// directories. A caller that may run before room birth checks that the
    /// room root exists first, or this call creates it.
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_with_timeout(path, LOCK_TIMEOUT)
    }

    /// Attempt acquisition without waiting for another holder.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let mut file = open_lock_file(path)?;
        match try_lock_file(&mut file, path) {
            Ok(()) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(source)) => Err(LockErr::Acquire {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Acquire the lock within a caller-selected bound.
    pub fn acquire_with_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        acquire_file_with_timeout(&mut file, path, timeout, File::try_lock)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }
}

fn acquire_file_with_timeout(
    file: &mut File,
    path: &Path,
    timeout: Duration,
    acquire: impl Fn(&File) -> std::result::Result<(), std::fs::TryLockError>,
) -> Result<()> {
    let started = Instant::now();
    let mut backoff = LOCK_RETRY;
    loop {
        match lock_current(file, path, &acquire) {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    return Err(LockErr::Timeout {
                        path: path.to_path_buf(),
                        waited: elapsed,
                    });
                }
                // Catch brief writer releases without polling a long hold
                // at the burst rate for the whole acquisition deadline.
                std::thread::sleep(backoff.min(timeout - elapsed));
                if elapsed >= FAST_LOCK_WAIT {
                    backoff = (backoff * 2).min(MAX_LOCK_BACKOFF);
                }
            }
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(LockErr::Acquire {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
}

/// Lock only the inode currently named by the path, reopening after GC unlinks it.
pub(crate) fn try_lock_file(
    file: &mut File,
    path: &Path,
) -> std::result::Result<(), std::fs::TryLockError> {
    lock_current(file, path, File::try_lock)
}

pub(crate) fn lock_file(file: &mut File, path: &Path) -> io::Result<()> {
    lock_current(file, path, |file| {
        file.lock().map_err(std::fs::TryLockError::Error)
    })
    .map_err(io::Error::from)
}

fn lock_current(
    file: &mut File,
    path: &Path,
    acquire: impl Fn(&File) -> std::result::Result<(), std::fs::TryLockError>,
) -> std::result::Result<(), std::fs::TryLockError> {
    lock_current_mode(file, path, acquire, None)
}

fn lock_current_mode(
    file: &mut File,
    path: &Path,
    acquire: impl Fn(&File) -> std::result::Result<(), std::fs::TryLockError>,
    mode: Option<u32>,
) -> std::result::Result<(), std::fs::TryLockError> {
    loop {
        acquire(file)?;
        let current = (|| {
            let locked = file.metadata()?;
            match std::fs::metadata(path) {
                Ok(named) => Ok(locked.dev() == named.dev() && locked.ino() == named.ino()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(err),
            }
        })();
        if matches!(current, Ok(true)) {
            return Ok(());
        }
        file.unlock().map_err(std::fs::TryLockError::Error)?;
        current.map_err(std::fs::TryLockError::Error)?;
        *file = open_lock_inode(path, mode).map_err(std::fs::TryLockError::Error)?;
    }
}

fn open_lock_inode(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).truncate(false);
    if let Some(mode) = mode {
        match options.create_new(true).mode(mode).open(path) {
            Ok(file) => {
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        return options.create_new(false).open(path);
    }
    options.create(true).open(path)
}

/// Opens `path` for write as every lock here does, creating it and its parents, and
/// takes no lock.
pub(crate) fn probe(path: &Path) -> Result<()> {
    open_lock_file(path).map(drop)
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| LockErr::Open {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|source| LockErr::Open {
            path: path.to_path_buf(),
            source,
        })
}

impl std::os::fd::AsFd for WorkspaceLock {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // Best-effort unlock; failure here is unrecoverable and would only
        // mean the lock is released on process exit instead.
        let _ = self.file.unlock();
    }
}

impl std::fmt::Debug for WorkspaceLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceLock")
            .field("path", &self.path)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_lock_hold_excludes_claim_and_drop_releases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("room.lock");
        let held = RoomLock::hold(&path).unwrap();
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_none());
        assert!(
            RoomLock::claim(&path, Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
        drop(held);
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn room_lock_claim_downgrades_for_shared_holders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("room.lock");
        let mut claim = RoomLock::claim(&path, Duration::ZERO).unwrap().unwrap();
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_none());
        claim.share().unwrap();
        let hold = RoomLock::hold(&path).unwrap();
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_none());
        drop(claim);
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_none());
        drop(hold);
        assert!(RoomLock::claim(&path, Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn shared_appenders_hold_the_lock_together() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook-ingress.lock");
        let first = SharedAppendLock::acquire(&path).unwrap();
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let _second = SharedAppendLock::acquire(&path).unwrap();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        let together = held_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        drop(first);
        release_tx.send(()).unwrap();
        second.join().unwrap();
        assert!(together, "another appender must not exclude this appender");
    }

    #[test]
    fn shared_appender_excludes_an_exclusive_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook-ingress.lock");
        let appender = SharedAppendLock::acquire(&path).unwrap();
        let excluded = WorkspaceLock::try_acquire(&path).unwrap().is_none();
        drop(appender);
        assert!(
            excluded,
            "an appender must exclude snapshots and truncation"
        );
        assert!(WorkspaceLock::try_acquire(&path).unwrap().is_some());
    }

    #[test]
    fn exclusive_holder_blocks_a_shared_appender() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook-ingress.lock");
        let exclusive = WorkspaceLock::acquire(&path).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (held_tx, held_rx) = mpsc::channel();
        let appender = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let _appender = SharedAppendLock::acquire(&path).unwrap();
            held_tx.send(()).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let blocked = held_rx.recv_timeout(Duration::from_millis(100)).is_err();
        drop(exclusive);
        held_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        appender.join().unwrap();
        assert!(blocked, "an exclusive holder must exclude appenders");
    }

    #[test]
    fn waiter_reopens_unlinked_inode_without_overlapping_new_holder() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let sweep_guard = WorkspaceLock::acquire(&path).unwrap();
        let mut waiting_file = open_lock_file(&path).unwrap();
        let old_inode = waiting_file.metadata().unwrap().ino();
        assert!(matches!(
            try_lock_file(&mut waiting_file, &path),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let active = Arc::new(AtomicUsize::new(0));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (retry_tx, retry_rx) = mpsc::channel();
        let waiter_path = path.clone();
        let waiter_active = active.clone();
        let waiter = std::thread::spawn(move || {
            let attempts = std::cell::Cell::new(0);
            lock_current(&mut waiting_file, &waiter_path, |file| {
                if attempts.get() == 0 {
                    ready_tx.send(()).unwrap();
                } else {
                    retry_tx.send(()).unwrap();
                }
                attempts.set(attempts.get() + 1);
                file.lock().map_err(std::fs::TryLockError::Error)
            })
            .unwrap();
            assert_ne!(waiting_file.metadata().unwrap().ino(), old_inode);
            assert_eq!(waiter_active.fetch_add(1, Ordering::SeqCst), 0);
            assert_eq!(
                waiting_file.metadata().unwrap().ino(),
                std::fs::metadata(&waiter_path).unwrap().ino()
            );
            assert_eq!(waiter_active.fetch_sub(1, Ordering::SeqCst), 1);
        });
        ready_rx.recv().unwrap();
        // The collector unlinks only while holding the old inode's lock.
        std::fs::remove_file(&path).unwrap();
        let second_path = path.clone();
        let second_active = active.clone();
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let _guard = WorkspaceLock::acquire(&second_path).unwrap();
            assert_eq!(second_active.fetch_add(1, Ordering::SeqCst), 0);
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            assert_eq!(second_active.fetch_sub(1, Ordering::SeqCst), 1);
        });
        held_rx.recv().unwrap();
        drop(sweep_guard);
        let retried = retry_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        second.join().unwrap();
        waiter.join().unwrap();
        retried.expect("waiter must retry on the named inode while the second holder owns it");
    }

    #[test]
    fn immediate_acquire_reopens_missing_or_replaced_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let mut stale = open_lock_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        try_lock_file(&mut stale, &path).unwrap();
        assert_eq!(
            stale.metadata().unwrap().ino(),
            std::fs::metadata(&path).unwrap().ino()
        );
        std::fs::remove_file(&path).unwrap();
        let _held = WorkspaceLock::acquire(&path).unwrap();
        assert!(matches!(
            try_lock_file(&mut stale, &path),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }

    #[test]
    fn lock_can_be_reacquired_after_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");

        drop(WorkspaceLock::acquire(&path).unwrap());
        WorkspaceLock::acquire(&path).unwrap();
    }

    #[test]
    fn try_acquire_reports_contention_and_reacquires_after_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let held = WorkspaceLock::acquire(&path).unwrap();

        assert!(WorkspaceLock::try_acquire(&path).unwrap().is_none());
        drop(held);
        assert!(WorkspaceLock::try_acquire(&path).unwrap().is_some());
    }

    #[test]
    fn contended_lock_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let _held = WorkspaceLock::acquire(&path).unwrap();

        let error = WorkspaceLock::acquire_with_timeout(&path, Duration::from_millis(50))
            .expect_err("held lock should time out");
        assert!(matches!(&error, LockErr::Timeout { .. }));
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("fuser"), "{message}");
    }

    #[test]
    fn contended_lock_retries_until_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let held = WorkspaceLock::acquire(&path).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(held);
        });

        WorkspaceLock::acquire_with_timeout(&path, Duration::from_secs(1)).unwrap();
        releaser.join().unwrap();
    }
}
