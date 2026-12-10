//! Disk-write primitives and local temp-file hygiene.
//!
//! Write shapes cover every disk write in the project:
//!
//! - [`write_temp_then_rename`] (cold-path durable) and [`write_temp_then_rename_cache`]
//!   (rename-atomic, no fsync) for whole files.
//! - `publish_staged_no_replace` for already-synced staged files or directories.
//! - `publish_staged_replace` for staged files needing a durable replacement.
//! - [`append_record_bytes`] for the event log — one `write()` per record, no fsync; durability
//!   rides the write tail's debounced `sync_file_data` group barrier and the pre-rotation sync.
//!
//! No module hand-rolls its own atomic dance, and every fsync syscall in the
//! project lives in this file (CI grep), counted through `testkit`. Frame
//! *encoding* lives with its decoder in [`crate::store::event_log`]; this
//! module owns the syscall discipline alone.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

#[derive(Debug, thiserror::Error)]
pub enum AtomicErr {
    #[error("destination already exists: {path}; nothing replaced")]
    Exists { path: PathBuf },
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl AtomicErr {
    fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, AtomicErr>;

/// Write raw bytes to `path` via a same-directory temp file followed by an
/// atomic rename. fsync is applied to the temp file before the rename.
/// Used by writers (TOML, anything pre-serialised) that own their own
/// encoding; JSON callers prefer [`write_temp_then_rename`].
/// Renaming over `path` replaces a symlink with a regular file; resolve the link first to write
/// through it.
#[must_use = "durability barrier; check the result"]
pub fn write_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, None, |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

/// Durably replace a file with an exact mode, independent of the caller's umask.
pub(crate) fn write_bytes_atomically_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, Some(mode), |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

/// Durably publish complete bytes without replacing an existing destination.
/// The caller prepares the parent directory.
pub(crate) fn write_bytes_if_absent_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    match write_bytes_new_mode(path, bytes, mode) {
        Err(AtomicErr::Exists { .. }) => sync_parent_dir(path),
        written => written,
    }
}

/// Durably publish complete bytes under a name no entry holds yet: a taken name
/// is [`AtomicErr::Exists`] and keeps its own bytes. The caller prepares the
/// parent directory.
pub(crate) fn write_bytes_new_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let tmp = temp_sibling(path);
    let _guard = TempFileGuard::new(tmp.clone());
    write_temp_file(&tmp, Fsync::Durable, Some(mode), |writer| {
        writer.write_all(bytes).map_err(AtomicErr::io(&tmp))
    })?;
    match std::fs::hard_link(&tmp, path) {
        Ok(()) => sync_parent_dir(path),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(AtomicErr::Exists {
            path: path.to_owned(),
        }),
        Err(source) => Err(AtomicErr::io(path)(source)),
    }
}

/// Publish a staged file or directory without replacing any destination entry.
/// The caller syncs the contents and prepares the parent on the same filesystem.
#[must_use = "durability barrier; check the result"]
pub(crate) fn publish_staged_no_replace(staged: &Path, destination: &Path) -> Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        staged,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|error| {
        let source = io::Error::from(error);
        if source.kind() == io::ErrorKind::AlreadyExists {
            AtomicErr::Exists {
                path: destination.to_owned(),
            }
        } else {
            AtomicErr::io(destination)(source)
        }
    })?;
    sync_parent_dir(destination)
}

/// Sync a complete staged file, replace the destination, and sync its parent.
/// The caller prepares both paths on the same filesystem.
#[must_use = "durability barrier; check the result"]
pub(crate) fn publish_staged_replace(staged: &Path, destination: &Path) -> Result<()> {
    sync_file_data(staged)?;
    std::fs::rename(staged, destination).map_err(AtomicErr::io(destination))?;
    sync_parent_dir(destination)
}

/// Create a directory with an exact mode and durable parent entries.
/// Missing ancestors follow the process umask.
pub(crate) fn create_dir_all_mode(path: &Path, mode: u32) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let missing = parent
            .ancestors()
            .take_while(|ancestor| !ancestor.is_dir())
            .collect::<Vec<_>>();
        std::fs::create_dir_all(parent).map_err(AtomicErr::io(parent))?;
        for ancestor in missing.into_iter().rev() {
            sync_parent_dir(ancestor)?;
        }
    }
    match std::fs::create_dir(path) {
        Ok(()) => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .map_err(AtomicErr::io(path))?;
            sync_parent_dir(path)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(source) => Err(AtomicErr::io(path)(source)),
    }
}

