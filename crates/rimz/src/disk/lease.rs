use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::lock::{self, WorkspaceLock};

pub(super) const GATE_NAME: &str = "lease-gate.lock";
pub(super) const GATE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Lease {
    file: File,
    path: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        let _ = remove_if_free(&self.path);
    }
}

pub(crate) enum LeaseAttempt {
    Acquired(Lease),
    Held(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LeaseState {
    Free,
    Held(Vec<u8>),
}

pub(crate) fn claim(
    path: &Path,
    write_body: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<LeaseAttempt> {
    claim_with_timeout(path, write_body, GATE_TIMEOUT)
}

fn claim_with_timeout(
    path: &Path,
    write_body: impl FnOnce(&mut File) -> io::Result<()>,
    timeout: Duration,
) -> io::Result<LeaseAttempt> {
    let _gate = acquire_gate(path, timeout)?;
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match lock::try_lock_file(&mut file, path) {
        Ok(()) => {
            file.set_len(0)?;
            write_body(&mut file)?;
            file.flush()?;
            Ok(LeaseAttempt::Acquired(Lease {
                file,
                path: path.to_path_buf(),
            }))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(LeaseAttempt::Held(read_body(&mut file)?)),
        Err(error) => Err(io::Error::from(error)),
    }
}

pub(crate) fn probe(path: &Path) -> io::Result<LeaseState> {
    probe_with_timeout(path, GATE_TIMEOUT)
}

pub(crate) fn probe_passive(path: &Path) -> io::Result<Option<LeaseState>> {
    if !path.try_exists()? {
        return Ok(Some(LeaseState::Free));
    }
    let gate_path = path.with_file_name(GATE_NAME);
    let gate_file = match File::open(&gate_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match gate_file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(error) => return Err(io::Error::from(error)),
    }
    let _gate = lock::LockFile(gate_file);
    if !lock::is_current_inode(&_gate.0, &gate_path)? {
        return Ok(None);
    }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Some(LeaseState::Free)),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => {
            let current = lock::is_current_inode(&file, path)?;
            file.unlock()?;
            Ok(current.then_some(LeaseState::Free))
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            if lock::is_current_inode(&file, path)? {
                Ok(Some(LeaseState::Held(read_body(&mut file)?)))
            } else {
                Ok(None)
            }
        }
        Err(error) => Err(io::Error::from(error)),
    }
}

fn probe_with_timeout(path: &Path, timeout: Duration) -> io::Result<LeaseState> {
    if !path.try_exists()? {
        return Ok(LeaseState::Free);
    }
    let _gate = acquire_gate(path, timeout)?;
    let Some(mut file) = open_existing(path)? else {
        return Ok(LeaseState::Free);
    };
    match lock::try_lock_file(&mut file, path) {
        Ok(()) => {
            file.unlock()?;
            Ok(LeaseState::Free)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(LeaseState::Held(read_body(&mut file)?)),
        Err(error) => Err(io::Error::from(error)),
    }
}

pub(crate) fn remove_if_free(path: &Path) -> io::Result<Option<u64>> {
    if path.ends_with(GATE_NAME) || !path.try_exists()? {
        return Ok(None);
    }
    let _gate = acquire_gate(path, GATE_TIMEOUT)?;
    let Some(mut file) = open_existing(path)? else {
        return Ok(None);
    };
    match lock::try_lock_file(&mut file, path) {
        Ok(()) => {
            let bytes = file.metadata()?.len();
            match std::fs::remove_file(path) {
                Ok(()) => Ok(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(io::Error::from(error)),
    }
}

fn acquire_gate(path: &Path, timeout: Duration) -> io::Result<WorkspaceLock> {
    WorkspaceLock::acquire_with_timeout(&path.with_file_name(GATE_NAME), timeout)
        .map_err(io::Error::other)
}

fn open_existing(path: &Path) -> io::Result<Option<File>> {
    match File::options().read(true).write(true).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_body(file: &mut File) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok(body)
}

#[cfg(test)]
#[track_caller]
pub(crate) fn assert_waits_for_gate<T: Send>(path: &Path, attempt: impl FnOnce() -> T + Send) -> T {
    use std::sync::mpsc;
    use std::time::Instant;

    let gate = acquire_gate(path, GATE_TIMEOUT).unwrap();
    let (returned_after, result) = std::thread::scope(|scope| {
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            let started = Instant::now();
            started_tx.send(()).unwrap();
            let result = attempt();
            finished_tx.send(started.elapsed()).unwrap();
            result
        });
        started_rx.recv_timeout(GATE_TIMEOUT).unwrap();
        let returned_after = finished_rx.recv_timeout(Duration::from_millis(100)).ok();
        drop(gate);
        (returned_after, worker.join().unwrap())
    });
    if let Some(elapsed) = returned_after {
        panic!("the attempt returned after {elapsed:?} while the directory gate was held");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &[u8] = br#"{"pid":42,"started_at":"2026-10-22T00:00:00Z"}"#;

    #[test]
    fn claim_holds_the_gate_through_body_write_not_the_lifetime_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let gate = path.with_file_name(GATE_NAME);
        let LeaseAttempt::Acquired(_lease) = claim(&path, |file| {
            assert!(
                WorkspaceLock::try_acquire(&gate).unwrap().is_none(),
                "a claim must hold the directory gate while writing its body"
            );
            file.write_all(BODY)
        })
        .unwrap() else {
            panic!("a free lease must be claimed");
        };
        assert!(
            WorkspaceLock::try_acquire(&gate).unwrap().is_some(),
            "the directory gate must be released before the lease's lifetime hold ends"
        );
    }

    #[test]
    fn a_live_claimant_excludes_claims_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let LeaseAttempt::Acquired(guard) = claim(&path, |file| file.write_all(BODY)).unwrap()
        else {
            panic!("a free lease must be claimed");
        };
        assert_eq!(probe(&path).unwrap(), LeaseState::Held(BODY.to_vec()));
        assert!(matches!(
            claim(&path, |_| panic!("a contender must not write a held lease")).unwrap(),
            LeaseAttempt::Held(body) if body == BODY
        ));
        assert_eq!(remove_if_free(&path).unwrap(), None);
        drop(guard);
        assert!(
            !path.exists(),
            "dropping a released lease must remove its file"
        );
        assert!(
            dir.path().join(GATE_NAME).is_file(),
            "dropping a lease must keep the directory gate"
        );
        assert_eq!(probe(&path).unwrap(), LeaseState::Free);
    }

    #[test]
    fn releasing_a_lease_keeps_a_successors_claim() {
        const SUCCESSOR_BODY: &[u8] = br#"{"pid":99,"started_at":"2026-10-22T00:01:00Z"}"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let LeaseAttempt::Acquired(first) = claim(&path, |file| file.write_all(BODY)).unwrap()
        else {
            panic!("a free lease must be claimed");
        };
        let mut successor = File::options().read(true).write(true).open(&path).unwrap();
        let gate = acquire_gate(&path, GATE_TIMEOUT).unwrap();
        std::thread::scope(|scope| {
            let releaser = scope.spawn(move || drop(first));
            successor.lock().unwrap();
            assert!(
                path.is_file(),
                "removal must wait for the directory gate before unlinking"
            );
            successor.set_len(0).unwrap();
            successor.write_all(SUCCESSOR_BODY).unwrap();
            drop(gate);
            releaser.join().unwrap();
        });
        assert!(path.is_file(), "a successor's lease file must stay on disk");
        assert_eq!(
            probe(&path).unwrap(),
            LeaseState::Held(SUCCESSOR_BODY.to_vec())
        );
        drop(successor);
    }

    #[test]
    fn missing_probes_create_no_directory_gate_or_lease() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("missing");
        let path = parent.join("lease.lock");
        assert_eq!(probe(&path).unwrap(), LeaseState::Free);
        assert_eq!(remove_if_free(&path).unwrap(), None);
        assert!(!parent.exists());
        std::fs::create_dir(&parent).unwrap();
        assert_eq!(probe(&path).unwrap(), LeaseState::Free);
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
    }

    #[test]
    fn free_probes_preserve_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        std::fs::write(&path, BODY).unwrap();
        assert_eq!(probe(&path).unwrap(), LeaseState::Free);
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
    }

    #[test]
    fn claim_gate_timeout_is_an_error_not_a_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let gate = dir.path().join(GATE_NAME);
        let _held = WorkspaceLock::acquire(&gate).unwrap();
        let result = claim_with_timeout(
            &path,
            |file| file.write_all(BODY),
            Duration::from_millis(10),
        );
        assert!(matches!(result, Err(ref error) if error.to_string().contains("timed out")));
        let error = result.err().unwrap().to_string();
        assert!(error.contains(gate.to_str().unwrap()));
        assert!(error.contains("fuser"));
        assert!(!path.exists());
    }

