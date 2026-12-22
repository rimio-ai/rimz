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

#[must_use = "durability barrier; check the result"]
pub fn write_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, None, |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

pub(crate) fn write_bytes_atomically_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, Some(mode), |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

pub(crate) fn write_bytes_if_absent_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    match write_bytes_new_mode(path, bytes, mode) {
        Err(AtomicErr::Exists { .. }) => sync_parent_dir(path),
        written => written,
    }
}

pub(crate) fn write_bytes_new_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let tmp = temp_sibling(path);
    let mut guard = TempGuard::file(tmp.clone());
    write_temp_file(&tmp, Fsync::Durable, Some(mode), |writer| {
        writer.write_all(bytes).map_err(AtomicErr::io(&tmp))
    })?;
    match std::fs::hard_link(&tmp, path) {
        Ok(()) => {
            match std::fs::remove_file(&tmp) {
                Ok(()) => {}
                Err(source) if source.kind() == io::ErrorKind::NotFound => {}
                Err(source) => return Err(AtomicErr::io(&tmp)(source)),
            }
            guard.disarm();
            sync_parent_dir(path)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(AtomicErr::Exists {
            path: path.to_owned(),
        }),
        Err(source) => Err(AtomicErr::io(path)(source)),
    }
}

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

#[must_use = "durability barrier; check the result"]
pub(crate) fn publish_staged_replace(staged: &Path, destination: &Path) -> Result<()> {
    sync_file_data(staged)?;
    std::fs::rename(staged, destination).map_err(AtomicErr::io(destination))?;
    sync_parent_dir(destination)
}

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
            .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.is_dir())
            .collect::<Vec<_>>();
        std::fs::create_dir_all(parent).map_err(AtomicErr::io(parent))?;
        for ancestor in missing.into_iter().rev() {
            sync_parent_dir(ancestor)?;
        }
    }
    let tmp = hidden_temp_sibling(path);
    let mut guard = TempGuard::dir(tmp.clone());
    std::fs::create_dir(&tmp).map_err(AtomicErr::io(&tmp))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
        .map_err(AtomicErr::io(&tmp))?;
    match publish_staged_no_replace(&tmp, path) {
        Ok(()) => {
            guard.disarm();
            Ok(())
        }
        Err(AtomicErr::Exists { .. }) if path.is_dir() => {
            drop(guard);
            sync_parent_dir(path)
        }
        Err(AtomicErr::Exists { .. }) => Err(AtomicErr::io(path)(io::Error::from(
            io::ErrorKind::AlreadyExists,
        ))),
        Err(err) => Err(err),
    }
}

pub(crate) fn append_record_bytes_mode(path: &Path, line: &[u8], mode: u32) -> Result<()> {
    let (mut file, created) = open_append_file(path, Some(mode))?;
    file.write_all(line).map_err(AtomicErr::io(path))?;
    if created {
        sync_parent_dir(path)?;
    }
    Ok(())
}

pub(crate) fn write_cache_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, None, |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

pub(crate) fn write_cache_bytes_atomically_mode(
    path: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, Some(mode), |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

pub(super) fn copy_cache_atomically(path: &Path, source: &mut impl io::Read) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, None, |writer, tmp| {
        io::copy(source, writer)
            .map(drop)
            .map_err(AtomicErr::io(tmp))
    })
}

#[must_use = "durability barrier; check the result"]
pub fn write_executable_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, Some(0o755), |writer, tmp| {
        writer.write_all(bytes).map_err(AtomicErr::io(tmp))
    })
}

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

#[must_use = "durability barrier; check the result"]
pub(crate) fn link_executable_atomically(src: &Path, dst: &Path) -> Result<()> {
    publish_temp(dst, Fsync::Durable, |tmp| {
        if std::fs::hard_link(src, tmp).is_err() {
            copy_executable_temp(src, tmp)?;
        }
        Ok(())
    })
}

pub(crate) fn symlink_atomically(target: &Path, link: &Path) -> Result<()> {
    publish_temp(link, Fsync::Durable, |tmp| {
        std::os::unix::fs::symlink(target, tmp).map_err(AtomicErr::io(tmp))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fsync {
    Durable,
    Skip,
}

enum TempKind {
    File,
    Dir,
}

struct TempGuard {
    path: PathBuf,
    kind: TempKind,
    active: bool,
}

impl TempGuard {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            kind: TempKind::File,
            active: true,
        }
    }

    fn dir(path: PathBuf) -> Self {
        Self {
            path,
            kind: TempKind::Dir,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = match self.kind {
                TempKind::File => std::fs::remove_file(&self.path),
                TempKind::Dir => std::fs::remove_dir(&self.path),
            };
        }
    }
}

#[must_use = "durability barrier; check the result"]
pub fn write_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, None)
}