/// Append a record, setting the exact mode only when creating its file.
/// The caller prepares the parent directory.
pub(crate) fn append_record_bytes_mode(path: &Path, line: &[u8], mode: u32) -> Result<()> {
    let (mut file, created) = match OpenOptions::new()
        .create_new(true)
        .append(true)
        .mode(mode)
        .open(path)
    {
        Ok(file) => {
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(AtomicErr::io(path))?;
            (file, true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (
            OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(AtomicErr::io(path))?,
            false,
        ),
        Err(source) => return Err(AtomicErr::io(path)(source)),
    };
    file.write_all(line).map_err(AtomicErr::io(path))?;
    if created {
        sync_parent_dir(path)?;
    }
    Ok(())
}

/// Write pre-serialized cache bytes through temp+rename without fsync. This is
/// the raw-byte twin of [`write_temp_then_rename_cache`] for callers that must
/// reuse one serialization for content comparison and publication.
pub(crate) fn write_cache_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, None, |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

/// Copy what `source` reads to `path` through temp+rename without fsync: a
/// reader sees the old file or the whole copy, never a partial one.
pub(super) fn copy_cache_atomically(path: &Path, source: &mut impl io::Read) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, None, |writer, tmp| {
        io::copy(source, writer)
            .map(drop)
            .map_err(AtomicErr::io(tmp))
    })
}

/// Write executable bytes through a mode-0755 temp file and atomically rename
/// it into place. The executable mode is present as soon as the destination
/// becomes visible.
#[must_use = "durability barrier; check the result"]
pub fn write_executable_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, Some(0o755), |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

/// Copy an executable through a durable mode-0755 temp, checking it before publication.
#[must_use = "durability barrier; check the result"]
pub(crate) fn copy_executable_atomically<E: From<AtomicErr>>(
    src: &Path,
    dst: &Path,
    check: impl FnOnce(&Path) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    publish_temp(dst, Fsync::Durable, |tmp| {
        copy_executable_temp(src, tmp)?;
        check(tmp)
    })
}

fn copy_executable_temp(src: &Path, tmp: &Path) -> Result<()> {
    let mut source = File::open(src).map_err(AtomicErr::io(src))?;
    let mut destination = create_temp_file(tmp, Some(0o755)).map_err(AtomicErr::io(tmp))?;
    io::copy(&mut source, &mut destination).map_err(|source| {
        AtomicErr::io(tmp)(io::Error::new(
            source.kind(),
            format!("copying from {}: {source}", src.display()),
        ))
    })?;
    testkit::count_fsync();
    destination.sync_all().map_err(AtomicErr::io(tmp))
}

/// Atomically replace `dst` with a hardlink to the executable at `src`.
/// Filesystems that reject the link fall back to an executable byte copy.
#[must_use = "durability barrier; check the result"]
pub(crate) fn link_executable_atomically(src: &Path, dst: &Path) -> Result<()> {
    publish_temp(dst, Fsync::Durable, |tmp| {
        if std::fs::hard_link(src, tmp).is_err() {
            copy_executable_temp(src, tmp)?;
        }
        Ok(())
    })
}

/// Publish a symlink, to a file or a directory alike, through a sibling rename and durable
/// parent barrier, replacing whatever entry `link` names.
pub(crate) fn symlink_atomically(target: &Path, link: &Path) -> Result<()> {
    publish_temp(link, Fsync::Durable, |tmp| {
        std::os::unix::fs::symlink(target, tmp).map_err(AtomicErr::io(tmp))
    })
}

/// Whether a temp+rename write fsyncs before it becomes observable.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fsync {
    /// fsync the temp file and the parent dir — survives power loss. For
    /// cold-path durable state: trust grants, notification handlers, workspace
    /// records, hook installs, the rotation carryover. Cold paths keep the
    /// fsync even where the same-host argument would allow relaxing it,
    /// because removing it there buys nothing.
    Durable,
    /// Skip both fsyncs. The rename stays atomic (a reader never sees a torn
    /// file), but the write is not crash-durable.
    Skip,
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        TempFileGuard { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Write `value` as pretty JSON to `path` via a same-directory temp file
/// followed by an atomic rename. fsync is applied to the temp file before
/// the rename. Caller has already created `path.parent()`.
#[must_use = "durability barrier; check the result"]
pub fn write_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, None)
}

/// Like [`write_temp_then_rename`], but the temp file is created and renamed
/// with mode 0600. Used for plaintext secret caches.
#[must_use = "durability barrier; check the result"]
pub(crate) fn write_private_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, Some(0o600))
}

