use std::cell::Cell;

use super::*;

fn stamp(inode: u64, len: u64, modified_nanos: u32) -> FileStamp {
    FileStamp {
        len,
        modified_secs: 100,
        modified_nanos,
        device: 1,
        inode,
    }
}

fn read(
    cache: &KeyedParseCache<u64>,
    path: &str,
    stamp: Option<FileStamp>,
    bytes: &[u8],
    reads: &Cell<usize>,
) -> Option<Arc<u64>> {
    cache
        .read_entry(
            Path::new(path),
            stamp,
            || {
                reads.set(reads.get() + 1);
                Ok(bytes.to_vec())
            },
            |bytes| serde_json::from_slice(bytes).ok(),
        )
        .unwrap()
}

#[test]
fn warm_paths_share_values_and_cache_missing_and_malformed_outcomes() {
    let cache = KeyedParseCache::default();
    let reads = Cell::new(0);
    let first = read(&cache, "valid", Some(stamp(1, 1, 0)), b"1", &reads).unwrap();
    read(&cache, "missing", None, b"", &reads);
    read(&cache, "malformed", Some(stamp(2, 1, 0)), b"{", &reads);
    let warm = read(&cache, "valid", Some(stamp(1, 1, 0)), b"2", &reads).unwrap();
    read(&cache, "missing", None, b"", &reads);
    read(&cache, "malformed", Some(stamp(2, 1, 0)), b"{", &reads);
    assert_eq!(
        (
            Arc::ptr_eq(&first, &warm),
            reads.get(),
            cache.entries.borrow().len()
        ),
        (true, 2, 3),
    );
}

#[test]
fn changed_identity_reloads_each_outcome() {
    let cache = KeyedParseCache::default();
    let reads = Cell::new(0);
    let mut values = Vec::new();
    for (identity, bytes) in [
        (None, b"".as_slice()),
        (Some(stamp(1, 1, 0)), b"1"),
        (Some(stamp(2, 1, 0)), b"2"),
        (Some(stamp(2, 2, 0)), b"12"),
        (Some(stamp(2, 2, 1)), b"13"),
        (Some(stamp(2, 1, 2)), b"{"),
        (Some(stamp(2, 1, 3)), b"4"),
    ] {
        values.push(
            read(&cache, "file", identity, bytes, &reads)
                .as_deref()
                .copied(),
        );
        read(&cache, "file", identity, bytes, &reads);
    }
    assert_eq!(
        (values, reads.get()),
        (
            vec![None, Some(1), Some(2), Some(12), Some(13), None, Some(4)],
            6
        ),
    );
}

