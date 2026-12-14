use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use sha2::{Digest, Sha256};

use crate::config::ConfigFileDiagnosis;

use super::item::{HASH_PREFIX, ItemId, ItemKind, sha256_prefixed};
use super::store::{ItemGrantRecord, MAX_STORED_TEXT_BYTES};
use super::{Result, TrustErr};

const CACHE_LIMIT: usize = 1_024;
const SUBSEC_RACY_MARGIN: Duration = Duration::from_millis(20);
const COARSE_RACY_MARGIN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrustFileStamp {
    len: u64,
    modified_secs: u64,
    modified_nanos: u32,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: u32,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(not(unix))]
    readonly: bool,
}

impl TrustFileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ctime_nanos = u32::try_from(meta.ctime_nsec()).ok()?;
            if ctime_nanos >= 1_000_000_000 {
                return None;
            }
            Some(Self {
                len: meta.len(),
                modified_secs: modified.as_secs(),
                modified_nanos: modified.subsec_nanos(),
                ctime_secs: meta.ctime(),
                ctime_nanos,
                device: meta.dev(),
                inode: meta.ino(),
                mode: meta.mode(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                len: meta.len(),
                modified_secs: modified.as_secs(),
                modified_nanos: modified.subsec_nanos(),
                readonly: meta.permissions().readonly(),
            })
        }
    }

    fn is_settled(self, now_before_open: SystemTime) -> bool {
        let Ok(now) = now_before_open.duration_since(UNIX_EPOCH) else {
            return false;
        };
        let modified = Duration::new(self.modified_secs, self.modified_nanos);
        #[cfg(unix)]
        let (latest, margin) = {
            let Ok(ctime_secs) = u64::try_from(self.ctime_secs) else {
                return false;
            };
            let ctime = Duration::new(ctime_secs, self.ctime_nanos);
            let margin = if self.modified_nanos == 0 && self.ctime_nanos == 0 {
                COARSE_RACY_MARGIN
            } else {
                SUBSEC_RACY_MARGIN
            };
            (modified.max(ctime), margin)
        };
        #[cfg(not(unix))]
        let (latest, margin) = {
            let margin = if self.modified_nanos == 0 {
                COARSE_RACY_MARGIN
            } else {
                SUBSEC_RACY_MARGIN
            };
            (modified, margin)
        };
        now.checked_sub(latest).is_some_and(|age| age >= margin)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TrustPathStamp {
    Regular(TrustFileStamp),
    Symlink {
        link: TrustFileStamp,
        link_target: PathBuf,
        target: TrustFileStamp,
    },
}

impl TrustPathStamp {
    fn is_settled(&self, now_before_open: SystemTime) -> bool {
        match self {
            Self::Regular(stamp) => stamp.is_settled(now_before_open),
            Self::Symlink { link, target, .. } => {
                link.is_settled(now_before_open) && target.is_settled(now_before_open)
            }
        }
    }
}

enum PathProbe {
    NotFound,
    Stamped(TrustPathStamp),
    Uncacheable,
}

fn probe_path_stamp(path: &Path) -> PathProbe {
    let lmeta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return PathProbe::NotFound,
        Err(_) => return PathProbe::Uncacheable,
    };
    let file_type = lmeta.file_type();
    if file_type.is_file() {
        return match TrustFileStamp::from_metadata(&lmeta) {
            Some(stamp) => PathProbe::Stamped(TrustPathStamp::Regular(stamp)),
            None => PathProbe::Uncacheable,
        };
    }
    if file_type.is_symlink() {
        let Some(link) = TrustFileStamp::from_metadata(&lmeta) else {
            return PathProbe::Uncacheable;
        };
        let Ok(link_target) = std::fs::read_link(path) else {
            return PathProbe::Uncacheable;
        };
        let target_meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return PathProbe::NotFound,
            Err(_) => return PathProbe::Uncacheable,
        };
        if !target_meta.file_type().is_file() {
            return PathProbe::Uncacheable;
        }
        return match TrustFileStamp::from_metadata(&target_meta) {
            Some(target) => PathProbe::Stamped(TrustPathStamp::Symlink {
                link,
                link_target,
                target,
            }),
            None => PathProbe::Uncacheable,
        };
    }
    PathProbe::Uncacheable
}