#[must_use = "durability barrier; check the result"]
pub fn write_private_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, Some(0o600))
}

pub fn write_temp_then_rename_cache<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Pretty, None)
}

pub(crate) fn read_json_cache<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn write_temp_then_rename_cache_compact<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Compact, None)
}

pub(crate) fn write_checkpoint<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let publish = publish_temp_existing(path, Fsync::Skip, |tmp| {
        write_temp_file(tmp, Fsync::Skip, None, |writer| {
            serde_json::to_writer(&mut *writer, value).map_err(map_json_err(tmp))?;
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

fn map_json_err(path: &Path) -> impl FnOnce(serde_json::Error) -> AtomicErr + '_ {
    move |err| {
        if err.is_io() {
            AtomicErr::io(path)(io::Error::from(err))
        } else {
            AtomicErr::Json(err)
        }
    }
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
            JsonStyle::Pretty => serde_json::to_writer_pretty(&mut *writer, value),
            JsonStyle::Compact => serde_json::to_writer(&mut *writer, value),
        }
        .map_err(map_json_err(tmp))?;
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
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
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
    let mut temp_guard = TempGuard::file(tmp.clone());
    materialize(&tmp)?;
    std::fs::rename(&tmp, path).map_err(AtomicErr::io(path))?;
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
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let file = options.open(path)?;
    if let Some(mode) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(file)
}

#[must_use = "durability barrier; check the result"]
pub fn append_record_bytes(path: &Path, line: &[u8]) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(AtomicErr::io(parent))?;
    }
    let (mut file, created) = open_append_file(path, None)?;
    file.write_all(line).map_err(AtomicErr::io(path))?;
    if created {
        sync_parent_dir(path)?;
    }
    Ok(())
}

fn open_append_file(path: &Path, mode: Option<u32>) -> Result<(File, bool)> {
    const MAX_RETRIES: usize = 64;
    for _ in 0..MAX_RETRIES {
        let mut create = OpenOptions::new();
        create.create_new(true).append(true);
        if let Some(mode) = mode {
            create.mode(mode);
        }
        match create.open(path) {
            Ok(file) => {
                if let Some(mode) = mode {
                    file.set_permissions(std::fs::Permissions::from_mode(mode))
                        .map_err(AtomicErr::io(path))?;
                }
                return Ok((file, true));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match OpenOptions::new().append(true).open(path) {
                    Ok(file) => return Ok((file, false)),
                    Err(error)
                        if error.kind() == io::ErrorKind::NotFound
                            && !std::fs::symlink_metadata(path)
                                .is_ok_and(|meta| meta.file_type().is_symlink()) =>
                    {
                        continue;
                    }
                    Err(source) => return Err(AtomicErr::io(path)(source)),
                }
            }
            Err(source) => return Err(AtomicErr::io(path)(source)),
        }
    }
    Err(AtomicErr::io(path)(io::Error::new(
        io::ErrorKind::NotFound,
        "append target vanished repeatedly during open",
    )))
}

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
    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    sync_dir(dir)
}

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
        let old_enough = min_age.is_zero()
            || entry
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

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    let handle = File::open(dir).map_err(AtomicErr::io(dir))?;
    testkit::count_fsync();
    handle.sync_all().map_err(AtomicErr::io(dir))?;
    Ok(())
}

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

#[doc(hidden)]
pub mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    static FSYNCS: AtomicU64 = AtomicU64::new(0);

    pub fn fsync_count() -> u64 {
        FSYNCS.load(Ordering::Relaxed)
    }

    pub(super) fn count_fsync() {
        FSYNCS.fetch_add(1, Ordering::Relaxed);
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    temp_sibling_named(path, false)
}

fn hidden_temp_sibling(path: &Path) -> PathBuf {
    temp_sibling_named(path, true)
}

fn temp_sibling_named(path: &Path, hidden: bool) -> PathBuf {
    let pid = std::process::id();
    let nonce = uuid::Uuid::now_v7().simple();
    let leaf = path.file_name();
    let mut name = std::ffi::OsString::new();
    if hidden && !leaf.is_some_and(|leaf| leaf.as_encoded_bytes().starts_with(b".")) {
        name.push(".");
    }
    if let Some(leaf) = leaf {
        name.push(leaf);
    }
    name.push(format!(".tmp.{pid}.{nonce}"));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests;