#[test]
fn io_failures_are_retried_without_caching_them() {
    let cache = KeyedParseCache::<u64>::default();
    let path = Path::new("file");
    for _ in 0..2 {
        let error = cache
            .read_entry(
                path,
                Some(stamp(1, 1, 0)),
                || Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                |_| panic!("an I/O failure must not parse"),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(cache.entries.borrow().is_empty());
    }
    let reads = Cell::new(0);
    read(&cache, "file", Some(stamp(1, 1, 0)), b"1", &reads);
    read(&cache, "file", Some(stamp(1, 1, 0)), b"1", &reads);
    assert_eq!(reads.get(), 1, "a recovered file must become warm");
}

#[test]
fn churn_is_bounded_and_repeated_keys_do_not_fill_the_eviction_queue() {
    let cache = KeyedParseCache::default();
    let reads = Cell::new(0);
    for round in 0..10 {
        for slot in 0..200 {
            let path = format!("{round}/{slot}");
            for _ in 0..2 {
                read(&cache, &path, None, b"", &reads);
            }
        }
    }
    assert_eq!(cache.entries.borrow().len(), KEYED_CACHE_LIMIT);
    assert_eq!(cache.order.borrow().len(), KEYED_CACHE_LIMIT);
    assert_eq!(reads.get(), 0);
}

#[test]
fn try_read_evicts_on_parse_error_without_caching_it_and_clear_resets() {
    let cache = KeyedParseCache::<u64>::default();
    let path = Path::new("file");
    let reads = Cell::new(0);
    let first = cache
        .try_read_entry(
            path,
            Some(stamp(1, 1, 0)),
            || {
                reads.set(reads.get() + 1);
                Ok(b"7".to_vec())
            },
            |err| err.to_string(),
            |bytes| {
                serde_json::from_slice::<u64>(bytes)
                    .map(Some)
                    .map_err(|err| err.to_string())
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(*first, 7);
    assert_eq!(cache.entries.borrow().len(), 1);
    assert_eq!(cache.order.borrow().len(), 1);

    for _ in 0..2 {
        let err = cache
            .try_read_entry(
                path,
                Some(stamp(2, 1, 0)),
                || {
                    reads.set(reads.get() + 1);
                    Ok(b"{".to_vec())
                },
                |err| err.to_string(),
                |bytes| {
                    serde_json::from_slice::<u64>(bytes)
                        .map(Some)
                        .map_err(|err| err.to_string())
                },
            )
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(cache.entries.borrow().is_empty());
        assert!(cache.order.borrow().is_empty());
    }
    assert_eq!(reads.get(), 3);

    let recovered = cache
        .try_read_entry(
            path,
            Some(stamp(1, 1, 0)),
            || {
                reads.set(reads.get() + 1);
                Ok(b"9".to_vec())
            },
            |err| err.to_string(),
            |bytes| {
                serde_json::from_slice::<u64>(bytes)
                    .map(Some)
                    .map_err(|err| err.to_string())
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(*recovered, 9);
    assert_eq!(reads.get(), 4);

    cache.clear();
    assert!(cache.entries.borrow().is_empty());
    assert!(cache.order.borrow().is_empty());
}

#[test]
fn parse_cache_rejects_zero_stamp_and_does_not_serve_deleted_files() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.json");
    let stamped = StampedPath::of(&missing);
    let cache = ParseCache::<u64>::new();
    cache.store_stamped(&stamped, Arc::new(7));
    assert!(
        cache.get_stamped(&stamped).is_none(),
        "an all-zero error stamp must never hit the cache"
    );

    let race_path = dir.path().join("race.json");
    let writer_path = race_path.clone();
    let writer = std::thread::spawn(move || {
        for _ in 0..500 {
            let _ = std::fs::write(&writer_path, b"42");
            let _ = std::fs::remove_file(&writer_path);
        }
    });
    for _ in 0..500 {
        let _ = cache.read_stamped_json(&race_path);
    }
    writer.join().unwrap();
    let _ = std::fs::remove_file(&race_path);
    assert!(
        cache.read_stamped_json(&race_path).is_none(),
        "deleted file must not be served from a cached zero stamp"
    );
}

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct VersionedLaneRecord {
    version: u32,
    value: u32,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct UnversionedLaneRecord {
    tag: String,
}

fn read_versioned_lane(path: &Path) -> Arc<VersionedLaneRecord> {
    read_json_cache_matching(path, |record: &VersionedLaneRecord| record.version == 2)
}

#[test]
fn versioned_json_cache_sees_same_thread_external_and_version_mismatch_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("versioned-lane.json");

    let before = testkit::lane_read_counts();
    let missing = read_versioned_lane(&path);
    assert_eq!(*missing, VersionedLaneRecord::default());
    assert_eq!(testkit::lane_read_counts().1 - before.1, 0);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &VersionedLaneRecord {
            version: 2,
            value: 10,
        },
    )
    .unwrap();
    let first_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    let before = testkit::lane_read_counts();
    let first = read_versioned_lane(&path);
    let warm = read_versioned_lane(&path);
    assert_eq!(first.value, 10);
    assert!(Arc::ptr_eq(&first, &warm));
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &VersionedLaneRecord {
            version: 2,
            value: 20,
        },
    )
    .unwrap();
    let before = testkit::lane_read_counts();
    let after_same_thread = read_versioned_lane(&path);
    assert_eq!(after_same_thread.value, 20);
    assert!(!Arc::ptr_eq(&first, &after_same_thread));
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    let ext_path = path.clone();
    std::thread::spawn(move || {
        let tmp = ext_path.with_extension("ext.tmp");
        let body = serde_json::to_vec(&VersionedLaneRecord {
            version: 2,
            value: 30,
        })
        .unwrap();
        let mut file = std::fs::File::create(&tmp).unwrap();
        io::Write::write_all(&mut file, &body).unwrap();
        file.set_modified(first_mtime).unwrap();
        drop(file);
        std::fs::rename(&tmp, &ext_path).unwrap();
    })
    .join()
    .unwrap();

    let before = testkit::lane_read_counts();
    let after_external = read_versioned_lane(&path);
    assert_eq!(after_external.value, 30);
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &VersionedLaneRecord {
            version: 99,
            value: 40,
        },
    )
    .unwrap();
    let before = testkit::lane_read_counts();
    let wrong_version = read_versioned_lane(&path);
    let wrong_version_again = read_versioned_lane(&path);
    assert_eq!(*wrong_version, VersionedLaneRecord::default());
    assert!(Arc::ptr_eq(&wrong_version, &wrong_version_again));
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &VersionedLaneRecord {
            version: 2,
            value: 50,
        },
    )
    .unwrap();
    let before = testkit::lane_read_counts();
    let recovered = read_versioned_lane(&path);
    assert_eq!(recovered.value, 50);
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    std::fs::remove_file(&path).unwrap();
    let before = testkit::lane_read_counts();
    let deleted = read_versioned_lane(&path);
    assert_eq!(*deleted, VersionedLaneRecord::default());
    assert_eq!(testkit::lane_read_counts().1 - before.1, 0);
}

