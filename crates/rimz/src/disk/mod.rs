//! Durable file mechanics shared across RimZ modules.
//!
//! This module imports only `ids`, `sock` and `utils`; every fsync lives in
//! `atomic.rs`. Rotating JSONL appends are best-effort, skip the per-record
//! fsync, and sync the parent directory only when they create the file.
//!
//! A new module here gets a row in the Disk module table of
//! `docs/internals/store.md`.

pub mod atomic;
pub(crate) mod buckets;
pub mod capped_log;
pub(crate) mod lease;
pub mod lock;
pub(crate) mod parse_cache;
pub mod paths;
pub(crate) mod retention;
pub(crate) mod rotating;
pub(crate) mod single_flight;
pub mod summary;
pub mod usage;

/// Whether a directory entry sits at `path`, without following a final symlink:
/// a dangling link is present. Only `NotFound` reads as absent.
pub fn entry_exists(path: &std::path::Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_exists_reads_a_dangling_link_as_present_and_only_not_found_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing-target"), &dangling).unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();

        assert!(entry_exists(&dangling).unwrap());
        assert!(!entry_exists(&dir.path().join("missing")).unwrap());
        assert!(entry_exists(&file.join("child")).is_err());
    }
}
