use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
    #[error("could not acquire lock file {path}: {source}")]
    Acquire {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "timed out after {waited:?} acquiring lock file {path}; a stuck rimz process may hold it (run `fuser {path}` to find it)"
    )]
    Timeout { path: PathBuf, waited: Duration },
}

pub(crate) type Result<T> = std::result::Result<T, LockErr>;

pub(super) struct LockFile(pub(super) File);

impl Drop for LockFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub struct WorkspaceLock {
    file: LockFile,
    path: PathBuf,
}

pub struct RoomLock {
    file: LockFile,
    path: PathBuf,
}

impl RoomLock {
    pub fn claim(path: &Path, wait: Duration) -> Result<Option<Self>> {
        let mut file = open_lock_file(path)?;
        match acquire_file_with_timeout(&mut file, path, wait, File::try_lock) {
            Ok(()) => Ok(Some(Self {
                file: LockFile(file),
                path: path.to_path_buf(),
            })),
            Err(LockErr::Timeout { .. }) if !path.ends_with(super::lease::GATE_NAME) => {
                let _gate = WorkspaceLock::acquire_with_timeout(
                    &path.with_file_name(super::lease::GATE_NAME),
                    super::lease::GATE_TIMEOUT,
                )?;
                match lock_current(&mut file, path, File::try_lock) {
                    Ok(()) => Ok(Some(Self {
                        file: LockFile(file),
                        path: path.to_path_buf(),
                    })),
                    Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                    Err(std::fs::TryLockError::Error(source)) => Err(LockErr::Acquire {
                        path: path.to_path_buf(),
                        source,
                    }),
                }
            }
            Err(LockErr::Timeout { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn hold(path: &Path) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        acquire_file_with_timeout(&mut file, path, LOCK_TIMEOUT, File::try_lock_shared)?;
        Ok(Self {
            file: LockFile(file),
            path: path.to_path_buf(),
        })
    }

    pub(crate) fn share(&mut self) -> Result<()> {
        acquire_file_with_timeout(
            &mut self.file.0,
            &self.path,
            LOCK_TIMEOUT,
            File::try_lock_shared,
        )
    }
}

pub struct SharedAppendLock {
    _file: LockFile,
}

impl SharedAppendLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        lock_current(&mut file, path, |file| {
            file.lock_shared().map_err(std::fs::TryLockError::Error)
        })
        .map_err(|source| LockErr::Acquire {
            path: path.to_path_buf(),
            source: io::Error::from(source),
        })?;
        Ok(Self {
            _file: LockFile(file),
        })
    }
}

impl WorkspaceLock {
    pub(crate) fn try_acquire_mode(path: &Path, mode: u32) -> Result<Option<Self>> {
        let file = open_lock_inode(path, Some(mode)).map_err(|source| LockErr::Open {
            path: path.to_path_buf(),
            source,
        })?;
        Self::try_acquire_opened(file, path, Some(mode))
    }

    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_with_timeout(path, LOCK_TIMEOUT)
    }

    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        Self::try_acquire_opened(open_lock_file(path)?, path, None)
    }

    fn try_acquire_opened(mut file: File, path: &Path, mode: Option<u32>) -> Result<Option<Self>> {
        match lock_current_mode(&mut file, path, File::try_lock, mode) {
            Ok(()) => Ok(Some(Self {
                file: LockFile(file),
                path: path.to_path_buf(),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(source)) => Err(LockErr::Acquire {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    pub fn acquire_with_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        let mut file = open_lock_file(path)?;
        acquire_file_with_timeout(&mut file, path, timeout, File::try_lock)?;
        Ok(Self {
            file: LockFile(file),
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
        match acquire(file) {
            Ok(()) => {
                let current = is_current_inode(file, path);
                if matches!(current, Ok(true)) {
                    return Ok(());
                }
                file.unlock().map_err(std::fs::TryLockError::Error)?;
                current.map_err(std::fs::TryLockError::Error)?;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if is_current_inode(file, path).map_err(std::fs::TryLockError::Error)? {
                    return Err(std::fs::TryLockError::WouldBlock);
                }
            }
            Err(err) => return Err(err),
        }
        *file = open_lock_inode(path, mode).map_err(std::fs::TryLockError::Error)?;
    }
}

pub(super) fn is_current_inode(file: &File, path: &Path) -> io::Result<bool> {
    let opened = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(named) => Ok(opened.dev() == named.dev() && opened.ino() == named.ino()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn open_lock_inode(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let Some(mode) = mode else {
        return OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .create(true)
            .open(path);
    };
    const MAX_RETRIES: usize = 64;
    for _ in 0..MAX_RETRIES {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .create_new(true)
            .mode(mode)
            .open(path)
        {
            Ok(file) => {
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        match OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
        {
            Ok(file) => return Ok(file),
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && !std::fs::symlink_metadata(path)
                        .is_ok_and(|meta| meta.file_type().is_symlink()) => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "lock file vanished repeatedly during open",
    ))
}

pub(crate) fn ensure_lock_file(path: &Path) -> Result<()> {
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
        self.file.0.as_fd()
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

    #[test]
    fn try_acquire_mode_retries_when_lock_file_is_unlinked_during_open() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mode.lock");
        let done = Arc::new(AtomicBool::new(false));
        let unlinker_done = done.clone();
        let unlinker_path = path.clone();
        let unlinker = std::thread::spawn(move || {
            while !unlinker_done.load(Ordering::Relaxed) {
                let _ = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(&unlinker_path);
                let _ = std::fs::remove_file(&unlinker_path);
            }
        });

        for _ in 0..2000 {
            let result = WorkspaceLock::try_acquire_mode(&path, 0o600);
            assert!(
                result.is_ok(),
                "spurious open error under unlink race: {result:?}"
            );
        }
        done.store(true, Ordering::Relaxed);
        unlinker.join().unwrap();

        let dangling = dir.path().join("dangling.lock");
        std::os::unix::fs::symlink(dir.path().join("missing-target"), &dangling).unwrap();
        let err = WorkspaceLock::try_acquire_mode(&dangling, 0o600).unwrap_err();
        assert!(
            matches!(
                err,
                LockErr::Open { ref source, .. } if source.kind() == io::ErrorKind::NotFound
            ),
            "expected NotFound for dangling symlink, got {err:?}"
        );
    }

    #[test]
    fn room_lock_claim_waits_for_lease_gate_during_gc_removal() {
        let dir = tempfile::tempdir().unwrap();
        let room_lock = dir.path().join("room.lock");
        let gate_path = dir.path().join("lease-gate.lock");
        let gate = WorkspaceLock::acquire(&gate_path).unwrap();
        let held = WorkspaceLock::acquire(&room_lock).unwrap();
        let path_for_gc = room_lock.clone();
        let gc = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let _ = std::fs::remove_file(&path_for_gc);
            drop(held);
            drop(gate);
        });

        let claimed = RoomLock::claim(&room_lock, Duration::ZERO).unwrap();
        gc.join().unwrap();
        assert!(
            claimed.is_some(),
            "zero-wait RoomLock::claim must wait for lease-gate.lock during free-lock removal"
        );
    }

    #[test]
    fn lock_current_reopens_named_inode_when_stale_unlinked_inode_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.lock");
        let _stale_holder = WorkspaceLock::acquire(&path).unwrap();
        let mut waiter = open_lock_file(&path).unwrap();
        let old_ino = waiter.metadata().unwrap().ino();
        std::fs::remove_file(&path).unwrap();

        try_lock_file(&mut waiter, &path).unwrap();
        assert_ne!(waiter.metadata().unwrap().ino(), old_ino);
        assert_eq!(
            waiter.metadata().unwrap().ino(),
            std::fs::metadata(&path).unwrap().ino()
        );
        waiter.unlock().unwrap();

        let path2 = dir.path().join("workspace2.lock");
        let _stale_holder2 = WorkspaceLock::acquire(&path2).unwrap();
        let mut waiter2 = open_lock_file(&path2).unwrap();
        let old_ino2 = waiter2.metadata().unwrap().ino();
        std::fs::remove_file(&path2).unwrap();

        acquire_file_with_timeout(
            &mut waiter2,
            &path2,
            Duration::from_millis(50),
            File::try_lock,
        )
        .unwrap();
        assert_ne!(waiter2.metadata().unwrap().ino(), old_ino2);
    }

    #[test]
    fn lock_err_display_names_lock_file_not_workspace_lock() {
        let path = PathBuf::from("/tmp/example.lock");
        let acquire = LockErr::Acquire {
            path: path.clone(),
            source: io::Error::other("denied"),
        }
        .to_string();
        assert!(acquire.contains("lock file"), "{acquire}");
        assert!(!acquire.contains("workspace lock"), "{acquire}");

        let timeout = LockErr::Timeout {
            path,
            waited: Duration::from_secs(1),
        }
        .to_string();
        assert!(timeout.contains("lock file"), "{timeout}");
        assert!(!timeout.contains("workspace lock"), "{timeout}");
    }
}