fn read_unversioned_lane(path: &Path) -> Arc<Option<UnversionedLaneRecord>> {
    read_json_cache_matching(path, Option::is_some)
}

#[test]
fn unversioned_json_cache_opt_tracks_absence_writes_and_deletions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unversioned-lane.json");

    let before = testkit::lane_read_counts();
    assert!(read_unversioned_lane(&path).is_none());
    assert_eq!(testkit::lane_read_counts().1 - before.1, 0);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &UnversionedLaneRecord {
            tag: "aaa".to_owned(),
        },
    )
    .unwrap();
    let first_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    let before = testkit::lane_read_counts();
    let first = read_unversioned_lane(&path);
    let warm = read_unversioned_lane(&path);
    assert_eq!((*first).as_ref().unwrap().tag, "aaa");
    assert!(Arc::ptr_eq(&first, &warm));
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    let ext_path = path.clone();
    std::thread::spawn(move || {
        let tmp = ext_path.with_extension("ext.tmp");
        let body = serde_json::to_vec(&UnversionedLaneRecord {
            tag: "bbb".to_owned(),
        })
        .unwrap();
        let mut file = std::fs::File::create(&tmp).unwrap();
        io::Write::write_all(&mut file, &body).unwrap();
        file.set_modified(first_mtime).unwrap();
        drop(file);
        std::fs::rename(&tmp, &ext_path).unwrap();
    })
    .join()
    .unwrap();

    let before = testkit::lane_read_counts();
    let replaced = read_unversioned_lane(&path);
    assert_eq!((*replaced).as_ref().unwrap().tag, "bbb");
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    let corrupt_tmp = path.with_extension("corrupt.tmp");
    std::fs::write(&corrupt_tmp, b"{").unwrap();
    std::fs::rename(&corrupt_tmp, &path).unwrap();
    let before = testkit::lane_read_counts();
    assert!(read_unversioned_lane(&path).is_none());
    assert!(read_unversioned_lane(&path).is_none());
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);

    std::fs::remove_file(&path).unwrap();
    let before = testkit::lane_read_counts();
    assert!(read_unversioned_lane(&path).is_none());
    assert_eq!(testkit::lane_read_counts().1 - before.1, 0);

    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &UnversionedLaneRecord {
            tag: "ccc".to_owned(),
        },
    )
    .unwrap();
    let before = testkit::lane_read_counts();
    let recreated = read_unversioned_lane(&path);
    assert_eq!((*recreated).as_ref().unwrap().tag, "ccc");
    assert_eq!(testkit::lane_read_counts().1 - before.1, 1);
}