struct BoundedMap<V> {
    entries: HashMap<PathBuf, V>,
    order: VecDeque<PathBuf>,
}

impl<V> Default for BoundedMap<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<V> BoundedMap<V> {
    fn get(&self, key: &Path) -> Option<&V> {
        self.entries.get(key)
    }

    fn insert(&mut self, key: PathBuf, value: V) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= CACHE_LIMIT {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, value);
    }

    fn remove(&mut self, key: &Path) {
        if self.entries.remove(key).is_some() {
            self.order.retain(|existing| existing != key);
        }
    }

    #[cfg(any(test, feature = "testkit"))]
    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Clone, Debug)]
pub(super) struct CachedFileDigest {
    pub digest: String,
    pub mode: String,
}

struct CachedFileEntry {
    stamp: TrustFileStamp,
    value: CachedFileDigest,
}

#[derive(Clone, Debug)]
pub(super) enum CachedConfigItem {
    Ready { digest: String },
    Unreadable { reason: String },
}

#[derive(Clone, Debug, Default)]
pub(super) struct CachedConfigKind {
    pub items: BTreeMap<ItemId, CachedConfigItem>,
    pub unreadable_scope: Option<String>,
    pub warnings: Vec<String>,
}

pub(super) struct CachedParsedConfig {
    pub doc: toml::Value,
    raw_hash: [u8; 32],
    tasks: OnceLock<CachedConfigKind>,
    lsp: OnceLock<CachedConfigKind>,
    env: OnceLock<CachedConfigKind>,
    accounts: OnceLock<CachedConfigKind>,
}

impl CachedParsedConfig {
    fn new(doc: toml::Value, raw_hash: [u8; 32]) -> Self {
        Self {
            doc,
            raw_hash,
            tasks: OnceLock::new(),
            lsp: OnceLock::new(),
            env: OnceLock::new(),
            accounts: OnceLock::new(),
        }
    }

    pub(super) fn kind(&self, kind: ItemKind, config_path: &Path) -> Option<&CachedConfigKind> {
        let slot = match kind {
            ItemKind::Task => &self.tasks,
            ItemKind::Lsp => &self.lsp,
            ItemKind::Env => &self.env,
            ItemKind::Account => &self.accounts,
            _ => return None,
        };
        Some(
            slot.get_or_init(|| {
                super::scan::extract_config_kind_cached(&self.doc, config_path, kind)
            }),
        )
    }
}

pub(super) enum CachedConfigOutcome {
    Parsed(CachedParsedConfig),
    ParseError {
        raw_hash: [u8; 32],
        diagnosis: ConfigFileDiagnosis,
        detail: String,
    },
}

impl CachedConfigOutcome {
    pub(super) fn raw_hash(&self) -> [u8; 32] {
        match self {
            Self::Parsed(parsed) => parsed.raw_hash,
            Self::ParseError { raw_hash, .. } => *raw_hash,
        }
    }
}

struct StampedEntry<T> {
    stamp: TrustPathStamp,
    value: Arc<T>,
}

