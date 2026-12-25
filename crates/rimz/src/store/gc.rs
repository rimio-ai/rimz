use std::collections::BTreeSet;
use std::fs::ReadDir;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use crate::disk::paths;

mod classes;
mod collect;
mod prune;
mod temp_sweep;
mod tmp;

pub use classes::never_swept;
pub(crate) use collect::collect_runtime_claims;
pub use prune::{
    FailedWorkspace, OrphanEmptyTree, PruneReason, RemovedWorkspace, WorkspacePruneReport,
};
pub(crate) use tmp::{TmpHold, TmpUnit, tmp_inventory};

#[derive(Debug, thiserror::Error)]
pub enum GcErr {
    #[error(transparent)]
    Path(#[from] paths::PathErr),
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error(transparent)]
    Run(#[from] crate::store::run::RunStoreErr),
    #[error(transparent)]
    Call(#[from] crate::store::call::CallStoreErr),
    #[error("reading dir {path}: {source}")]
    ReadDir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl GcErr {
    fn io<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source: source.into(),
        }
    }

    fn read_dir(path: &Path) -> impl FnOnce(io::Error) -> Self + '_ {
        move |source| Self::ReadDir {
            path: path.to_path_buf(),
            source,
        }
    }
}

type Result<T> = std::result::Result<T, GcErr>;

fn read_dir_if_exists(path: &Path) -> Result<Option<ReadDir>> {
    match std::fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GcErr::read_dir(path)(source)),
    }
}

fn read_dir_entries(path: &Path) -> Result<impl Iterator<Item = Result<std::fs::DirEntry>> + '_> {
    Ok(read_dir_if_exists(path)?
        .into_iter()
        .flatten()
        .map(move |entry| entry.map_err(GcErr::read_dir(path))))
}

fn is_real_dir(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(GcErr::io(path)(source)),
    }
}

