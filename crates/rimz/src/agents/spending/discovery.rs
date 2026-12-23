//! Process-local, frontier-bounded discovery of historical spend stores.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use glob::{MatchOptions, Pattern};

use crate::agents::{AgentDefinition, LoginCatalog, ProviderLogin};
use crate::ids::LoginKey;

use super::SpendingFile;
use super::aggregate::cold_parse_out_of_window;
use super::cache::SpendingDiskCache;

/// One history pool's base login, its adapter, and the environment its home
/// resolves from.
pub(super) type PoolBase = (
    ProviderLogin,
    &'static AgentDefinition,
    BTreeMap<String, String>,
);

/// Every history pool on this machine under `ambient`; `default` logins alone
/// when the account config does not load.
pub(super) fn runtime_logins(ambient: &BTreeMap<String, String>) -> Vec<PoolBase> {
    match LoginCatalog::from_config(&crate::config::MachineConfig::load_lenient().accounts) {
        Ok(catalog) => pool_bases(&catalog, ambient),
        Err(_) => crate::agents::all_definitions()
            .map(|adapter| {
                (
                    ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked(
                        adapter.spec().kind,
                    )),
                    adapter,
                    ambient.clone(),
                )
            })
            .collect(),
    }
}

/// The logins whose homes hold history: `default` and each standalone
/// account. A shared account's history lives in the default home, so walking
/// it would count that history a second time.
pub(super) fn pool_bases(
    catalog: &LoginCatalog,
    ambient: &BTreeMap<String, String>,
) -> Vec<PoolBase> {
    catalog
        .all()
        .filter(|login| !login.shares_history())
        .filter_map(|login| {
            crate::agents::find_definition(login.kind().as_str())
                .map(|adapter| (login.clone(), adapter, login.env(ambient)))
        })
        .collect()
}

const COMPLETE_RECONCILE_INTERVAL: Duration = Duration::from_secs(15 * 60);
type RelativeFilter = (&'static str, fn(&Path) -> bool);

/// One adapter-owned historical-spend location.
#[derive(Clone, Debug)]
pub enum SpendingSource {
    Exact(PathBuf),
    Group(Vec<SpendingSourceTree>),
}

impl SpendingSource {
    pub fn exact(path: impl Into<PathBuf>) -> Self {
        Self::Exact(path.into())
    }

    pub fn group(trees: Vec<SpendingSourceTree>) -> Self {
        Self::Group(trees)
    }

    /// The single-tree store: one root and one glob. Yields no source when the
    /// root does not resolve, so an adapter whose provider is not installed
    /// contributes nothing to discovery.
    pub fn tree(root: impl Into<PathBuf>, pattern: impl Into<String>) -> Vec<Self> {
        SpendingSourceTree::new(root, pattern)
            .map(|tree| Self::group(vec![tree]))
            .into_iter()
            .collect()
    }

    pub(crate) fn fingerprint(&self) -> Vec<u8> {
        let mut fingerprint = Vec::new();
        match self {
            Self::Exact(path) => {
                fingerprint.push(0);
                encode_path(&mut fingerprint, path);
            }
            Self::Group(trees) => {
                fingerprint.push(1);
                encode_usize(&mut fingerprint, trees.len());
                for tree in trees {
                    tree.encode(&mut fingerprint);
                }
            }
        }
        fingerprint
    }

    pub(crate) fn complete_files(&self) -> Vec<PathBuf> {
        match self {
            Self::Exact(path) => path.is_file().then(|| path.clone()).into_iter().collect(),
            Self::Group(trees) => {
                let mut by_relative = BTreeMap::<PathBuf, PathBuf>::new();
                for tree in trees {
                    for relative in tree.complete_relative_files() {
                        by_relative
                            .entry(relative.clone())
                            .or_insert_with(|| tree.root.join(relative));
                    }
                }
                by_relative.into_values().collect()
            }
        }
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        match self {
            Self::Exact(source) => source == path,
            Self::Group(trees) => trees.iter().any(|tree| {
                path.strip_prefix(&tree.root)
                    .is_ok_and(|relative| tree.matches(relative))
            }),
        }
    }
}

/// A rooted relative glob. Matching never escapes `root`.
#[derive(Clone, Debug)]
pub struct SpendingSourceTree {
    root: PathBuf,
    pattern: String,
    matcher: Vec<RelativePatternComponent>,
    codex_date_partitions: bool,
    filter: Option<RelativeFilter>,
    descend_filter: Option<RelativeFilter>,
}

#[derive(Clone, Debug)]
enum RelativePatternComponent {
    Recursive,
    Pattern(Pattern),
}

impl SpendingSourceTree {
    pub fn new(root: impl Into<PathBuf>, pattern: impl Into<String>) -> Option<Self> {
        let pattern = pattern.into();
        let matcher = pattern
            .split('/')
            .filter(|component| !component.is_empty())
            .map(|component| {
                if component == "**" {
                    Some(RelativePatternComponent::Recursive)
                } else {
                    Pattern::new(component)
                        .ok()
                        .map(RelativePatternComponent::Pattern)
                }
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            root: root.into(),
            pattern,
            matcher,
            codex_date_partitions: false,
            filter: None,
            descend_filter: None,
        })
    }

    pub fn codex_dates(mut self) -> Self {
        self.codex_date_partitions = true;
        self
    }

    /// Add a provider-owned relative-path predicate for rules a glob cannot
    /// express, while keeping the rule identity in declaration invalidation.
    pub fn filtered(mut self, name: &'static str, filter: fn(&Path) -> bool) -> Self {
        self.filter = Some((name, filter));
        self
    }

    /// Add a provider-owned directory predicate that prunes unrelated trees.
    pub fn descend_filtered(mut self, name: &'static str, filter: fn(&Path) -> bool) -> Self {
        self.descend_filter = Some((name, filter));
        self
    }

    fn encode(&self, fingerprint: &mut Vec<u8>) {
        encode_path(fingerprint, &self.root);
        encode_bytes(fingerprint, self.pattern.as_bytes());
        fingerprint.push(u8::from(self.codex_date_partitions));
        encode_filter(fingerprint, self.filter);
        encode_filter(fingerprint, self.descend_filter);
    }

    fn matches(&self, relative: &Path) -> bool {
        let components = relative
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(value) => value.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>();
        relative_components_match(&self.matcher, &components)
            && self.filter.is_none_or(|(_, filter)| filter(relative))
    }

    fn complete_relative_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        self.collect_complete(Path::new(""), &mut files);
        files.sort();
        files.dedup();
        files
    }

    fn collect_complete(&self, relative: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(self.root.join(relative)) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let child_relative = relative.join(entry.file_name());
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && self.should_descend(&child_relative) {
                self.collect_complete(&child_relative, files);
            } else if kind.is_file() && self.matches(&child_relative) {
                files.push(child_relative);
            }
        }
    }
}

