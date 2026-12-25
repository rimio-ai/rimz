use std::io;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::disk::atomic;
use crate::store::event::EventEnvelope;

pub(super) mod frame;
mod recovery;
mod rotation;

pub use recovery::RepairOutcome;
pub(super) use recovery::repair;
pub use rotation::{PruneOutcome, RotationOutcome};
pub(super) use rotation::{is_archive_name, newest_archives, prune_archive, rotate};

pub use crate::disk::retention::{DEFAULT_RETENTION, DEFAULT_RETENTION_ARG};

#[derive(Debug, thiserror::Error)]
pub enum EventLogErr {
    #[error("torn record at offset {offset}: {reason}")]
    Torn { offset: u64, reason: String },
    #[error("frame length mismatch at offset {offset}: claimed {claimed}, available {available}")]
    FrameLength {
        offset: u64,
        claimed: u64,
        available: u64,
    },
    #[error("crc mismatch at offset {offset}: claimed {claimed:08x}, computed {computed:08x}")]
    Crc {
        offset: u64,
        claimed: u32,
        computed: u32,
    },
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl EventLogErr {
    pub(super) fn io(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    pub fn is_corruption(&self) -> bool {
        matches!(
            self,
            Self::Torn { .. } | Self::FrameLength { .. } | Self::Crc { .. }
        )
    }
}

pub(crate) type Result<T> = std::result::Result<T, EventLogErr>;

pub(super) fn log_len(path: &Path) -> Result<u64> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.len()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(source) => Err(EventLogErr::io(path)(source)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogExtent {
    pub generation: u64,
    pub offset: u64,
}

#[must_use = "durability barrier; check the result"]
pub fn append<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let payload = serde_json::to_vec(value).map_err(atomic::AtomicErr::Json)?;
    let frame = frame::encode_frame(&payload);
    atomic::append_record_bytes(path, &frame)?;
    testkit::count_bytes_written(frame.len() as u64);
    Ok(())
}

#[must_use = "durability barrier; check the result"]
pub(super) fn append_batch(path: &Path, events: &[EventEnvelope]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    trim_unterminated_tail(path)?;
    let bytes = encode_batch(events)?;
    atomic::append_record_bytes(path, &bytes)?;
    testkit::count_bytes_written(bytes.len() as u64);
    Ok(())
}

fn trim_unterminated_tail(path: &Path) -> Result<()> {
    use std::io::{Read as _, Seek, SeekFrom};

    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(EventLogErr::io(path)(source)),
    };
    let len = file.metadata().map_err(EventLogErr::io(path))?.len();
    if len == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::Start(len - 1))
        .map_err(EventLogErr::io(path))?;
    let mut last = [0];
    file.read_exact(&mut last).map_err(EventLogErr::io(path))?;
    if last[0] == b'\n' {
        return Ok(());
    }
    let mut at = len - 1;
    let mut cut = 0;
    let mut block = [0; 256];
    while at > 0 {
        let count = at.min(block.len() as u64) as usize;
        at -= count as u64;
        file.seek(SeekFrom::Start(at))
            .map_err(EventLogErr::io(path))?;
        file.read_exact(&mut block[..count])
            .map_err(EventLogErr::io(path))?;
        if let Some(previous) = block[..count].iter().rposition(|byte| *byte == b'\n') {
            cut = at + previous as u64 + 1;
            break;
        }
    }
    drop(file);
    atomic::truncate_file(path, cut)?;
    warn!(
        path = %path.display(),
        from = len,
        to = cut,
        "truncated unterminated event-log tail before append"
    );
    Ok(())
}

pub(super) fn encode_batch(events: &[EventEnvelope]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for event in events {
        let payload = serde_json::to_vec(event).map_err(atomic::AtomicErr::Json)?;
        bytes.extend_from_slice(&frame::encode_frame(&payload));
    }
    Ok(bytes)
}

#[must_use = "durability barrier; check the result"]
pub(super) fn replace_all(path: &Path, events: &[EventEnvelope]) -> Result<()> {
    let bytes = encode_batch(events)?;
    atomic::write_bytes_atomically(path, &bytes)?;
    Ok(())
}

pub fn read_all(path: &Path) -> Result<Vec<EventEnvelope>> {
    Ok(read_from_offset(path, 0)?.0)
}

pub(super) fn read_from_offset(path: &Path, start: u64) -> Result<(Vec<EventEnvelope>, u64)> {
    let mut events = Vec::new();
    let end = visit_from_offset(path, start, |event| events.push(event))?;
    Ok((events, end))
}

