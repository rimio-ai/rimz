use std::io::{BufRead, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Serialize, de::DeserializeOwned};

use crate::disk::atomic;

pub(crate) struct IncrementalFold<S> {
    paths: [PathBuf; 2],
    generations: Option<[Option<Generation>; 2]>,
    offsets: [u64; 2],
    state: S,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Generation {
    device: u64,
    inode: u64,
    len: u64,
}

impl Generation {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
        }
    }

    fn continues(self, previous: Self, offset: u64) -> bool {
        self.device == previous.device && self.inode == previous.inode && self.len >= offset
    }
}

impl<S: Default> IncrementalFold<S> {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            paths: [rotated_path(&path), path],
            generations: None,
            offsets: [0; 2],
            state: S::default(),
        }
    }

    pub(crate) fn state(&self) -> &S {
        &self.state
    }

    pub(crate) fn has_rotated(&self) -> bool {
        self.generations.is_some_and(|gens| gens[0].is_some())
    }

    pub(crate) fn refresh<T: DeserializeOwned>(&mut self, mut fold: impl FnMut(&mut S, T)) -> &S {
        let observed = self
            .paths
            .each_ref()
            .map(|path| path.metadata().ok().map(|meta| Generation::of(&meta)));
        let reset = self.generations.is_none_or(|previous| {
            observed[0] != previous[0]
                || (0..2).any(|i| match (observed[i], previous[i]) {
                    (Some(next), Some(old)) => !next.continues(old, self.offsets[i]),
                    (None, None) => false,
                    _ => true,
                })
        });
        if reset {
            self.state = S::default();
            self.offsets = [0; 2];
        }
        let mut generations = self.generations.unwrap_or([None; 2]);
        for i in 0..2 {
            if !reset && observed[i] == generations[i] {
                continue;
            }
            generations[i] = None;
            let Ok(mut file) = std::fs::File::open(&self.paths[i]) else {
                continue;
            };
            #[cfg(any(test, feature = "testkit"))]
            testkit::record_open();
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            if file.seek(SeekFrom::Start(self.offsets[i])).is_err() {
                continue;
            }
            generations[i] = Some(Generation::of(&metadata));
            let mut reader = std::io::BufReader::new(file);
            let mut line = Vec::new();
            loop {
                line.clear();
                let Ok(bytes) = reader.read_until(b'\n', &mut line) else {
                    break;
                };
                if bytes == 0 || line.last() != Some(&b'\n') {
                    break;
                }
                self.offsets[i] += bytes as u64;
                if let Ok(record) = serde_json::from_slice(&line) {
                    fold(&mut self.state, record);
                }
            }
        }
        self.generations = Some(generations);
        &self.state
    }
}

pub(crate) fn append<T: Serialize>(path: &Path, max_bytes: u64, record: &T) {
    if let Err(err) = append_rotating_jsonl(path, max_bytes, record) {
        tracing::debug!(path = %path.display(), error = %err, "rotating log append failed");
    }
}

pub(crate) fn visit_records<T: DeserializeOwned>(path: &Path, mut visit: impl FnMut(T)) {
    let rotated = rotated_path(path);
    for path in [rotated.as_path(), path] {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        #[cfg(any(test, feature = "testkit"))]
        testkit::record_open();
        let mut reader = std::io::BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Ok(record) = serde_json::from_slice(&line) {
                        visit(record);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
}

pub(crate) fn append_rotating_jsonl<T: Serialize>(
    path: &Path,
    max_bytes: u64,
    record: &T,
) -> std::io::Result<()> {
    rotate_if_needed(path, max_bytes)?;
    let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    line.push(b'\n');
    atomic::append_record_bytes(path, &line).map_err(std::io::Error::other)
}

fn rotate_if_needed(path: &Path, max_bytes: u64) -> std::io::Result<()> {
    if !path
        .metadata()
        .is_ok_and(|metadata| metadata.len() >= max_bytes)
    {
        return Ok(());
    }
    let Some(_lock) = try_acquire_rotation_lock(path)? else {
        return Ok(());
    };
    if !path
        .metadata()
        .is_ok_and(|metadata| metadata.len() >= max_bytes)
    {
        return Ok(());
    }
    std::fs::rename(path, rotated_path(path))
}

pub(crate) fn rotated_path(path: &Path) -> PathBuf {
    path.with_file_name(format!("{}.1.jsonl", log_stem(path)))
}

fn lock_path(path: &Path) -> PathBuf {
    path.with_file_name(format!("{}.rotate.lock", log_stem(path)))
}

fn log_stem(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            name.strip_suffix(".jsonl")
                .filter(|stem| !stem.is_empty())
                .unwrap_or(name)
        })
        .unwrap_or("log")
}