fn encode_path(out: &mut Vec<u8>, path: &Path) {
    let normalized = crate::utils::path::normalize_path_lexical(path);
    encode_bytes(out, normalized.as_os_str().as_encoded_bytes());
}

fn encode_bytes(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(&(value.len() as u64).to_le_bytes());
    out.extend_from_slice(value);
}

fn encode_usize(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u64).to_le_bytes());
}

fn encode_filter(out: &mut Vec<u8>, filter: Option<RelativeFilter>) {
    match filter {
        Some((name, _)) => {
            out.push(1);
            encode_bytes(out, name.as_bytes());
        }
        None => out.push(0),
    }
}

fn relative_components_match(pattern: &[RelativePatternComponent], path: &[&str]) -> bool {
    let Some((head, tail)) = pattern.split_first() else {
        return path.is_empty();
    };
    match head {
        RelativePatternComponent::Recursive => {
            relative_components_match(tail, path)
                || (!path.is_empty() && relative_components_match(pattern, &path[1..]))
        }
        RelativePatternComponent::Pattern(component) => {
            let Some((name, rest)) = path.split_first() else {
                return false;
            };
            component.matches_with(
                name,
                MatchOptions {
                    case_sensitive: true,
                    require_literal_separator: true,
                    require_literal_leading_dot: false,
                },
            ) && relative_components_match(tail, rest)
        }
    }
}

#[derive(Default)]
pub(crate) struct SpendingDiscoveryIndex {
    adapters: HashMap<LoginKey, AdapterState>,
    pub(super) history_accounts: Vec<HistoryAccount>,
    last_complete: Option<Instant>,
    last_authoritative: bool,
    force_complete: bool,
    stats: DiscoveryStats,
}

#[derive(Clone)]
pub(super) struct HistoryAccount {
    pub(super) login: LoginKey,
    pub(super) adapter: &'static AgentDefinition,
    pub(super) home: PathBuf,
    pub(super) canonical_home: PathBuf,
    pub(super) sources: Vec<SpendingSource>,
}

