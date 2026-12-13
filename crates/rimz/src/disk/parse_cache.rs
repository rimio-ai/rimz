use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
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
    const MISSING: Self = Self {
        len: 0,
        modified_secs: 0,
        modified_nanos: 0,
        device: 0,
        inode: 0,
    };

    fn is_missing(self) -> bool {
        self == Self::MISSING
    }

    fn of(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::MISSING;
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
        if stamped.stamp.is_missing() {
            return None;
        }
        self.slot.borrow().as_ref().and_then(|entry| {
            (entry.path == stamped.path && entry.stamp == stamped.stamp)
                .then(|| Arc::clone(&entry.value))
        })
    }

    pub(crate) fn store_stamped(&self, stamped: &StampedPath, value: Arc<T>) {
        if stamped.stamp.is_missing() {
            return;
        }
        *self.slot.borrow_mut() = Some(Entry {
            path: stamped.path.clone(),
            stamp: stamped.stamp,
            value,
        });
    }
}

impl<T: DeserializeOwned> ParseCache<T> {
    pub(crate) fn read_stamped_json(&self, path: &Path) -> Option<Arc<T>> {
        let meta = std::fs::metadata(path).ok()?;
        let stamped = StampedPath {
            path: path.to_path_buf(),
            stamp: FileStamp::from_metadata(&meta),
        };
        if let Some(value) = self.get_stamped(&stamped) {
            return Some(value);
        }
        let (stamp, bytes) = read_stamped_bytes(path).ok()?;
        let read_stamp = StampedPath {
            path: stamped.path,
            stamp,
        };
        let value = Arc::new(serde_json::from_slice(&bytes).ok()?);
        self.store_stamped(&read_stamp, Arc::clone(&value));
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
    pub(crate) fn clear(&self) {
        self.entries.borrow_mut().clear();
        self.order.borrow_mut().clear();
    }

    pub(crate) fn read_with(
        &self,
        path: &Path,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> io::Result<Option<Arc<T>>> {
        self.try_read_with_opt(path, std::convert::identity, |bytes| Ok(parse(bytes)))
    }

    pub(crate) fn try_read_with<E>(
        &self,
        path: &Path,
        map_io: impl FnOnce(io::Error) -> E,
        parse: impl FnOnce(&[u8]) -> Result<T, E>,
    ) -> Result<Option<Arc<T>>, E> {
        self.try_read_with_opt(path, map_io, |bytes| parse(bytes).map(Some))
    }

    fn try_read_with_opt<E>(
        &self,
        path: &Path,
        map_io: impl FnOnce(io::Error) -> E,
        parse: impl FnOnce(&[u8]) -> Result<Option<T>, E>,
    ) -> Result<Option<Arc<T>>, E> {
        #[cfg(any(test, feature = "testkit"))]
        testkit::stat();
        let stamp = match std::fs::metadata(path) {
            Ok(meta) => Some(FileStamp::from_metadata(&meta)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                self.remove(path);
                return Err(map_io(error));
            }
        };
        self.try_read_entry_stamped(path, stamp, || read_stamped_bytes(path), map_io, parse)
    }

    #[cfg(test)]
    fn read_entry(
        &self,
        path: &Path,
        stamp: Option<FileStamp>,
        read: impl FnOnce() -> io::Result<Vec<u8>>,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> io::Result<Option<Arc<T>>> {
        self.try_read_entry(path, stamp, read, std::convert::identity, |bytes| {
            Ok(parse(bytes))
        })
    }

    #[cfg(test)]
    fn try_read_entry<E>(
        &self,
        path: &Path,
        stamp: Option<FileStamp>,
        read: impl FnOnce() -> io::Result<Vec<u8>>,
        map_io: impl FnOnce(io::Error) -> E,
        parse: impl FnOnce(&[u8]) -> Result<Option<T>, E>,
    ) -> Result<Option<Arc<T>>, E> {
        self.try_read_entry_stamped(
            path,
            stamp,
            || read().map(|bytes| (stamp.unwrap_or(FileStamp::MISSING), bytes)),
            map_io,
            parse,
        )
    }

    fn try_read_entry_stamped<E>(
        &self,
        path: &Path,
        stamp: Option<FileStamp>,
        read: impl FnOnce() -> io::Result<(FileStamp, Vec<u8>)>,
        map_io: impl FnOnce(io::Error) -> E,
        parse: impl FnOnce(&[u8]) -> Result<Option<T>, E>,
    ) -> Result<Option<Arc<T>>, E> {
        if let Some(entry) = self.entries.borrow().get(path)
            && entry.stamp == stamp
        {
            return Ok(entry.value.clone());
        }
        let (stored_stamp, value) = if stamp.is_some() {
            let (read_stamp, bytes) = match read() {
                Ok(pair) => pair,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.remove(path);
                    return Ok(None);
                }
                Err(error) => {
                    self.remove(path);
                    return Err(map_io(error));
                }
            };
            #[cfg(any(test, feature = "testkit"))]
            testkit::parse();
            match parse(&bytes) {
                Ok(value) => (Some(read_stamp), value.map(Arc::new)),
                Err(error) => {
                    self.remove(path);
                    return Err(error);
                }
            }
        } else {
            (None, None)
        };
        self.store_entry(path, stored_stamp, value.clone());
        Ok(value)
    }

    fn remove(&self, path: &Path) {
        if self.entries.borrow_mut().remove(path).is_some() {
            self.order.borrow_mut().retain(|entry| entry != path);
        }
    }

    fn store_entry(&self, path: &Path, stamp: Option<FileStamp>, value: Option<Arc<T>>) {
        let mut entries = self.entries.borrow_mut();
        if !entries.contains_key(path) {
            let mut order = self.order.borrow_mut();
            while entries.len() >= KEYED_CACHE_LIMIT {
                let Some(oldest) = order.pop_front() else {
                    break;
                };
                entries.remove(&oldest);
            }
            order.push_back(path.to_owned());
        }
        entries.insert(path.to_owned(), KeyedEntry { stamp, value });
    }
}

impl<T: DeserializeOwned> KeyedParseCache<T> {
    pub(crate) fn read_json(&self, path: &Path) -> io::Result<Option<Arc<T>>> {
        self.read_with(path, |bytes| serde_json::from_slice(bytes).ok())
    }
}

pub(crate) fn read_stamped_bytes(path: &Path) -> io::Result<(FileStamp, Vec<u8>)> {
    let mut file = std::fs::File::open(path)?;
    read_stamped_from(&mut file, |file| {
        Ok(FileStamp::from_metadata(&file.metadata()?))
    })
}

fn read_stamped_from<R: io::Read>(
    reader: &mut R,
    stat: impl FnOnce(&R) -> io::Result<FileStamp>,
) -> io::Result<(FileStamp, Vec<u8>)> {
    let stamp = stat(reader)?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok((stamp, bytes))
}

fn json_cache_for<T: 'static>() -> Rc<KeyedParseCache<T>> {
    thread_local! {
        static CACHES: RefCell<HashMap<TypeId, Box<dyn Any>>> = RefCell::new(HashMap::new());
    }
    CACHES.with(|caches| {
        let mut caches = caches.borrow_mut();
        if let Some(cache) = caches
            .get(&TypeId::of::<T>())
            .and_then(|entry| entry.downcast_ref::<Rc<KeyedParseCache<T>>>())
        {
            return Rc::clone(cache);
        }
        let cache = Rc::new(KeyedParseCache::<T>::default());
        caches.insert(TypeId::of::<T>(), Box::new(Rc::clone(&cache)));
        cache
    })
}

fn default_json_cache<T: Default + 'static>() -> Arc<T> {
    thread_local! {
        static DEFAULTS: RefCell<HashMap<TypeId, Box<dyn Any>>> = RefCell::new(HashMap::new());
    }
    DEFAULTS.with(|defaults| {
        let mut defaults = defaults.borrow_mut();
        if let Some(value) = defaults
            .get(&TypeId::of::<T>())
            .and_then(|entry| entry.downcast_ref::<Arc<T>>())
        {
            return Arc::clone(value);
        }
        let value = Arc::new(T::default());
        defaults.insert(TypeId::of::<T>(), Box::new(Arc::clone(&value)));
        value
    })
}