pub(crate) fn visit_from_offset(
    path: &Path,
    start: u64,
    mut visit: impl FnMut(EventEnvelope),
) -> Result<u64> {
    visit_records_through_offset(path, start, u64::MAX, true, |event, _| visit(event))
}

pub(super) fn visit_existing_from_offset(
    path: &Path,
    start: u64,
    mut visit: impl FnMut(EventEnvelope),
) -> Result<Option<(u64, u64)>> {
    use std::io::{BufReader, Seek, SeekFrom};

    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(EventLogErr::io(path)(source)),
    };
    let meta = file.metadata().map_err(EventLogErr::io(path))?;
    if !meta.is_file() {
        return Ok(None);
    }
    let length = meta.len();
    file.seek(SeekFrom::Start(start))
        .map_err(EventLogErr::io(path))?;
    let reader = BufReader::new(file);
    let mut scanned = 0;
    let end = scan_records(path, start, reader, &mut scanned, true, |event, _| {
        visit(event);
    });
    testkit::count_path_bytes_read(path, scanned);
    Ok(Some((end?, length)))
}

pub(super) fn visit_records_through_offset<T: DeserializeOwned>(
    path: &Path,
    start: u64,
    through: u64,
    count_event_log: bool,
    visit: impl FnMut(T, u64),
) -> Result<u64> {
    use std::io::{BufReader, Read as _, Seek, SeekFrom};

    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(start),
        Err(source) => return Err(EventLogErr::io(path)(source)),
    };
    file.seek(SeekFrom::Start(start))
        .map_err(EventLogErr::io(path))?;
    let reader = BufReader::new(file.take(through.saturating_sub(start)));
    let mut scanned = 0;
    let scanned_through = scan_records(path, start, reader, &mut scanned, count_event_log, visit);
    testkit::count_path_bytes_read(path, scanned);
    scanned_through
}

fn scan_records<T: DeserializeOwned>(
    path: &Path,
    start: u64,
    mut reader: impl io::BufRead,
    scanned: &mut u64,
    count_event_log: bool,
    mut visit: impl FnMut(T, u64),
) -> Result<u64> {
    let mut bytes = Vec::new();
    let mut end = start;
    loop {
        bytes.clear();
        let read = reader
            .read_until(b'\n', &mut bytes)
            .map_err(EventLogErr::io(path))?;
        if read == 0 {
            return Ok(end);
        }
        if count_event_log {
            testkit::count_bytes_read(read as u64);
        }
        *scanned += read as u64;
        if bytes.last() != Some(&b'\n') {
            debug!(offset = end, "stopping before an in-flight tail frame");
            return Ok(end);
        }
        bytes.pop();
        match frame::decode_record(end, &bytes) {
            Ok(event) => {
                end += read as u64;
                visit(event, end);
            }
            Err(err)
                if err.is_corruption()
                    && reader.fill_buf().map_err(EventLogErr::io(path))?.is_empty() =>
            {
                warn!(offset = end, error = %err, "skipping torn trailing event-log record");
                return Ok(end);
            }
            Err(err) => return Err(err),
        }
    }
}

#[doc(hidden)]
pub mod testkit {
    use std::path::Path;
    #[cfg(feature = "testkit")]
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static BYTES_READ: AtomicU64 = AtomicU64::new(0);
    static BYTES_WRITTEN: AtomicU64 = AtomicU64::new(0);

    pub fn bytes_read() -> u64 {
        BYTES_READ.load(Ordering::Relaxed)
    }

    pub fn bytes_written() -> u64 {
        BYTES_WRITTEN.load(Ordering::Relaxed)
    }

    pub(super) fn count_bytes_read(n: u64) {
        BYTES_READ.fetch_add(n, Ordering::Relaxed);
        crate::lane::count_event_log_bytes_read(n);
    }

    pub(super) fn count_bytes_written(n: u64) {
        BYTES_WRITTEN.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(feature = "testkit")]
    static PATH_BYTES_READ: std::sync::Mutex<std::collections::BTreeMap<PathBuf, u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    #[cfg(feature = "testkit")]
    pub fn bytes_read_under(dir: &Path) -> u64 {
        PATH_BYTES_READ
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(path, _)| path.starts_with(dir))
            .map(|(_, n)| n)
            .sum()
    }

    pub(super) fn count_path_bytes_read(path: &Path, n: u64) {
        #[cfg(feature = "testkit")]
        if n > 0 {
            *PATH_BYTES_READ
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(path.to_path_buf())
                .or_default() += n;
        }
        #[cfg(not(feature = "testkit"))]
        let _ = (path, n);
    }
}

#[cfg(test)]
mod tests;