struct AdapterState {
    key: Vec<u8>,
    sources: Vec<SourceState>,
    materialized: Option<Vec<PathBuf>>,
}

enum SourceState {
    Exact {
        path: PathBuf,
        known: Option<KnownFile>,
    },
    Group(Vec<TreeState>),
}

struct TreeState {
    declaration: SpendingSourceTree,
    root: DirectoryNode,
}

#[derive(Clone, Debug, Default)]
struct DirectoryNode {
    stamp: Option<SystemTime>,
    due: bool,
    files: BTreeMap<PathBuf, KnownFile>,
    children: BTreeMap<PathBuf, DirectoryNode>,
    active_frontier: bool,
}

#[derive(Clone, Copy, Debug)]
struct KnownFile {
    active: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DiscoveryStats {
    pub(crate) directory_stats: u64,
    pub(crate) read_dirs: u64,
    pub(crate) candidate_stats: u64,
    pub(crate) materializations: u64,
}

impl SpendingDiscoveryIndex {
    pub(crate) fn discover(
        &mut self,
        bases: impl Iterator<Item = PoolBase>,
        now_secs: u64,
    ) -> Vec<SpendingFile> {
        self.stats = DiscoveryStats::default();
        let force_complete = complete_due(self.force_complete, self.last_complete);
        let mut authoritative = true;
        let mut discovered = Vec::new();
        let mut seen_paths = HashSet::new();
        // Named logins claim their paths first, so a default login whose
        // ambient home names a declared account's home cannot take its spend.
        let mut bases = bases.collect::<Vec<_>>();
        bases.sort_by_key(|(login, ..)| login.is_default());
        self.history_accounts.clear();
        for (login, adapter, env) in bases {
            let login_key = login.key();
            let declarations = adapter.spending_sources(&env);
            if let Some(home) = adapter.config_home(&env)
                && let Ok(canonical_home) = std::fs::canonicalize(&home)
            {
                self.history_accounts.push(HistoryAccount {
                    login: login_key.clone(),
                    adapter,
                    home,
                    canonical_home,
                    sources: declarations.clone(),
                });
            }
            let (state, changed) =
                adapter_state(&mut self.adapters, login_key.clone(), declarations);
            let (paths, complete) =
                state.refresh(now_secs, force_complete && !changed, &mut self.stats);
            authoritative &= complete;
            discovered.extend(
                paths
                    .iter()
                    // Declared homes are distinct, so a repeat is an ambient
                    // home naming an account's home: count it once, as the account's.
                    .filter(|&path| seen_paths.insert(path.clone()))
                    .cloned()
                    .map(|path| SpendingFile {
                        adapter,
                        login: login_key.clone(),
                        path,
                    }),
            );
        }
        if (force_complete || self.last_complete.is_none()) && authoritative {
            self.last_complete = Some(Instant::now());
            self.force_complete = false;
        }
        self.last_authoritative = authoritative;
        discovered
    }

    pub(crate) fn reconcile(&mut self, cache: &SpendingDiskCache, now_secs: u64) {
        for state in self.adapters.values_mut() {
            let mut changed = false;
            for source in &mut state.sources {
                changed |= source.reconcile(cache, now_secs);
            }
            if changed {
                state.materialized = None;
            }
        }
    }

    pub(crate) fn last_scan_authoritative(&self) -> bool {
        self.last_authoritative
    }

    pub(super) fn last_complete(&self) -> Option<Instant> {
        self.last_complete
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn mark_non_authoritative_for_test(&mut self) {
        self.last_authoritative = false;
    }

    #[cfg(test)]
    pub(crate) fn force_complete_for_test(&mut self) {
        self.force_complete = true;
    }

    #[cfg(test)]
    pub(crate) fn stats_for_test(&self) -> DiscoveryStats {
        self.stats
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn discover_sources_for_test(
        &mut self,
        sources: Vec<SpendingSource>,
        now_secs: u64,
    ) -> Vec<PathBuf> {
        let login = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("test"));
        self.stats = DiscoveryStats::default();
        let (state, changed) = adapter_state(&mut self.adapters, login, sources);
        let full = complete_due(self.force_complete, self.last_complete) && !changed;
        let (paths, authoritative) = state.refresh(now_secs, full, &mut self.stats);
        let files = paths.to_vec();
        if (full || self.last_complete.is_none()) && authoritative {
            self.last_complete = Some(Instant::now());
            self.force_complete = false;
        }
        self.last_authoritative = authoritative;
        files
    }
}

impl DiscoveryStats {
    fn frontier_work(self) -> (u64, u64) {
        (self.read_dirs, self.candidate_stats)
    }
}

impl AdapterState {
    fn new(key: Vec<u8>, sources: Vec<SpendingSource>) -> Self {
        Self {
            key,
            sources: sources.into_iter().map(SourceState::from).collect(),
            materialized: None,
        }
    }

