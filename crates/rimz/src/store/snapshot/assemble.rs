use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;

use super::Result;
use super::fold::{Rollup, catch_up_rollup, lifecycle_log_generation, write_rollup_cache};
use super::view::{SNAPSHOT_VERSION, SidebarSnapshot};
use crate::disk::atomic::{self};
use crate::disk::parse_cache::{ParseCache, StampedPath};
use crate::disk::paths::StatePaths;
use crate::store::runtime::{RuntimeProjection, RuntimeScope};
use crate::workspace::RootClass;
use crate::workspace::record::{self, WorkspaceRecordErr};

pub(crate) fn rebuild(paths: &StatePaths) -> Result<SidebarSnapshot> {
    #[cfg(feature = "testkit")]
    crate::testkit::WORK_COUNTERS
        .snapshot_publishes
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rollup = catch_up_rollup(paths)?;
    let snapshot = assemble(paths, &rollup, RuntimeScope::Runtime);
    write_rollup_cache(paths, &rollup)?;
    if let Some(path) = paths.latest_snapshot() {
        atomic::write_checkpoint(&path, &snapshot)?;
    }
    Ok(snapshot)
}

pub fn assemble(paths: &StatePaths, rollup: &Rollup, scope: RuntimeScope) -> SidebarSnapshot {
    let (projection, reap_stale) = match scope {
        RuntimeScope::Runtime => (
            RuntimeProjection::runtime_from_refs(
                rollup.agents.iter(),
                rollup.resume_outcomes.clone(),
            ),
            true,
        ),
        RuntimeScope::Audit => (
            RuntimeProjection::audit_with_fenced(
                rollup.agents.iter(),
                rollup.resume_outcomes.clone(),
            ),
            false,
        ),
    };
    #[cfg(feature = "testkit")]
    crate::testkit::WORK_COUNTERS
        .snapshot_assemblies
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = Timestamp::now();
    let RuntimeProjection {
        ended,
        expelled,
        agents,
        resume_outcomes,
    } = projection;
    let mut snapshot = SidebarSnapshot::build_with_agents(paths.workspace_id.clone(), agents, now);
    snapshot.fenced_sessions = Arc::new(ended);
    Arc::make_mut(&mut snapshot.fenced_sessions).extend(expelled);
    if reap_stale {
        snapshot.reap_stale_sessions();
    }
    let identity = WorkspaceSnapshotIdentity::from_paths(paths);
    snapshot.display_name = identity.display_name.clone();
    let mut snapshot = snapshot
        .with_root_class(identity.root_class)
        .with_project_root(identity.project_root.clone());
    snapshot.reflects_log = Some(rollup.extent());
    snapshot.resume_outcomes = Some(resume_outcomes.into());
    snapshot
}

pub fn read_fresh_latest(paths: &StatePaths) -> Option<SidebarSnapshot> {
    let path = paths.latest_snapshot()?;
    fs::metadata(&path).ok()?;
    let generation = lifecycle_log_generation(paths);
    let log_len = fs::metadata(&paths.events_log)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let stamped = StampedPath::of(&path);
    let snapshot = match LATEST_PARSE_CACHE.with(|cache| cache.get_stamped(&stamped)) {
        Some(snapshot) => snapshot,
        None => {
            let bytes = fs::read(&path).ok()?;
            #[cfg(feature = "testkit")]
            crate::testkit::WORK_COUNTERS
                .latest_bytes_parsed
                .fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            let snapshot = Arc::new(serde_json::from_slice::<SidebarSnapshot>(&bytes).ok()?);
            LATEST_PARSE_CACHE.with(|cache| {
                cache.store_stamped(&stamped, Arc::clone(&snapshot));
            });
            snapshot
        }
    };
    let is_current = snapshot
        .reflects_log
        .is_some_and(|extent| extent.generation == generation && extent.offset == log_len)
        && snapshot.snapshot_version == SNAPSHOT_VERSION;
    if !is_current {
        return None;
    }
    let mut snapshot = Arc::unwrap_or_clone(snapshot);
    snapshot.now = Timestamp::now();
    Some(snapshot)
}

thread_local! {
    static LATEST_PARSE_CACHE: ParseCache<SidebarSnapshot> = const { ParseCache::new() };
    static WORKSPACE_IDENTITY_PARSE_CACHE: ParseCache<WorkspaceSnapshotIdentity> = const { ParseCache::new() };
}

struct WorkspaceSnapshotIdentity {
    display_name: String,
    project_root: Option<PathBuf>,
    root_class: RootClass,
}

impl WorkspaceSnapshotIdentity {
    fn fallback(paths: &StatePaths) -> Self {
        Self {
            display_name: paths.workspace_id.as_str().to_owned(),
            project_root: None,
            root_class: RootClass::Repo,
        }
    }

    fn from_paths(paths: &StatePaths) -> Arc<Self> {
        let stamped = StampedPath::of(&paths.workspace_record);
        if let Some(identity) =
            WORKSPACE_IDENTITY_PARSE_CACHE.with(|cache| cache.get_stamped(&stamped))
        {
            return identity;
        }
        let record = match record::read(&paths.workspace_record) {
            Ok(record) => record,
            Err(WorkspaceRecordErr::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Arc::new(Self::fallback(paths));
            }
            Err(err) => {
                tracing::debug!(
                    path = %paths.workspace_record.display(),
                    error = %err,
                    "workspace record is unreadable while resolving the display name",
                );
                return Arc::new(Self::fallback(paths));
            }
        };
        let root = crate::utils::path::normalize_path_lexical(&record.project_root);
        let display_name = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                tracing::debug!(
                    root = %root.display(),
                    "workspace project root has no usable display name",
                );
                paths.workspace_id.as_str().to_owned()
            });
        let identity = Arc::new(Self {
            display_name,
            project_root: Some(root),
            root_class: record.root_class,
        });
        WORKSPACE_IDENTITY_PARSE_CACHE
            .with(|cache| cache.store_stamped(&stamped, Arc::clone(&identity)));
        identity
    }
}

#[cfg(test)]
mod tests;