/// Like [`write_temp_then_rename`] but skips the temp-file and parent-dir
/// fsyncs. For everything whose correctness rides rename atomicity rather
/// than crash durability: liveness files (sidebar heartbeats, agent activity),
/// and rebuilt-on-next-tick caches
/// (snapshots, diff stats, the agent-context sidecar). Two fsyncs per write
/// add disk latency to paths the UI (or a hook) waits on, and for these
/// files "survives a power cut" buys nothing — the rename is still atomic,
/// so a reader never sees a torn file.
pub fn write_temp_then_rename_cache<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Pretty, None)
}

/// A cache-class file that is missing or unreadable reads as its default.
pub(crate) fn read_json_cache<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Like [`write_temp_then_rename_cache`] but emits compact JSON. Use for large
/// rebuilt caches where human-readable formatting materially affects size.
pub fn write_temp_then_rename_cache_compact<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Compact, None)
}

/// Publish compact checkpoint JSON without creating a directory or syncing.
/// A missing runtime directory skips publication; other failures propagate.
pub(crate) fn write_checkpoint<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let publish = publish_temp_existing(path, Fsync::Skip, |tmp| {
        write_temp_file(tmp, Fsync::Skip, None, |writer| {
            serde_json::to_writer(&mut *writer, value)?;
            writer.write_all(b"\n").map_err(AtomicErr::io(tmp))
        })
    });
    match publish {
        Err(AtomicErr::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[derive(Clone, Copy)]
enum JsonStyle {
    Pretty,
    Compact,
}

fn write_temp_then_rename_with<T: Serialize>(
    path: &Path,
    value: &T,
    fsync: Fsync,
    style: JsonStyle,
    mode: Option<u32>,
) -> Result<()> {
    replace_whole_file(path, fsync, mode, |writer, tmp| {
        match style {
            JsonStyle::Pretty => serde_json::to_writer_pretty(&mut *writer, value)?,
            JsonStyle::Compact => serde_json::to_writer(&mut *writer, value)?,
        }
        writer.write_all(b"\n").map_err(AtomicErr::io(tmp))
    })
}

fn replace_whole_file(
    path: &Path,
    fsync: Fsync,
    mode: Option<u32>,
    encode: impl FnOnce(&mut BufWriter<File>, &Path) -> Result<()>,
) -> Result<()> {
    publish_temp(path, fsync, |tmp| {
        write_temp_file(tmp, fsync, mode, |writer| encode(writer, tmp))
    })
}

fn write_temp_file(
    tmp: &Path,
    fsync: Fsync,
    mode: Option<u32>,
    encode: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    let file = create_temp_file(tmp, mode).map_err(AtomicErr::io(tmp))?;
    let mut writer = BufWriter::new(file);
    encode(&mut writer)?;
    let file = writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)
        .map_err(AtomicErr::io(tmp))?;
    if fsync == Fsync::Durable {
        testkit::count_fsync();
        file.sync_all().map_err(AtomicErr::io(tmp))?;
    }
    Ok(())
}

fn publish_temp<E: From<AtomicErr>>(
    path: &Path,
    fsync: Fsync,
    materialize: impl FnOnce(&Path) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(AtomicErr::io(parent))?;
    }
    publish_temp_existing(path, fsync, materialize)
}

fn publish_temp_existing<E: From<AtomicErr>>(
    path: &Path,
    fsync: Fsync,
    materialize: impl FnOnce(&Path) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let tmp = temp_sibling(path);
    let mut temp_guard = TempFileGuard::new(tmp.clone());
    materialize(&tmp)?;
    std::fs::rename(&tmp, path).map_err(AtomicErr::io(path))?;
    // POSIX rename is a successful no-op when temp and destination are
    // hardlinks to the same inode. In the replacement case temp is absent.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(AtomicErr::io(&tmp)(source).into()),
    }
    temp_guard.disarm();
    if fsync == Fsync::Durable {
        sync_parent_dir(path)?;
    }
    Ok(())
}