struct AppendOnRead {
    file: std::fs::File,
    path: PathBuf,
    before_first_read: Option<&'static [u8]>,
    at_eof: Option<&'static [u8]>,
}

impl io::Read for AppendOnRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(tail) = self.before_first_read.take() {
            let mut writer = std::fs::OpenOptions::new().append(true).open(&self.path)?;
            io::Write::write_all(&mut writer, tail)?;
        }
        let read = self.file.read(buf)?;
        if read == 0
            && let Some(tail) = self.at_eof.take()
        {
            let mut writer = std::fs::OpenOptions::new().append(true).open(&self.path)?;
            io::Write::write_all(&mut writer, tail)?;
        }
        Ok(read)
    }
}

#[test]
fn read_stamped_bytes_stats_handle_before_reading_so_appends_force_reparse() {
    let dir = tempfile::tempdir().unwrap();
    let eof_path = dir.path().join("append-after-eof.log");
    std::fs::write(&eof_path, b"line-1\n").unwrap();

    let cache = KeyedParseCache::<String>::default();
    let initial_stamp = FileStamp::from_metadata(&std::fs::metadata(&eof_path).unwrap());
    let mut observed_stamp = None;
    let first = cache
        .try_read_entry_stamped(
            &eof_path,
            Some(initial_stamp),
            || {
                let mut reader = AppendOnRead {
                    file: std::fs::File::open(&eof_path)?,
                    path: eof_path.clone(),
                    before_first_read: None,
                    at_eof: Some(b"line-2\n"),
                };
                let (stamp, bytes) = read_stamped_from(&mut reader, |r| {
                    Ok(FileStamp::from_metadata(&r.file.metadata()?))
                })?;
                observed_stamp = Some((stamp, bytes.len()));
                Ok((stamp, bytes))
            },
            std::convert::identity,
            |bytes| Ok(String::from_utf8(bytes.to_vec()).ok()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(first.as_str(), "line-1\n");
    let (stored_stamp, parsed_len) = observed_stamp.unwrap();
    assert!(
        stored_stamp.len <= parsed_len as u64,
        "stored stamp len {} must never exceed parsed bytes len {}",
        stored_stamp.len,
        parsed_len,
    );

    let after_append = cache
        .read_with(&eof_path, |bytes| String::from_utf8(bytes.to_vec()).ok())
        .unwrap()
        .unwrap();
    assert_eq!(
        after_append.as_str(),
        "line-1\nline-2\n",
        "an append landing after EOF must invalidate the cached parse on the next read",
    );

    let mid_path = dir.path().join("append-between-stat-and-read.log");
    std::fs::write(&mid_path, b"part-1\n").unwrap();
    let mid_stamp = FileStamp::from_metadata(&std::fs::metadata(&mid_path).unwrap());
    let mut mid_observed = None;
    let first_mid = cache
        .try_read_entry_stamped(
            &mid_path,
            Some(mid_stamp),
            || {
                let mut reader = AppendOnRead {
                    file: std::fs::File::open(&mid_path)?,
                    path: mid_path.clone(),
                    before_first_read: Some(b"part-2\n"),
                    at_eof: None,
                };
                let (stamp, bytes) = read_stamped_from(&mut reader, |r| {
                    Ok(FileStamp::from_metadata(&r.file.metadata()?))
                })?;
                mid_observed = Some((stamp, bytes.len()));
                Ok((stamp, bytes))
            },
            std::convert::identity,
            |bytes| Ok(String::from_utf8(bytes.to_vec()).ok()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(first_mid.as_str(), "part-1\npart-2\n");
    let (mid_stored, mid_parsed_len) = mid_observed.unwrap();
    assert!(mid_stored.len < mid_parsed_len as u64);

    let settled = cache
        .read_with(&mid_path, |bytes| String::from_utf8(bytes.to_vec()).ok())
        .unwrap()
        .unwrap();
    assert_eq!(settled.as_str(), "part-1\npart-2\n");
    assert!(!Arc::ptr_eq(&first_mid, &settled));
}