    #[test]
    fn probe_gate_timeout_is_an_error_not_free() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        std::fs::write(&path, BODY).unwrap();
        let _held = WorkspaceLock::acquire(&dir.path().join(GATE_NAME)).unwrap();
        let result = probe_with_timeout(&path, Duration::from_millis(10));
        assert!(matches!(result, Err(ref error) if error.to_string().contains("timed out")));
    }

    #[test]
    fn raw_legacy_holders_stay_held_including_empty_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.lock");
        std::fs::write(&path, BODY).unwrap();
        let held = File::options().write(true).open(&path).unwrap();
        held.try_lock().unwrap();
        assert_eq!(probe(&path).unwrap(), LeaseState::Held(BODY.to_vec()));
        held.set_len(0).unwrap();
        assert_eq!(probe(&path).unwrap(), LeaseState::Held(Vec::new()));
        assert!(matches!(
            claim(&path, |file| file.write_all(BODY)).unwrap(),
            LeaseAttempt::Held(body) if body.is_empty()
        ));
        assert_eq!(remove_if_free(&path).unwrap(), None);
    }

    #[test]
    fn removal_keeps_the_gate_and_reports_removed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        std::fs::write(&path, BODY).unwrap();
        assert_eq!(
            assert_waits_for_gate(&path, || remove_if_free(&path)).unwrap(),
            Some(BODY.len() as u64)
        );
        assert!(!path.exists());
        let gate = dir.path().join(GATE_NAME);
        assert!(gate.is_file());
        assert_eq!(remove_if_free(&gate).unwrap(), None);
        assert!(gate.is_file());
        assert!(matches!(
            claim(&path, |file| file.write_all(BODY)).unwrap(),
            LeaseAttempt::Acquired(_)
        ));
    }

    #[test]
    fn failed_body_write_releases_the_lease() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let result = claim(&path, |file| {
            file.write_all(b"partial body")?;
            Err(io::Error::other("body failed"))
        });
        assert!(matches!(result, Err(ref error) if error.to_string() == "body failed"));
        assert!(matches!(
            claim(&path, |file| file.write_all(BODY)).unwrap(),
            LeaseAttempt::Acquired(_)
        ));
    }

    #[test]
    fn passive_probe_reads_held_and_free_leases_without_creating_or_blocking_on_gate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.lock");
        let gate = dir.path().join(GATE_NAME);

        assert_eq!(probe_passive(&path).unwrap(), Some(LeaseState::Free));
        assert!(!gate.exists());

        std::fs::write(&path, BODY).unwrap();
        assert_eq!(probe_passive(&path).unwrap(), None);
        assert!(
            !gate.exists(),
            "passive probe must not create missing directory gate"
        );

        let LeaseAttempt::Acquired(guard) = claim(&path, |file| file.write_all(BODY)).unwrap()
        else {
            panic!("a free lease must be claimed");
        };
        assert!(gate.is_file());
        assert_eq!(
            probe_passive(&path).unwrap(),
            Some(LeaseState::Held(BODY.to_vec()))
        );

        {
            let _held_gate = WorkspaceLock::acquire(&gate).unwrap();
            let started = std::time::Instant::now();
            assert_eq!(probe_passive(&path).unwrap(), None);
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "passive probe must not wait on a contended gate"
            );
        }

        drop(guard);
        std::fs::write(&path, BODY).unwrap();
        assert_eq!(probe_passive(&path).unwrap(), Some(LeaseState::Free));
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
    }
}