fn try_acquire_rotation_lock(
    path: &Path,
) -> std::io::Result<Option<crate::disk::lock::WorkspaceLock>> {
    crate::disk::lock::WorkspaceLock::try_acquire(&lock_path(path)).map_err(std::io::Error::other)
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testkit {
    use std::cell::Cell;

    thread_local! {
        static OPENS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn record_open() {
        OPENS.set(OPENS.get() + 1);
    }

    pub fn open_count() -> usize {
        OPENS.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::time::{Duration, SystemTime};

    fn refresh(reader: &mut IncrementalFold<Vec<u64>>) -> Vec<u64> {
        reader.refresh(|seen, n: u64| seen.push(n)).clone()
    }

    #[test]
    fn incremental_unchanged_and_append_open_only_needed_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        std::fs::write(rotated_path(&path), b"1\n").unwrap();
        std::fs::write(&path, b"2\n").unwrap();
        let mut reader = IncrementalFold::new(path.clone());
        let base = testkit::open_count();
        assert_eq!(refresh(&mut reader), [1, 2]);
        assert_eq!(testkit::open_count() - base, 2);
        for _ in 0..3 {
            assert_eq!(refresh(&mut reader), [1, 2]);
        }
        assert_eq!(testkit::open_count() - base, 2);
        append(&path, 1024, &3);
        assert_eq!(refresh(&mut reader), [1, 2, 3]);
        assert_eq!(testkit::open_count() - base, 3);
        assert_eq!(refresh(&mut reader), [1, 2, 3]);
        assert_eq!(testkit::open_count() - base, 3);
    }

    #[test]
    fn incremental_waits_for_newline_and_skips_bad_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        std::fs::write(&path, b"1\ninvalid\n2").unwrap();
        let mut reader = IncrementalFold::new(path.clone());
        assert_eq!(refresh(&mut reader), [1]);
        assert_eq!(refresh(&mut reader), [1]);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        assert_eq!(refresh(&mut reader), [1, 2]);
        assert_eq!(refresh(&mut reader), [1, 2]);
    }

    #[test]
    fn incremental_resets_on_rotation_replacement_truncation_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        append(&path, 1, &1);
        append(&path, 1, &222);
        let mut reader = IncrementalFold::new(path.clone());
        assert_eq!(refresh(&mut reader), [1, 222]);
        append(&path, 1, &333);
        let mut full = Vec::new();
        visit_records::<u64>(&path, |n| full.push(n));
        assert_eq!(refresh(&mut reader), full);
        let replacement = dir.path().join("replacement");
        std::fs::write(&replacement, b"4\n").unwrap();
        std::fs::rename(replacement, rotated_path(&path)).unwrap();
        assert_eq!(refresh(&mut reader), [4, 333]);
        std::fs::write(&path, b"5\n").unwrap();
        assert_eq!(refresh(&mut reader), [4, 5]);
        std::fs::remove_file(rotated_path(&path)).unwrap();
        assert_eq!(refresh(&mut reader), [5]);
        std::fs::remove_file(&path).unwrap();
        assert!(refresh(&mut reader).is_empty());
        append(&path, 1024, &6);
        assert_eq!(refresh(&mut reader), [6]);
    }

    #[test]
    fn incremental_resets_when_the_rotated_generation_grows_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let rotated = rotated_path(&path);
        std::fs::write(&rotated, b"1\n").unwrap();
        std::fs::write(&path, b"2\n").unwrap();
        let mut reader = IncrementalFold::new(path.clone());
        assert_eq!(refresh(&mut reader), [1, 2]);
        OpenOptions::new()
            .append(true)
            .open(&rotated)
            .unwrap()
            .write_all(b"3\n")
            .unwrap();
        assert_eq!(refresh(&mut reader), [1, 3, 2]);
    }

    #[test]
    fn appends_jsonl_and_rotates_one_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        let cap = b"{\"n\":1}\n".len() as u64;

        append_rotating_jsonl(&path, cap, &serde_json::json!({ "n": 1 })).unwrap();
        append_rotating_jsonl(&path, cap, &serde_json::json!({ "n": 2 })).unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("binding.log.1.jsonl")).unwrap(),
            "{\"n\":1}\n"
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{\"n\":2}\n");
    }

    #[test]
    fn visitor_streams_rotated_then_active_and_skips_bad_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        append(&path, 16, &serde_json::json!({ "n": 1 }));
        append(&path, 16, &serde_json::json!({ "n": 2 }));
        append(&path, 16, &serde_json::json!({ "n": 3 }));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"not-json\n{\"n\":4}\n")
            .unwrap();

        let base = testkit::open_count();
        let mut seen = Vec::new();
        visit_records::<serde_json::Value>(&path, |record| {
            seen.push(record["n"].as_u64().unwrap());
        });

        assert_eq!(seen, vec![1, 2, 3, 4]);
        assert_eq!(testkit::open_count() - base, 2);
    }

    #[test]
    fn visitor_skips_missing_rotated_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        append(&path, 1024, &serde_json::json!({ "n": 1 }));

        let base = testkit::open_count();
        let mut seen = Vec::new();
        visit_records::<serde_json::Value>(&path, |record| {
            seen.push(record["n"].as_u64().unwrap());
        });

        assert_eq!(seen, vec![1]);
        assert_eq!(testkit::open_count() - base, 1);
    }

    #[test]
    fn visitor_skips_non_utf8_lines_without_aborting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        std::fs::write(&path, b"{\"n\":1}\n\xff\xfe\n{\"n\":2}\n").unwrap();

        let mut seen = Vec::new();
        visit_records::<serde_json::Value>(&path, |record| {
            seen.push(record["n"].as_u64().unwrap());
        });

        assert_eq!(seen, vec![1, 2]);
    }

    #[test]
    fn rotate_if_needed_preserves_rotated_file_when_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        let rotated = rotated_path(&path);
        std::fs::write(&rotated, b"{\"n\":1}\n").unwrap();
        std::fs::create_dir(&path).unwrap();

        let err = rotate_if_needed(&path, 0).expect_err("renaming dir over file must fail");
        assert!(err.raw_os_error().is_some());
        assert_eq!(std::fs::read(&rotated).unwrap(), b"{\"n\":1}\n");
    }

    #[test]
    fn rotation_lock_keeps_live_holder_exclusive_and_recovers_unlocked_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.log.jsonl");
        let lock = lock_path(&path);

        let first = try_acquire_rotation_lock(&path).unwrap();
        assert!(first.is_some());
        OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .unwrap();
        assert!(
            try_acquire_rotation_lock(&path).unwrap().is_none(),
            "an aged lock held by a live process must remain exclusive"
        );
        drop(first);

        std::fs::write(&lock, b"").unwrap();
        let recovered = try_acquire_rotation_lock(&path).unwrap();
        assert!(
            recovered.is_some(),
            "an unlocked lock file left by a crashed process must be acquirable immediately"
        );
    }

    #[test]
    fn non_jsonl_paths_use_distinct_rotated_and_lock_names() {
        let dir = tempfile::tempdir().unwrap();
        let foo = dir.path().join("foo.log");
        let bar = dir.path().join("bar.log");

        assert_ne!(rotated_path(&foo), rotated_path(&bar));
        assert_ne!(lock_path(&foo), lock_path(&bar));

        append_rotating_jsonl(&bar, 1, &serde_json::json!({ "src": "bar-1" })).unwrap();
        append_rotating_jsonl(&bar, 1, &serde_json::json!({ "src": "bar-2" })).unwrap();
        append_rotating_jsonl(&foo, 1, &serde_json::json!({ "src": "foo-1" })).unwrap();
        append_rotating_jsonl(&foo, 1, &serde_json::json!({ "src": "foo-2" })).unwrap();

        assert_eq!(
            std::fs::read_to_string(rotated_path(&bar)).unwrap(),
            "{\"src\":\"bar-1\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(rotated_path(&foo)).unwrap(),
            "{\"src\":\"foo-1\"}\n"
        );
    }
}
