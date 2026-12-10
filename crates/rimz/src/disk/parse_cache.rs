use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileStamp {
    len: u64,
    pub(crate) modified_secs: u64,
    pub(crate) modified_nanos: u32,
    device: u64,
    inode: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self {
                len: 0,
                modified_secs: 0,
                modified_nanos: 0,
                device: 0,
                inode: 0,
            };
        };
        Self::from_metadata(&meta)
    }

    pub(crate) fn from_metadata(meta: &std::fs::Metadata) -> Self {
        let modified = meta
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok());
        Self {
            len: meta.len(),
            modified_secs: modified.as_ref().map_or(0, |duration| duration.as_secs()),
            modified_nanos: modified.map_or(0, |duration| duration.subsec_nanos()),
            device: meta.dev(),
            inode: meta.ino(),
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct StampedPath {
    pub(crate) path: PathBuf,
    pub(crate) stamp: FileStamp,
}

impl StampedPath {
    pub(crate) fn of(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            stamp: FileStamp::of(path),
        }
    }
}

pub(crate) struct ParseCache<T> {
    slot: RefCell<Option<Entry<T>>>,
}

struct Entry<T> {
    path: PathBuf,
    stamp: FileStamp,
    value: Arc<T>,
}

impl<T> ParseCache<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slot: RefCell::new(None),
        }
    }

    pub(crate) fn get_stamped(&self, stamped: &StampedPath) -> Option<Arc<T>> {
        self.slot.borrow().as_ref().and_then(|entry| {
            (entry.path == stamped.path && entry.stamp == stamped.stamp)
                .then(|| Arc::clone(&entry.value))
        })
    }

    pub(crate) fn store_stamped(&self, stamped: &StampedPath, value: Arc<T>) {
        *self.slot.borrow_mut() = Some(Entry {
            path: stamped.path.clone(),
            stamp: stamped.stamp,
            value,
        });
    }
}

impl<T: DeserializeOwned> ParseCache<T> {
    pub(crate) fn read_stamped_json(&self, path: &Path) -> Option<Arc<T>> {
        let stamped = StampedPath::of(path);
        if let Some(value) = self.get_stamped(&stamped) {
            return Some(value);
        }
        let value = Arc::new(serde_json::from_slice(&std::fs::read(path).ok()?).ok()?);
        self.store_stamped(&stamped, Arc::clone(&value));
        Some(value)
    }
}

const KEYED_CACHE_LIMIT: usize = 1_024;

pub(crate) struct KeyedParseCache<T> {
    entries: RefCell<HashMap<PathBuf, KeyedEntry<T>>>,
    order: RefCell<VecDeque<PathBuf>>,
}

struct KeyedEntry<T> {
    stamp: Option<FileStamp>,
    value: Option<Arc<T>>,
}

impl<T> Default for KeyedParseCache<T> {
    fn default() -> Self {
        Self {
            entries: RefCell::default(),
            order: RefCell::default(),
        }
    }
}

impl<T> KeyedParseCache<T> {
    pub(crate) fn read_with(
        &self,
        path: &Path,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> io::Result<Option<Arc<T>>> {
        #[cfg(any(test, feature = "testkit"))]
        testkit::stat();
        let stamp = match std::fs::metadata(path) {
            Ok(meta) => Some(FileStamp::from_metadata(&meta)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        self.read_entry(path, stamp, || std::fs::read(path), parse)
    }

    fn read_entry(
        &self,
        path: &Path,
        stamp: Option<FileStamp>,
        read: impl FnOnce() -> io::Result<Vec<u8>>,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> io::Result<Option<Arc<T>>> {
        if let Some(entry) = self.entries.borrow().get(path)
            && entry.stamp == stamp
        {
            return Ok(entry.value.clone());
        }
        let value = if stamp.is_some() {
            let bytes = match read() {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            #[cfg(any(test, feature = "testkit"))]
            testkit::parse();
            parse(&bytes).map(Arc::new)
        } else {
            None
        };
        let mut entries = self.entries.borrow_mut();
        if !entries.contains_key(path) {
            let mut order = self.order.borrow_mut();
            if entries.len() == KEYED_CACHE_LIMIT
                && let Some(oldest) = order.pop_front()
            {
                entries.remove(&oldest);
            }
            order.push_back(path.to_owned());
        }
        entries.insert(
            path.to_owned(),
            KeyedEntry {
                stamp,
                value: value.clone(),
            },
        );
        Ok(value)
    }
}

impl<T: DeserializeOwned> KeyedParseCache<T> {
    pub(crate) fn read_json(&self, path: &Path) -> io::Result<Option<Arc<T>>> {
        self.read_with(path, |bytes| serde_json::from_slice(bytes).ok())
    }
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testkit {
    use std::cell::Cell;

    thread_local! {
        static STATS: Cell<usize> = const { Cell::new(0) };
        static PARSES: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn stat() {
        STATS.set(STATS.get() + 1);
    }

    pub(super) fn parse() {
        PARSES.set(PARSES.get() + 1);
    }

    pub fn read_counts() -> (usize, usize) {
        (STATS.get(), PARSES.get())
    }
}

#[cfg(test)]
mod tests;