    fn refresh(
        &mut self,
        now_secs: u64,
        full: bool,
        stats: &mut DiscoveryStats,
    ) -> (&[PathBuf], bool) {
        let before = stats.frontier_work();
        let mut authoritative = true;
        for source in &mut self.sources {
            authoritative &= source.scan(now_secs, full, stats);
        }
        if stats.frontier_work() != before {
            self.materialized = None;
        }
        let paths = self.materialized.get_or_insert_with(|| {
            stats.materializations += 1;
            let mut paths = self
                .sources
                .iter()
                .flat_map(SourceState::active_paths)
                .collect::<Vec<_>>();
            paths.sort();
            paths.dedup();
            paths
        });
        (paths, authoritative)
    }
}

fn complete_due(force_complete: bool, last_complete: Option<Instant>) -> bool {
    force_complete
        || last_complete.is_some_and(|last| last.elapsed() >= COMPLETE_RECONCILE_INTERVAL)
}

/// The login's discovery state for `sources`, and whether it was installed fresh because the
/// login was new or its source set changed.
fn adapter_state(
    adapters: &mut HashMap<LoginKey, AdapterState>,
    login: LoginKey,
    sources: Vec<SpendingSource>,
) -> (&mut AdapterState, bool) {
    let key = source_set_key(&sources);
    match adapters.entry(login) {
        Entry::Occupied(entry) if entry.get().key == key => (entry.into_mut(), false),
        entry => (
            entry
                .insert_entry(AdapterState::new(key, sources))
                .into_mut(),
            true,
        ),
    }
}

fn source_set_key(sources: &[SpendingSource]) -> Vec<u8> {
    let mut key = Vec::new();
    encode_usize(&mut key, sources.len());
    for source in sources {
        let fingerprint = source.fingerprint();
        encode_bytes(&mut key, &fingerprint);
    }
    key
}

impl From<SpendingSource> for SourceState {
    fn from(source: SpendingSource) -> Self {
        match source {
            SpendingSource::Exact(path) => Self::Exact { path, known: None },
            SpendingSource::Group(trees) => Self::Group(
                trees
                    .into_iter()
                    .map(|declaration| TreeState {
                        declaration,
                        root: DirectoryNode::default(),
                    })
                    .collect(),
            ),
        }
    }
}

impl SourceState {
    fn scan(&mut self, now_secs: u64, full: bool, stats: &mut DiscoveryStats) -> bool {
        match self {
            Self::Exact { path, known } => {
                if known.is_none() || full {
                    stats.candidate_stats += 1;
                    match std::fs::metadata(path) {
                        Ok(meta) if meta.is_file() => {
                            *known = Some(KnownFile {
                                active: metadata_is_active(&meta, now_secs),
                            });
                        }
                        Ok(_) => *known = None,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => *known = None,
                        Err(_) => return false,
                    }
                }
                true
            }
            Self::Group(trees) => {
                let mut authoritative = true;
                for tree in trees {
                    authoritative &= DirectoryScanner {
                        tree: &tree.declaration,
                        now_secs,
                        full,
                        stats,
                    }
                    .scan(Path::new(""), &mut tree.root, true);
                }
                authoritative
            }
        }
    }

    fn active_paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Exact { path, known } => known
                .is_some_and(|known| known.active)
                .then(|| path.clone())
                .into_iter()
                .collect(),
            Self::Group(trees) => {
                let mut by_relative = BTreeMap::<PathBuf, PathBuf>::new();
                for tree in trees {
                    let mut tree_files = Vec::new();
                    collect_active_files(Path::new(""), &tree.root, &mut tree_files);
                    for relative in tree_files {
                        by_relative
                            .entry(relative.clone())
                            .or_insert_with(|| tree.declaration.root.join(relative));
                    }
                }
                by_relative.into_values().collect()
            }
        }
    }