struct CachedWorkflowTree {
    entries: BTreeMap<String, String>,
    digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ItemGrantHeader {
    pub project_root: PathBuf,
    pub item: ItemId,
    pub digest: String,
    pub granted_at: Timestamp,
}

impl From<&ItemGrantRecord> for ItemGrantHeader {
    fn from(record: &ItemGrantRecord) -> Self {
        Self {
            project_root: record.project_root.clone(),
            item: record.item.clone(),
            digest: record.digest.clone(),
            granted_at: record.granted_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CachedRecordHeader {
    Valid(Arc<ItemGrantHeader>),
    Corrupt { detail: String },
}

#[derive(Default)]
struct TrustCache {
    files: BoundedMap<CachedFileEntry>,
    configs: BoundedMap<StampedEntry<CachedConfigOutcome>>,
    workflow_trees: BoundedMap<CachedWorkflowTree>,
    record_headers: BoundedMap<StampedEntry<CachedRecordHeader>>,
}

#[cfg(any(test, feature = "testkit"))]
impl TrustCache {
    fn clear(&mut self) {
        self.files.clear();
        self.configs.clear();
        self.workflow_trees.clear();
        self.record_headers.clear();
    }
}

static CACHE: OnceLock<Mutex<TrustCache>> = OnceLock::new();

fn lock_cache() -> std::sync::MutexGuard<'static, TrustCache> {
    CACHE
        .get_or_init(|| Mutex::new(TrustCache::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(any(test, feature = "testkit"))]
thread_local! {
    static CACHE_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cache_enabled() -> bool {
    #[cfg(any(test, feature = "testkit"))]
    {
        !CACHE_DISABLED.with(std::cell::Cell::get)
    }
    #[cfg(not(any(test, feature = "testkit")))]
    {
        true
    }
}

#[cfg(any(test, feature = "testkit"))]
pub(super) fn clear_cache() {
    lock_cache().clear();
}

#[cfg(test)]
pub(super) fn with_cache_disabled<T>(f: impl FnOnce() -> T) -> T {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            CACHE_DISABLED.with(|flag| flag.set(self.0));
        }
    }
    let previous = CACHE_DISABLED.with(|flag| flag.replace(true));
    let _guard = Guard(previous);
    f()
}

fn is_executable_mode(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

const MAX_FRONTMATTER_PROBE_BYTES: usize = 1024 * 1024;

fn trim_line_endings(mut line: &[u8]) -> &[u8] {
    while let Some((last, rest)) = line.split_last() {
        if matches!(last, b'\r' | b'\n') {
            line = rest;
        } else {
            break;
        }
    }
    line
}

enum FrontmatterCapture {
    Open {
        buf: Vec<u8>,
        line_start: usize,
        saw_opening: bool,
    },
    Complete(Vec<u8>),
    Aborted,
}

impl FrontmatterCapture {
    fn new() -> Self {
        Self::Open {
            buf: Vec::new(),
            line_start: 0,
            saw_opening: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let Self::Open {
            buf,
            line_start,
            saw_opening,
        } = self
        else {
            return;
        };
        for piece in chunk.split_inclusive(|&byte| byte == b'\n') {
            if buf.len() + piece.len() > MAX_FRONTMATTER_PROBE_BYTES {
                *self = Self::Aborted;
                return;
            }
            buf.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                let line = trim_line_endings(&buf[*line_start..]);
                if !*saw_opening {
                    if line == b"---" {
                        *saw_opening = true;
                        *line_start = buf.len();
                    } else {
                        *self = Self::Aborted;
                        return;
                    }
                } else if line == b"---" {
                    let captured = std::mem::take(buf);
                    *self = Self::Complete(captured);
                    return;
                } else {
                    *line_start = buf.len();
                }
            }
        }
    }

    fn finish(self) -> Option<String> {
        match self {
            Self::Complete(bytes) => {
                crate::config::definitions::frontmatter::probe_name_in_bytes(&bytes)
            }
            Self::Open {
                buf,
                line_start,
                saw_opening: true,
            } if trim_line_endings(&buf[line_start..]) == b"---" => {
                crate::config::definitions::frontmatter::probe_name_in_bytes(&buf)
            }
            Self::Open { .. } | Self::Aborted => None,
        }
    }
}

struct StreamedFile {
    digest: CachedFileDigest,
    text: Option<String>,
    declared_name: Option<String>,
    fstat_before: std::fs::Metadata,
    fstat_after: std::fs::Metadata,
}

pub(super) struct DefinitionFileRead {
    pub cached: CachedFileDigest,
    pub text: Option<String>,
    pub declared_name: Option<String>,
}

fn hash_file_streaming(
    path: &Path,
    need_text: bool,
    probe_name: bool,
) -> std::io::Result<StreamedFile> {
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_repo_file_read();
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_hash();
    let mut file = File::open(path)?;
    let fstat_before = file.metadata()?;
    let mut hasher = Sha256::new();
    let mut text_buf = Vec::new();
    let mut too_large = false;
    let mut frontmatter = probe_name.then(FrontmatterCapture::new);
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        let chunk = &buf[..read];
        hasher.update(chunk);
        if let Some(capture) = frontmatter.as_mut() {
            capture.push(chunk);
        }
        if need_text && !too_large {
            if text_buf.len() + read <= MAX_STORED_TEXT_BYTES {
                text_buf.extend_from_slice(chunk);
            } else {
                too_large = true;
                text_buf.clear();
            }
        }
    }
    let fstat_after = file.metadata()?;
    let executable = is_executable_mode(&fstat_after);
    let mode_suffix = if executable { "+x" } else { "" };
    let digest = format!(
        "{HASH_PREFIX}{}{mode_suffix}",
        hex::encode(hasher.finalize())
    );
    let mode = if executable {
        "file+x".to_owned()
    } else {
        "file".to_owned()
    };
    let text = if !need_text || too_large {
        None
    } else {
        String::from_utf8(text_buf).ok()
    };
    let declared_name = frontmatter.and_then(FrontmatterCapture::finish);
    Ok(StreamedFile {
        digest: CachedFileDigest { digest, mode },
        text,
        declared_name,
        fstat_before,
        fstat_after,
    })
}

fn store_file_digest_if_stable(
    path: &Path,
    pre_stamp: Option<TrustFileStamp>,
    now_before_open: SystemTime,
    fstat_before: &std::fs::Metadata,
    fstat_after: &std::fs::Metadata,
    value: &CachedFileDigest,
) {
    let stable_stamp = pre_stamp.filter(|caller| {
        fstat_before.file_type().is_file()
            && fstat_after.file_type().is_file()
            && TrustFileStamp::from_metadata(fstat_before) == Some(*caller)
            && TrustFileStamp::from_metadata(fstat_after) == Some(*caller)
            && caller.is_settled(now_before_open)
    });
    let mut guard = lock_cache();
    if let Some(stamp) = stable_stamp {
        guard.files.insert(
            path.to_path_buf(),
            CachedFileEntry {
                stamp,
                value: value.clone(),
            },
        );
    } else {
        guard.files.remove(path);
    }
}

pub(super) fn read_file_digest_cached(
    path: &Path,
    metadata: &std::fs::Metadata,
) -> std::io::Result<CachedFileDigest> {
    let enabled = cache_enabled();
    let caller_stamp = if enabled && metadata.file_type().is_file() {
        TrustFileStamp::from_metadata(metadata)
    } else {
        None
    };
    if let Some(stamp) = caller_stamp
        && let Some(cached) = {
            let guard = lock_cache();
            guard
                .files
                .get(path)
                .filter(|entry| entry.stamp == stamp)
                .map(|entry| entry.value.clone())
        }
    {
        return Ok(cached);
    }

    let now_before_open = SystemTime::now();
    let streamed = match hash_file_streaming(path, false, false) {
        Ok(res) => res,
        Err(err) => {
            if enabled {
                lock_cache().files.remove(path);
            }
            return Err(err);
        }
    };

    if enabled {
        store_file_digest_if_stable(
            path,
            caller_stamp,
            now_before_open,
            &streamed.fstat_before,
            &streamed.fstat_after,
            &streamed.digest,
        );
    }

    Ok(streamed.digest)
}

fn read_file_with_options(path: &Path, probe_name: bool) -> std::io::Result<DefinitionFileRead> {
    let enabled = cache_enabled();
    let now_before_open = SystemTime::now();
    let pre_stamp = if enabled {
        std::fs::metadata(path)
            .ok()
            .filter(|meta| meta.file_type().is_file())
            .and_then(|meta| TrustFileStamp::from_metadata(&meta))
    } else {
        None
    };

    let streamed = match hash_file_streaming(path, true, probe_name) {
        Ok(res) => res,
        Err(err) => {
            if enabled {
                lock_cache().files.remove(path);
            }
            return Err(err);
        }
    };

    if enabled {
        store_file_digest_if_stable(
            path,
            pre_stamp,
            now_before_open,
            &streamed.fstat_before,
            &streamed.fstat_after,
            &streamed.digest,
        );
    }

    Ok(DefinitionFileRead {
        cached: streamed.digest,
        text: streamed.text,
        declared_name: streamed.declared_name,
    })
}

pub(super) fn read_file_with_text(
    path: &Path,
) -> std::io::Result<(CachedFileDigest, Option<String>)> {
    let read = read_file_with_options(path, false)?;
    Ok((read.cached, read.text))
}

pub(super) fn read_definition_file_with_text(
    path: &Path,
    probe_name: bool,
) -> std::io::Result<DefinitionFileRead> {
    read_file_with_options(path, probe_name)
}

fn read_stamped_cached<V, E>(
    path: &Path,
    map_of: impl Fn(&mut TrustCache) -> &mut BoundedMap<StampedEntry<V>>,
    on_read: impl FnOnce(),
    parse: impl FnOnce(&str) -> std::result::Result<V, E>,
    map_io: impl FnOnce(std::io::Error) -> E,
) -> std::result::Result<Option<Arc<V>>, E> {
    let enabled = cache_enabled();
    let now_before_open = SystemTime::now();
    let stamp_before = if enabled {
        match probe_path_stamp(path) {
            PathProbe::NotFound => {
                map_of(&mut lock_cache()).remove(path);
                return Ok(None);
            }
            PathProbe::Stamped(stamp) => {
                if let Some(value) = {
                    let mut guard = lock_cache();
                    map_of(&mut guard)
                        .get(path)
                        .filter(|entry| entry.stamp == stamp)
                        .map(|entry| Arc::clone(&entry.value))
                } {
                    return Ok(Some(value));
                }
                Some(stamp)
            }
            PathProbe::Uncacheable => {
                map_of(&mut lock_cache()).remove(path);
                None
            }
        }
    } else {
        None
    };

    let text = match std::fs::read_to_string(path) {
        Ok(text) => {
            on_read();
            text
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if enabled {
                map_of(&mut lock_cache()).remove(path);
            }
            return Ok(None);
        }
        Err(err) => {
            if enabled {
                map_of(&mut lock_cache()).remove(path);
            }
            return Err(map_io(err));
        }
    };

    let value = match parse(&text) {
        Ok(value) => Arc::new(value),
        Err(err) => {
            if enabled {
                map_of(&mut lock_cache()).remove(path);
            }
            return Err(err);
        }
    };

    if enabled {
        let stable_stamp = stamp_before.filter(|before| {
            matches!(probe_path_stamp(path), PathProbe::Stamped(after) if after == *before)
                && before.is_settled(now_before_open)
        });
        let mut guard = lock_cache();
        let map = map_of(&mut guard);
        if let Some(stamp) = stable_stamp {
            map.insert(
                path.to_path_buf(),
                StampedEntry {
                    stamp,
                    value: Arc::clone(&value),
                },
            );
        } else {
            map.remove(path);
        }
    }

    Ok(Some(value))
}

fn parse_config_outcome(config_path: &Path, text: &str) -> CachedConfigOutcome {
    let raw_hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
    match toml::from_str::<toml::Value>(text) {
        Ok(doc) => CachedConfigOutcome::Parsed(CachedParsedConfig::new(doc, raw_hash)),
        Err(source) => {
            let diagnosis = ConfigFileDiagnosis::from_toml_de(config_path, text, &source);
            let detail = crate::packs::one_line(&diagnosis.summary());
            CachedConfigOutcome::ParseError {
                raw_hash,
                diagnosis,
                detail,
            }
        }
    }
}

pub(super) fn read_config_cached(
    config_path: &Path,
) -> std::result::Result<Option<Arc<CachedConfigOutcome>>, std::io::Error> {
    read_stamped_cached(
        config_path,
        |cache| &mut cache.configs,
        || {
            #[cfg(any(test, feature = "testkit"))]
            super::testkit::count_repo_file_read();
        },
        |text| Ok(parse_config_outcome(config_path, text)),
        std::convert::identity,
    )
}

pub(super) fn workflow_tree_digest_cached(
    canon_root: &Path,
    entries: &BTreeMap<String, String>,
) -> String {
    let enabled = cache_enabled();
    if enabled
        && let Some(digest) = {
            let guard = lock_cache();
            guard
                .workflow_trees
                .get(canon_root)
                .filter(|entry| entry.entries == *entries)
                .map(|entry| entry.digest.clone())
        }
    {
        return digest;
    }

    // BTreeMap<String, String> always serializes to canonical JSON.
    let json = serde_json::to_string(entries).expect("workflow digest map serializes");
    #[cfg(any(test, feature = "testkit"))]
    super::testkit::count_hash();
    let digest = sha256_prefixed(json.as_bytes());

    if enabled {
        lock_cache().workflow_trees.insert(
            canon_root.to_path_buf(),
            CachedWorkflowTree {
                entries: entries.clone(),
                digest: digest.clone(),
            },
        );
    }

    digest
}

pub(super) fn read_item_record_header_cached(
    path: &Path,
) -> Result<Option<Arc<CachedRecordHeader>>> {
    match read_stamped_cached(
        path,
        |cache| &mut cache.record_headers,
        || {
            #[cfg(any(test, feature = "testkit"))]
            super::testkit::count_record_read();
        },
        |text| Ok(super::store::parse_item_record_header(path, text)),
        |source| TrustErr::Io {
            path: path.to_path_buf(),
            source,
        },
    ) {
        Ok(value) => Ok(value),
        Err(TrustErr::Io { source, .. }) if source.kind() == ErrorKind::InvalidData => {
            Ok(Some(Arc::new(CachedRecordHeader::Corrupt {
                detail: crate::packs::one_line(&source.to_string()),
            })))
        }
        Err(err) => Err(err),
    }
}

pub(super) fn invalidate_record(path: &Path) {
    lock_cache().record_headers.remove(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_map_caps_entries_with_fifo_eviction_and_clean_remove() {
        let mut map = BoundedMap::default();
        for index in 0..(CACHE_LIMIT + 64) {
            map.insert(PathBuf::from(format!("/entry/{index}")), index);
        }
        assert_eq!(map.len(), CACHE_LIMIT);
        assert_eq!(map.order.len(), CACHE_LIMIT);
        assert!(map.get(Path::new("/entry/0")).is_none());
        assert!(map.get(Path::new("/entry/63")).is_none());
        assert_eq!(map.get(Path::new("/entry/64")), Some(&64));
        assert_eq!(
            map.get(Path::new(&format!("/entry/{}", CACHE_LIMIT + 63))),
            Some(&(CACHE_LIMIT + 63))
        );

        map.insert(PathBuf::from("/entry/64"), 999);
        assert_eq!(map.len(), CACHE_LIMIT);
        assert_eq!(map.order.len(), CACHE_LIMIT);
        assert_eq!(map.get(Path::new("/entry/64")), Some(&999));

        map.remove(Path::new("/entry/64"));
        assert_eq!(map.len(), CACHE_LIMIT - 1);
        assert_eq!(map.order.len(), CACHE_LIMIT - 1);
        assert!(map.get(Path::new("/entry/64")).is_none());
    }

    #[test]
    fn stamp_settle_enforces_subsec_coarse_and_future_margins() {
        let now = UNIX_EPOCH + Duration::new(1_700_000_100, 500_000_000);
        let stamp_at = |m_secs, m_nanos, c_secs, c_nanos| TrustFileStamp {
            len: 10,
            modified_secs: m_secs,
            modified_nanos: m_nanos,
            #[cfg(unix)]
            ctime_secs: c_secs,
            #[cfg(unix)]
            ctime_nanos: c_nanos,
            #[cfg(unix)]
            device: 1,
            #[cfg(unix)]
            inode: 2,
            #[cfg(unix)]
            mode: 0o100644,
            #[cfg(not(unix))]
            readonly: false,
        };
        #[cfg(not(unix))]
        let _ = (0i64, 0u32);

        assert!(!stamp_at(1_700_000_100, 495_000_000, 1_700_000_100, 495_000_000).is_settled(now));
        assert!(stamp_at(1_700_000_100, 470_000_000, 1_700_000_100, 470_000_000).is_settled(now));
        assert!(!stamp_at(1_700_000_101, 1, 1_700_000_101, 1).is_settled(now));
        assert!(!stamp_at(1_700_000_099, 0, 1_700_000_099, 0).is_settled(now));
        assert!(stamp_at(1_700_000_098, 0, 1_700_000_098, 0).is_settled(now));

        #[cfg(unix)]
        {
            assert!(!stamp_at(1_700_000_050, 123, 1_700_000_100, 495_000_000).is_settled(now));
            assert!(!stamp_at(1_700_000_050, 123, -1, 0).is_settled(now));
        }
    }
}