fn create_temp_file(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let file = options.open(path)?;
    if let Some(mode) = mode {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(file)
}

/// Append one pre-encoded record to `path` with one `write_all` per record.
///
/// The frame encoding (and its decoder) live in
/// [`crate::store::event_log`]; this owns only the append discipline: one
/// `write_all` per record, and a parent-dir sync when the append creates the
/// file (file *existence* stays durable). The record itself carries no
/// fsync — appended bytes ride the page cache until the write tail's
/// debounced `sync_file_data` group barrier, or the pre-rename sync in
/// `event_log`'s rotation. Recovery in
/// [`crate::store::event_log::read_all`] tolerates a torn trailing record,
/// and the frame CRC makes a power-cut's lost writeback read as
/// deterministic corruption for `repair` to truncate.
#[must_use = "durability barrier; check the result"]
pub fn append_record_bytes(path: &Path, line: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(AtomicErr::io(parent))?;
    }
    let first_create = !path.exists();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(AtomicErr::io(path))?;
    file.write_all(line).map_err(AtomicErr::io(path))?;
    if first_create {
        sync_parent_dir(path)?;
    }
    Ok(())
}

/// fdatasync `path` — the group-commit barrier for relaxed appends. One call
/// flushes every dirty page on the inode regardless of which process wrote
/// them, so a single caller per interval makes the whole fleet's appends
/// durable.
#[must_use = "durability barrier; check the result"]
pub(crate) fn sync_file_data(path: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(AtomicErr::io(path))?;
    testkit::count_fsync();
    file.sync_data().map_err(AtomicErr::io(path))?;
    Ok(())
}

/// Truncate `path` to `len` bytes and fsync — the event-log repair
/// primitive, cutting a corrupt suffix at a frame boundary. Caller owns the
/// write serialization point (the workspace lock).
#[must_use = "durability barrier; check the result"]
pub(crate) fn truncate_file(path: &Path, len: u64) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(AtomicErr::io(path))?;
    file.set_len(len).map_err(AtomicErr::io(path))?;
    testkit::count_fsync();
    file.sync_data().map_err(AtomicErr::io(path))?;
    Ok(())
}

fn sync_parent_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    sync_dir(parent)
}

/// Remove temp siblings old enough that they cannot be an active write by this
/// process family. Callers use this on large rebuilt caches, where process death
/// can otherwise leave expensive orphan temp files behind.
pub(crate) fn sweep_stale_temp_siblings(path: &Path, min_age: Duration) -> usize {
    let Some(parent) = path.parent() else {
        return 0;
    };
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return 0;
    };
    let prefix = format!("{file_name}.tmp.");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        let old_enough = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= min_age);
        if old_enough && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub(crate) fn is_orphan_temp_name(name: &str) -> bool {
    let Some(idx) = name.rfind(".tmp.") else {
        return false;
    };
    if idx == 0 {
        return false;
    }
    let tail = &name[idx + ".tmp.".len()..];
    let Some((pid, nonce)) = tail.split_once('.') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && nonce.len() == 32
        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

/// fsync a directory so its rename/unlink operations are durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    let handle = File::open(dir).map_err(AtomicErr::io(dir))?;
    testkit::count_fsync();
    handle.sync_all().map_err(AtomicErr::io(dir))?;
    Ok(())
}

/// Sync a staged tree bottom-up, including read-only Git objects, without following links.
#[must_use = "durability barrier; check the result"]
pub(crate) fn sync_tree(root: &Path) -> Result<()> {
    for entry in std::fs::read_dir(root).map_err(AtomicErr::io(root))? {
        let entry = entry.map_err(AtomicErr::io(root))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(AtomicErr::io(&path))?;
        if kind.is_dir() {
            sync_tree(&path)?;
        } else if kind.is_file() {
            let file = File::open(&path).map_err(AtomicErr::io(&path))?;
            testkit::count_fsync();
            file.sync_all().map_err(AtomicErr::io(&path))?;
        }
    }
    sync_dir(root)
}

/// Test-only observability seam. Every fsync syscall in the project funnels
/// through this module (CI grep), so one relaxed counter beside each sync
/// site lets the performance tier prove "zero fsyncs on the hot path" from
/// the integration binary, where `cfg(test)` statics in this crate are
/// invisible. An uncontended relaxed `fetch_add` beside a syscall costs
/// nothing; the counter is per-process, and nextest's process-per-test model
/// keeps readings isolated.
#[doc(hidden)]
pub mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    static FSYNCS: AtomicU64 = AtomicU64::new(0);

    /// File and directory fsync syscalls issued since process start.
    pub fn fsync_count() -> u64 {
        FSYNCS.load(Ordering::Relaxed)
    }

    pub(super) fn count_fsync() {
        FSYNCS.fetch_add(1, Ordering::Relaxed);
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    let pid = std::process::id();
    let nonce = uuid::Uuid::now_v7().simple();
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp.{pid}.{nonce}"));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests;