    fn reconcile(&mut self, cache: &SpendingDiskCache, now_secs: u64) -> bool {
        match self {
            Self::Exact { path, known } => known
                .as_mut()
                .is_some_and(|known| reconcile_file(path, known, cache, now_secs)),
            Self::Group(trees) => {
                let mut changed = false;
                for tree in trees {
                    changed |=
                        reconcile_node(&tree.declaration.root, &mut tree.root, cache, now_secs);
                }
                changed
            }
        }
    }
}

struct DirectoryScanner<'a> {
    tree: &'a SpendingSourceTree,
    now_secs: u64,
    full: bool,
    stats: &'a mut DiscoveryStats,
}

enum DirectoryProbe {
    Ready(SystemTime),
    MissingEmpty,
    Failed,
}

#[derive(Default)]
struct DirectorySnapshot {
    seen_files: BTreeSet<PathBuf>,
    seen_dirs: BTreeSet<PathBuf>,
    entries_complete: bool,
    children_authoritative: bool,
}

impl DirectorySnapshot {
    fn new() -> Self {
        Self {
            entries_complete: true,
            children_authoritative: true,
            ..Self::default()
        }
    }
}

impl DirectoryScanner<'_> {
    fn scan(&mut self, relative: &Path, node: &mut DirectoryNode, is_root: bool) -> bool {
        if self.skip(node, is_root) {
            return true;
        }
        let path = self.tree.root.join(relative);
        let before_stamp = match self.probe(&path, node) {
            DirectoryProbe::Ready(stamp) => stamp,
            DirectoryProbe::MissingEmpty => return true,
            DirectoryProbe::Failed => return false,
        };
        let authoritative = if self.full || node.stamp != Some(before_stamp) || node.due {
            self.enumerate(relative, &path, node, before_stamp)
        } else {
            self.scan_active_children(relative, node)
        };
        refresh_frontier(node);
        authoritative
    }

    fn skip(&self, node: &DirectoryNode, is_root: bool) -> bool {
        !self.full && !is_root && !node.active_frontier && !node.due
    }

    fn probe(&mut self, path: &Path, node: &mut DirectoryNode) -> DirectoryProbe {
        self.stats.directory_stats += 1;
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => match meta.modified() {
                Ok(stamp) => DirectoryProbe::Ready(stamp),
                Err(_) => {
                    node.due = true;
                    DirectoryProbe::Failed
                }
            },
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && node.files.is_empty()
                    && node.children.is_empty() =>
            {
                node.due = true;
                DirectoryProbe::MissingEmpty
            }
            Ok(_) | Err(_) => {
                node.due = true;
                DirectoryProbe::Failed
            }
        }
    }

    fn enumerate(
        &mut self,
        relative: &Path,
        path: &Path,
        node: &mut DirectoryNode,
        before_stamp: SystemTime,
    ) -> bool {
        let prior = node.clone();
        self.stats.read_dirs += 1;
        let Ok(entries) = std::fs::read_dir(path) else {
            node.due = true;
            return false;
        };
        let mut snapshot = DirectorySnapshot::new();
        for entry in entries {
            let Ok(entry) = entry else {
                snapshot.entries_complete = false;
                continue;
            };
            self.visit_entry(relative, node, entry, &mut snapshot);
        }
        self.stats.directory_stats += 1;
        let after_stamp = std::fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok());
        let Some(after_stamp) = after_stamp else {
            *node = prior;
            node.due = true;
            return false;
        };
        if snapshot.entries_complete {
            node.files
                .retain(|name, _| snapshot.seen_files.contains(name));
            node.children
                .retain(|name, _| snapshot.seen_dirs.contains(name));
        }
        node.stamp = Some(after_stamp);
        node.due = before_stamp != after_stamp || !snapshot.entries_complete;
        snapshot.entries_complete && snapshot.children_authoritative
    }

    fn visit_entry(
        &mut self,
        relative: &Path,
        node: &mut DirectoryNode,
        entry: std::fs::DirEntry,
        snapshot: &mut DirectorySnapshot,
    ) {
        let name = PathBuf::from(entry.file_name());
        let child_relative = relative.join(&name);
        let Ok(kind) = entry.file_type() else {
            snapshot.entries_complete = false;
            return;
        };
        if kind.is_dir() {
            self.visit_directory(node, name, &child_relative, snapshot);
        } else if kind.is_file() && self.tree.matches(&child_relative) {
            self.visit_file(node, name, entry, snapshot);
        }
    }

    fn visit_directory(
        &mut self,
        node: &mut DirectoryNode,
        name: PathBuf,
        child_relative: &Path,
        snapshot: &mut DirectorySnapshot,
    ) {
        if !self.tree.should_descend(child_relative) {
            return;
        }
        snapshot.seen_dirs.insert(name.clone());
        let child = node.children.entry(name).or_insert_with(|| DirectoryNode {
            due: true,
            ..DirectoryNode::default()
        });
        let old_inactive_partition = !self.full
            && self.tree.codex_date_partitions
            && codex_partition_is_old(child_relative, self.now_secs)
            && !child.active_frontier;
        if !old_inactive_partition {
            snapshot.children_authoritative &= self.scan(child_relative, child, false);
        }
    }

    fn visit_file(
        &mut self,
        node: &mut DirectoryNode,
        name: PathBuf,
        entry: std::fs::DirEntry,
        snapshot: &mut DirectorySnapshot,
    ) {
        snapshot.seen_files.insert(name.clone());
        if !self.full && node.files.contains_key(&name) {
            return;
        }
        self.stats.candidate_stats += 1;
        match entry.metadata() {
            Ok(meta) => {
                node.files.insert(
                    name,
                    KnownFile {
                        active: metadata_is_active(&meta, self.now_secs),
                    },
                );
            }
            Err(_) => snapshot.entries_complete = false,
        }
    }

    fn scan_active_children(&mut self, relative: &Path, node: &mut DirectoryNode) -> bool {
        let mut authoritative = true;
        for (name, child) in &mut node.children {
            if child.active_frontier {
                authoritative &= self.scan(&relative.join(name), child, false);
            }
        }
        authoritative
    }
}

