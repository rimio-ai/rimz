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