fn owner_is_live(agent: &crate::agents::AgentState) -> bool {
    agent.runtime_owner.as_ref().is_some_and(|owner| {
        crate::store::runtime::owner_liveness(owner) != crate::proc::ProcessLiveness::Dead
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub runtime_roots_scanned: usize,
    pub heartbeat_files_removed: usize,
    pub sidecar_files_removed: usize,
    pub sidebar_sockets_removed: usize,
    pub probe_markers_removed: usize,
    pub dirs_removed: usize,
    pub bytes_removed: u64,
    pub state_bytes_removed: u64,
    pub state_files_removed: usize,
    pub wait_outputs_removed: usize,
    pub rooms: Vec<RoomReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct RoomReport {
    pub name: String,
    pub classes: Vec<ClassReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ClassReport {
    pub class: String,
    pub files_removed: usize,
    pub bytes_removed: u64,
    pub locks_would_check: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_retained: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TempSweepReport {
    pub files_removed: usize,
    pub bytes_removed: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct GcPolicy {
    pub older_than: Duration,
    pub tmp_grace: Duration,
    pub transcript_retention: crate::config::HistoryRetention,
    pub team_notes_retention: crate::config::HistoryRetention,
    pub team_notes_open: fn(&Path) -> bool,
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn collect_room<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    paths: &paths::StatePaths,
    policy: GcPolicy,
    dry_run: bool,
    watcher_is_live: impl Fn(&paths::RuntimePaths, &str) -> io::Result<bool>,
    temp_owners: impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
) -> Result<GcReport> {
    if !paths.root.is_dir() {
        return Ok(GcReport::default());
    }
    collect_room_under(
        paths,
        &paths::RuntimePaths::for_state(paths)?,
        policy,
        dry_run,
        watcher_is_live,
        temp_owners,
    )
}

fn collect_room_under<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    paths: &paths::StatePaths,
    runtime: &paths::RuntimePaths,
    policy: GcPolicy,
    dry_run: bool,
    watcher_is_live: impl Fn(&paths::RuntimePaths, &str) -> io::Result<bool>,
    temp_owners: impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
) -> Result<GcReport> {
    paths::check_workspace_layout(&paths.root)?;
    let mut report = GcReport::default();
    if is_real_dir(&runtime.root)? {
        collect::collect_runtime_classes(
            &runtime.root,
            policy.older_than,
            &mut collect::Sweep::new(dry_run),
            &mut report,
        )?;
    }
    collect_room_state(
        paths,
        runtime,
        policy,
        dry_run,
        &watcher_is_live,
        &temp_owners,
        &mut report,
    )?;
    complete_room_reports(&mut report);
    Ok(report)
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn collect_room_orphan_temps(
    paths: &paths::StatePaths,
    older_than: Duration,
    dry_run: bool,
) -> Result<TempSweepReport> {
    collect_room_temps_under(
        paths,
        &paths::RuntimePaths::for_state(paths)?,
        older_than,
        dry_run,
    )
}

fn collect_room_temps_under(
    paths: &paths::StatePaths,
    runtime: &paths::RuntimePaths,
    older_than: Duration,
    dry_run: bool,
) -> Result<TempSweepReport> {
    paths::check_workspace_layout(&paths.root)?;
    let mut report = TempSweepReport::default();
    for root in [&paths.root, &runtime.root] {
        let (files, bytes) = temp_sweep::sweep_orphan_temps_under(root, older_than, dry_run);
        report.files_removed += files;
        report.bytes_removed = report.bytes_removed.saturating_add(bytes);
    }
    Ok(report)
}

struct MachineRoots<'a> {
    home: &'a Path,
    workspaces: &'a Path,
    runtime_workspaces: &'a Path,
    shared_root: &'a Path,
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn collect_classes<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    policy: GcPolicy,
    dry_run: bool,
    pruned: &BTreeSet<String>,
    watcher_is_live: impl Fn(&paths::RuntimePaths, &str) -> io::Result<bool>,
    temp_owners: impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
) -> Result<GcReport> {
    let home = paths::rimz_home();
    let workspaces = paths::workspaces_dir();
    let runtime_workspaces = paths::runtime_workspaces_dir();
    let shared_root = paths::RuntimePaths::shared().shared_root;
    collect_classes_under(
        MachineRoots {
            home: &home,
            workspaces: &workspaces,
            runtime_workspaces: &runtime_workspaces,
            shared_root: &shared_root,
        },
        policy,
        dry_run,
        pruned,
        paths::RuntimePaths::for_state,
        watcher_is_live,
        temp_owners,
    )
}

fn collect_classes_under<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    roots: MachineRoots<'_>,
    policy: GcPolicy,
    dry_run: bool,
    pruned: &BTreeSet<String>,
    runtime_for_state: impl Fn(
        &paths::StatePaths,
    ) -> std::result::Result<paths::RuntimePaths, paths::PathErr>,
    watcher_is_live: impl Fn(&paths::RuntimePaths, &str) -> io::Result<bool>,
    temp_owners: impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
) -> Result<GcReport> {
    let mut report = collect::collect_runtime_under(
        roots.workspaces,
        roots.runtime_workspaces,
        roots.shared_root,
        policy.older_than,
        dry_run,
        pruned,
    )?;
    for paths in paths::recorded_rooms_under(roots.home)?
        .into_iter()
        .filter(|paths| !pruned.contains(paths.dir_name.as_str()))
    {
        match is_real_dir(&paths.root) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                tracing::warn!(workspace = %paths.dir_name, error = %err, "state gc skipped inaccessible workspace");
                continue;
            }
        }
        if !paths.dir_name.may_name(&paths.workspace_id) {
            tracing::warn!(
                workspace = %paths.workspace_id,
                directory = %paths.dir_name,
                "state gc skipped workspace whose id does not match its directory",
            );
            continue;
        }
        if let Err(err) = paths::check_workspace_layout(&paths.root) {
            tracing::warn!(workspace = %paths.dir_name, error = %err, "state gc skipped incompatible workspace");
            continue;
        }
        let runtime = match runtime_for_state(&paths) {
            Ok(runtime) => runtime,
            Err(err) => {
                tracing::warn!(workspace = %paths.dir_name, error = %err, "state gc skipped inaccessible runtime paths");
                continue;
            }
        };
        if let Err(err) = collect_room_state(
            &paths,
            &runtime,
            policy,
            dry_run,
            &watcher_is_live,
            &temp_owners,
            &mut report,
        ) {
            tracing::warn!(workspace = %paths.dir_name, error = %err, "state gc skipped inaccessible workspace");
        }
    }
    complete_room_reports(&mut report);
    Ok(report)
}

fn collect_room_state<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    paths: &paths::StatePaths,
    runtime: &paths::RuntimePaths,
    policy: GcPolicy,
    dry_run: bool,
    watcher_is_live: &impl Fn(&paths::RuntimePaths, &str) -> io::Result<bool>,
    temp_owners: &impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
    report: &mut GcReport,
) -> Result<()> {
    let mut paths = paths.clone();
    paths.bind_runtime_checkpoint(runtime);
    let (classes, waits_removed) = classes::collect_state(
        &paths,
        policy,
        dry_run,
        &|name| watcher_is_live(runtime, name),
        temp_owners,
    )?;
    report.wait_outputs_removed += waits_removed;
    report.state_bytes_removed += classes.iter().map(|class| class.bytes_removed).sum::<u64>();
    report.state_files_removed += classes
        .iter()
        .map(|class| class.files_removed)
        .sum::<usize>();
    if let Some(existing) = report
        .rooms
        .iter_mut()
        .find(|entry| entry.name == paths.dir_name.as_str())
    {
        existing.classes.extend(classes);
    } else {
        report.rooms.push(RoomReport {
            name: paths.dir_name.to_string(),
            classes,
        });
    }
    Ok(())
}

fn complete_room_reports(report: &mut GcReport) {
    for room in &mut report.rooms {
        use paths::Class;
        for name in Class::STATE
            .into_iter()
            .chain(Class::RUNTIME)
            .map(Class::dir_name)
            .chain(["empty", "transcript"])
        {
            if !room.classes.iter().any(|entry| entry.class == name) {
                room.classes.push(ClassReport {
                    class: name.to_owned(),
                    bytes_retained: matches!(name, "audit" | "transcript" | "team-notes")
                        .then_some(0),
                    ..ClassReport::default()
                });
            }
        }
        room.classes.sort_by(|a, b| a.class.cmp(&b.class));
    }
    report.rooms.sort_by(|a, b| a.name.cmp(&b.name));
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn collect_orphan_temps(older_than: Duration, dry_run: bool) -> TempSweepReport {
    let mut report = TempSweepReport::default();
    for root in [paths::rimz_home(), paths::runtime_rimz_root()] {
        let (files, bytes) = temp_sweep::sweep_orphan_temps_under(&root, older_than, dry_run);
        report.files_removed += files;
        report.bytes_removed = report.bytes_removed.saturating_add(bytes);
    }
    report
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn prune_dead_workspaces(dry_run: bool) -> Result<WorkspacePruneReport> {
    prune::prune_dead_workspaces_under(
        &paths::workspaces_dir(),
        &paths::runtime_workspaces_dir(),
        &paths::empty_dir_root(),
        dry_run,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::SystemTime;

    fn policy(older_than: Duration) -> GcPolicy {
        GcPolicy {
            older_than,
            tmp_grace: crate::disk::retention::DEFAULT_TMP_GRACE,
            transcript_retention: crate::config::HistoryRetention::Forever,
            team_notes_retention: crate::config::HistoryRetention::Forever,
            team_notes_open: |_| false,
        }
    }

    fn temp_owner(
        _: &crate::store::snapshot::AgentRollup,
    ) -> fn(&crate::agents::AgentState) -> Option<String> {
        |agent| agent.name.clone()
    }

    #[test]
    fn room_collection_isolated_and_preview_preserves_files() {
        let home = tempfile::tempdir().unwrap();
        let runtime_home = tempfile::tempdir().unwrap();
        let rooms: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|name| {
                let state = paths::StatePaths::under(
                    crate::WorkspaceId::from_project_root(&home.path().join(name)),
                    home.path(),
                )
                .unwrap();
                state.ensure_dirs().unwrap();
                let runtime = paths::RuntimePaths::for_state_under(&state, runtime_home.path());
                runtime.ensure_dirs().unwrap();
                let reader = state.out_reader_dir(Some("armer"));
                fs::create_dir_all(&reader).unwrap();
                let live = runtime.live_dir.join("stale.json");
                let wait = reader.join("wait-stale.output");
                for file in [&live, &wait] {
                    fs::write(file, b"stale").unwrap();
                    fs::File::open(file)
                        .unwrap()
                        .set_modified(SystemTime::now() - Duration::from_secs(15 * 86_400))
                        .unwrap();
                }
                (state, runtime, live, wait)
            })
            .collect();
        let (state, runtime, live, wait) = &rooms[0];
        for dry_run in [true, false] {
            let report = collect_room_under(
                state,
                runtime,
                policy(Duration::from_secs(7 * 86_400)),
                dry_run,
                |_, _| Ok(false),
                temp_owner,
            )
            .unwrap();
            assert_eq!(report.rooms.len(), 1);
            assert_eq!(report.rooms[0].name, state.dir_name.as_str());
            assert_eq!(report.runtime_roots_scanned, 1);
            assert_eq!(report.wait_outputs_removed, 1);
            assert_eq!(report.sidecar_files_removed, 1);
            assert_eq!(live.exists(), dry_run);
            assert_eq!(wait.exists(), dry_run);
            assert!(rooms[1].2.exists());
            assert!(rooms[1].3.exists());
        }
    }

    #[test]
    fn room_collection_removes_the_retired_channel_record() {
        let home = tempfile::tempdir().unwrap();
        let state = paths::StatePaths::under(
            crate::WorkspaceId::from_project_root(home.path()),
            home.path(),
        )
        .unwrap();
        state.ensure_dirs().unwrap();
        let runtime = paths::RuntimePaths::for_state_under(&state, home.path());
        runtime.ensure_dirs().unwrap();
        let retired = state.retired_channels_record();
        fs::create_dir_all(retired.parent().unwrap()).unwrap();
        fs::write(&retired, b"not json").unwrap();
        for dry_run in [true, false] {
            let report = collect_room_under(
                &state,
                &runtime,
                policy(Duration::ZERO),
                dry_run,
                |_, _| Ok(false),
                temp_owner,
            )
            .unwrap();
            let records = report.rooms[0]
                .classes
                .iter()
                .find(|class| class.class == "records")
                .expect("records class");
            assert_eq!((records.files_removed, records.bytes_removed), (1, 8));
            assert_eq!(retired.exists(), dry_run);
        }
    }

    #[test]
    fn absent_room_collection_creates_nothing() {
        let home = tempfile::tempdir().unwrap();
        let state = paths::StatePaths::under(
            crate::WorkspaceId::from_project_root(home.path()),
            home.path(),
        )
        .unwrap();
        let report = collect_room(
            &state,
            policy(Duration::ZERO),
            false,
            |_, _| Ok(false),
            temp_owner,
        )
        .unwrap();
        assert!(report.rooms.is_empty());
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn incompatible_room_collection_refuses_and_leaves_both_tiers() {
        let home = tempfile::tempdir().unwrap();
        let state = paths::StatePaths::under(
            crate::WorkspaceId::from_project_root(home.path()),
            home.path(),
        )
        .unwrap();
        state.ensure_dirs().unwrap();
        fs::write(state.root.join("workspace.json"), br#"{"layout":1}"#).unwrap();
        let runtime = paths::RuntimePaths::for_state_under(&state, home.path());
        runtime.ensure_dirs().unwrap();
        let live = runtime.live_dir.join("stale.json");
        fs::write(&live, b"keep").unwrap();
        assert!(
            collect_room_under(
                &state,
                &runtime,
                policy(Duration::ZERO),
                false,
                |_, _| Ok(false),
                temp_owner
            )
            .is_err()
        );
        assert!(live.exists());
        assert!(!state.workspace_lock.exists());
    }

    #[test]
    fn room_temp_collection_leaves_other_rooms_and_shared_files() {
        let home = tempfile::tempdir().unwrap();
        let runtime_home = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        let mut rooms = Vec::new();
        for name in ["a", "b"] {
            let state = paths::StatePaths::under(
                crate::WorkspaceId::from_project_root(&home.path().join(name)),
                home.path(),
            )
            .unwrap();
            state.ensure_dirs().unwrap();
            let runtime = paths::RuntimePaths::for_state_under(&state, runtime_home.path());
            runtime.ensure_dirs().unwrap();
            for root in [&state.root, &runtime.root] {
                let file = root.join("record.json.tmp.1.00000000000000000000000000000000");
                fs::write(&file, b"stale").unwrap();
                files.push(file);
            }
            rooms.push((state, runtime));
        }
        let shared = runtime_home
            .path()
            .join("record.json.tmp.1.00000000000000000000000000000000");
        fs::write(&shared, b"keep").unwrap();
        for dry_run in [true, false] {
            let report =
                collect_room_temps_under(&rooms[0].0, &rooms[0].1, Duration::ZERO, dry_run)
                    .unwrap();
            assert_eq!(report.files_removed, 2);
            assert_eq!(report.bytes_removed, 10);
            for file in &files[..2] {
                assert_eq!(file.exists(), dry_run);
            }
            for file in &files[2..] {
                assert!(file.exists());
            }
            assert!(shared.exists());
        }
    }

    #[test]
    fn complete_room_reports_includes_empty_and_missing_runtime_root_scans_zero() {
        let mut empty_report = GcReport {
            rooms: vec![RoomReport {
                name: "orphan-abcd".into(),
                classes: Vec::new(),
            }],
            ..GcReport::default()
        };
        complete_room_reports(&mut empty_report);
        assert!(
            empty_report.rooms[0]
                .classes
                .iter()
                .any(|class| class.class == "empty"),
            "{:?}",
            empty_report.rooms[0].classes
        );

        let home = tempfile::tempdir().unwrap();
        let runtime_home = tempfile::tempdir().unwrap();
        let state = paths::StatePaths::under(
            crate::WorkspaceId::from_project_root(home.path()),
            home.path(),
        )
        .unwrap();
        state.ensure_dirs().unwrap();
        let runtime = paths::RuntimePaths::for_state_under(&state, runtime_home.path());
        assert!(!runtime.root.exists());
        let report = collect_room_under(
            &state,
            &runtime,
            policy(Duration::ZERO),
            false,
            |_, _| Ok(false),
            temp_owner,
        )
        .unwrap();
        assert_eq!(report.runtime_roots_scanned, 0);
        assert!(
            report.rooms[0]
                .classes
                .iter()
                .any(|class| class.class == "live")
        );
        assert!(
            report.rooms[0]
                .classes
                .iter()
                .any(|class| class.class == "empty")
        );
    }

    #[test]
    fn dry_run_creates_no_lock_files_or_rewrites_workspace_record() {
        let home = tempfile::tempdir().unwrap();
        let runtime_home = tempfile::tempdir().unwrap();
        let project_root = home.path().join("project");
        fs::create_dir_all(project_root.join("sub")).unwrap();
        let canonical_root = project_root.canonicalize().unwrap();
        let resolved = crate::WorkspaceResolver::resolve(&canonical_root, None).unwrap();
        let state = paths::StatePaths::under(resolved.workspace_id.clone(), home.path()).unwrap();
        state.ensure_dirs().unwrap();
        let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
        record.project_root = canonical_root.join("sub").join("..");
        crate::workspace::record::write(&state, &record).unwrap();
        let record_before = fs::read(&state.workspace_record).unwrap();

        let runtime = paths::RuntimePaths::for_state_under(&state, runtime_home.path());
        runtime.ensure_dirs().unwrap();
        let relative = crate::store::notes::allocate(
            &state,
            "forge",
            None,
            &canonical_root,
            jiff::Timestamp::now(),
        )
        .unwrap();
        let notes_run = state.team_notes_dir.join(&relative);
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        for path in [&notes_run, &notes_run.join("run.json")] {
            fs::File::open(path).unwrap().set_modified(old).unwrap();
        }
        let board_lock = paths::RuntimePaths::for_state(&state)
            .unwrap()
            .board_lock(&canonical_root);
        assert!(!state.workspace_lock.exists());
        assert!(!board_lock.exists());

        let mut dry_policy = policy(Duration::ZERO);
        dry_policy.team_notes_retention =
            crate::config::HistoryRetention::Duration(Duration::from_secs(1));
        collect_classes_under(
            MachineRoots {
                home: home.path(),
                workspaces: &home.path().join("ws"),
                runtime_workspaces: &runtime_home.path().join("rimz/ws"),
                shared_root: &runtime_home.path().join("rimz/shared"),
            },
            dry_policy,
            true,
            &BTreeSet::new(),
            |state| {
                Ok(paths::RuntimePaths::for_state_under(
                    state,
                    runtime_home.path(),
                ))
            },
            |_, _| Ok(false),
            temp_owner,
        )
        .unwrap();

        let record_after = fs::read(&state.workspace_record).unwrap();
        assert_eq!(
            (
                state.workspace_lock.exists(),
                board_lock.exists(),
                record_after == record_before,
            ),
            (false, false, true),
            "dry run must not create locks or rewrite workspace.json"
        );
        assert!(notes_run.exists());
    }

    #[test]
    fn machine_gc_sweeps_rooms_sharing_session_name_and_skips_symlinks_and_layout1() {
        let home = tempfile::tempdir().unwrap();
        let runtime_home = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(15 * 86_400);
        let age = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

        let make_room = |label: &str, session_name: &str, updated_secs: i64| {
            let project_root = home.path().join(label);
            fs::create_dir_all(&project_root).unwrap();
            let canonical_root = project_root.canonicalize().unwrap();
            let mut resolved = crate::WorkspaceResolver::resolve(&canonical_root, None).unwrap();
            resolved.session_name = session_name.to_owned();
            let state =
                paths::StatePaths::under(resolved.workspace_id.clone(), home.path()).unwrap();
            state.ensure_dirs().unwrap();
            let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
            record.updated_at = jiff::Timestamp::from_second(updated_secs).unwrap();
            crate::workspace::record::write(&state, &record).unwrap();
            let archive = state
                .events_archive_dir
                .join("events.00000000000000000000000000000001.jsonl");
            fs::create_dir_all(&state.events_archive_dir).unwrap();
            fs::write(&archive, b"aged-archive").unwrap();
            age(&archive);
            (state, archive)
        };

        let (room_a, archive_a) = make_room("proj-a", "shared-session", 1_700_000_000);
        let (room_b, archive_b) = make_room("proj-b", "shared-session", 1_700_000_100);

        let layout1_root = home.path().join("proj-layout1");
        fs::create_dir_all(&layout1_root).unwrap();
        let layout1_id = crate::WorkspaceId::from_project_root(&layout1_root);
        let layout1_state = paths::StatePaths::under(layout1_id.clone(), home.path()).unwrap();
        layout1_state.ensure_dirs().unwrap();
        fs::write(
            &layout1_state.workspace_record,
            serde_json::json!({
                "layout": 1,
                "workspace_id": layout1_id,
                "project_root": layout1_root,
                "session_name": "legacy-room",
                "updated_at": jiff::Timestamp::UNIX_EPOCH,
            })
            .to_string(),
        )
        .unwrap();
        let layout1_archive = layout1_state
            .events_archive_dir
            .join("events.00000000000000000000000000000001.jsonl");
        fs::create_dir_all(&layout1_state.events_archive_dir).unwrap();
        fs::write(&layout1_archive, b"legacy-archive").unwrap();
        age(&layout1_archive);

        #[cfg(unix)]
        let (symlink_name, outside_archive) = {
            let outside_proj = home.path().join("outside-proj");
            fs::create_dir_all(&outside_proj).unwrap();
            let outside_resolved =
                crate::WorkspaceResolver::resolve(outside_proj.canonicalize().unwrap(), None)
                    .unwrap();
            let outside_record =
                crate::workspace::record::WorkspaceRecord::from_resolved(&outside_resolved);
            let outside_dir_name =
                paths::StatePaths::under(outside_resolved.workspace_id.clone(), home.path())
                    .unwrap()
                    .dir_name;
            let persisted_target = home.path().join("outside-target-room");
            fs::create_dir_all(persisted_target.join("log/archive")).unwrap();
            fs::write(
                persisted_target.join("workspace.json"),
                serde_json::to_vec(&outside_record).unwrap(),
            )
            .unwrap();
            let persisted_archive = persisted_target
                .join("log/archive")
                .join("events.00000000000000000000000000000001.jsonl");
            fs::write(&persisted_archive, b"outside-archive").unwrap();
            age(&persisted_archive);
            let link_path = home.path().join("ws").join(outside_dir_name.as_str());
            std::os::unix::fs::symlink(&persisted_target, &link_path).unwrap();
            (outside_dir_name.to_string(), persisted_archive)
        };

        let report = collect_classes_under(
            MachineRoots {
                home: home.path(),
                workspaces: &home.path().join("ws"),
                runtime_workspaces: &runtime_home.path().join("rimz/ws"),
                shared_root: &runtime_home.path().join("rimz/shared"),
            },
            policy(Duration::ZERO),
            false,
            &BTreeSet::new(),
            |state| {
                Ok(paths::RuntimePaths::for_state_under(
                    state,
                    runtime_home.path(),
                ))
            },
            |_, _| Ok(false),
            temp_owner,
        )
        .unwrap();

        assert!(
            !archive_a.exists() && !archive_b.exists(),
            "machine gc must sweep state classes of both rooms sharing a session_name"
        );
        assert!(
            report
                .rooms
                .iter()
                .any(|r| r.name == room_a.dir_name.as_str())
                && report
                    .rooms
                    .iter()
                    .any(|r| r.name == room_b.dir_name.as_str()),
            "both rooms must appear in report.rooms: {:?}",
            report.rooms.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        assert!(
            layout1_archive.exists(),
            "machine gc must skip unpruned layout-1 rooms"
        );
        #[cfg(unix)]
        {
            assert!(
                outside_archive.exists(),
                "machine gc must not follow symlinks under ws/"
            );
            assert!(
                report.rooms.iter().all(|r| r.name != symlink_name),
                "symlinked ws/ entry must not appear in report.rooms"
            );
        }
    }
}