impl SpendingSourceTree {
    fn should_descend(&self, relative: &Path) -> bool {
        self.descend_filter
            .is_none_or(|(_, filter)| filter(relative))
    }
}

fn refresh_frontier(node: &mut DirectoryNode) -> bool {
    for child in node.children.values_mut() {
        refresh_frontier(child);
    }
    node.active_frontier = node.files.values().any(|file| file.active)
        || node.children.values().any(|child| child.active_frontier);
    node.active_frontier
}

fn collect_active_files(relative: &Path, node: &DirectoryNode, out: &mut Vec<PathBuf>) {
    out.extend(
        node.files
            .iter()
            .filter(|(_, known)| known.active)
            .map(|(name, _)| relative.join(name)),
    );
    for (name, child) in &node.children {
        collect_active_files(&relative.join(name), child, out);
    }
}

fn reconcile_node(
    root: &Path,
    node: &mut DirectoryNode,
    cache: &SpendingDiskCache,
    now_secs: u64,
) -> bool {
    let mut changed = false;
    for (name, known) in &mut node.files {
        changed |= reconcile_file(&root.join(name), known, cache, now_secs);
    }
    for (name, child) in &mut node.children {
        changed |= reconcile_node(&root.join(name), child, cache, now_secs);
    }
    refresh_frontier(node);
    changed
}

fn reconcile_file(
    path: &Path,
    known: &mut KnownFile,
    cache: &SpendingDiskCache,
    now_secs: u64,
) -> bool {
    let Some(entry) = cache.file(path) else {
        return false;
    };
    let active = !cold_parse_out_of_window(entry.stat.newest_mtime_secs(), now_secs);
    std::mem::replace(&mut known.active, active) != active
}

fn metadata_is_active(meta: &std::fs::Metadata, now_secs: u64) -> bool {
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs());
    !cold_parse_out_of_window(mtime_secs, now_secs)
}

fn codex_partition_is_old(relative: &Path, now_secs: u64) -> bool {
    let mut components = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => value.to_str(),
            _ => None,
        });
    let Some(year) = components
        .next()
        .and_then(|value| value.parse::<i16>().ok())
    else {
        return false;
    };
    let Some(month) = components.next().and_then(|value| value.parse::<i8>().ok()) else {
        return false;
    };
    let Some(day) = components.next().and_then(|value| value.parse::<i8>().ok()) else {
        return false;
    };
    let Ok(partition) = jiff::civil::Date::new(year, month, day) else {
        return false;
    };
    let horizon =
        super::aggregate::WIDEST_SPEND_WINDOW_SECS + super::aggregate::SKIP_PARSE_MARGIN_SECS;
    let cutoff_secs = now_secs.saturating_sub(horizon).min(i64::MAX as u64) as i64;
    let Ok(cutoff) = jiff::Timestamp::from_second(cutoff_secs) else {
        return false;
    };
    partition < cutoff.to_zoned_datetime(jiff::tz::TimeZone::UTC).date()
}