fn read_json_cache_with<T: DeserializeOwned + 'static>(
    path: &Path,
    accept: impl FnOnce(&T) -> bool,
) -> Option<Arc<T>> {
    #[cfg(any(test, feature = "testkit"))]
    testkit::lane_load();
    json_cache_for::<T>()
        .read_with(path, |bytes| {
            #[cfg(any(test, feature = "testkit"))]
            testkit::lane_parse();
            serde_json::from_slice::<T>(bytes).ok().filter(accept)
        })
        .ok()
        .flatten()
}

pub(crate) fn read_json_cache_matching<T: Default + DeserializeOwned + 'static>(
    path: &Path,
    accept: impl FnOnce(&T) -> bool,
) -> Arc<T> {
    read_json_cache_with(path, accept).unwrap_or_else(default_json_cache::<T>)
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testkit {
    use std::cell::Cell;

    thread_local! {
        static STATS: Cell<usize> = const { Cell::new(0) };
        static PARSES: Cell<usize> = const { Cell::new(0) };
        static LANE_LOADS: Cell<usize> = const { Cell::new(0) };
        static LANE_PARSES: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn stat() {
        STATS.set(STATS.get() + 1);
    }

    pub(super) fn parse() {
        PARSES.set(PARSES.get() + 1);
    }

    pub(super) fn lane_load() {
        LANE_LOADS.set(LANE_LOADS.get() + 1);
    }

    pub(super) fn lane_parse() {
        LANE_PARSES.set(LANE_PARSES.get() + 1);
    }

    pub fn read_counts() -> (usize, usize) {
        (STATS.get(), PARSES.get())
    }

    pub fn lane_read_counts() -> (usize, usize) {
        (LANE_LOADS.get(), LANE_PARSES.get())
    }
}

#[cfg(test)]
mod tests;
