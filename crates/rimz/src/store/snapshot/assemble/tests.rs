use std::time::SystemTime;

use super::*;
use crate::store::snapshot::testkit::checkpoint_paths;

use crate::agents::AgentStatus;
use crate::agents::lifecycle::LifecycleSignal;
use crate::agents::{AgentLifecycleObservation, LaunchParams};
use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use crate::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};
use crate::store::event::EventEnvelope;
use crate::store::event_log;
use crate::store::snapshot::fold::ResumeOutcome;
#[cfg(target_os = "linux")]
use crate::store::snapshot::fold::RollupCursor;

fn build_runtime(paths: &StatePaths) -> Result<SidebarSnapshot> {
    Ok(assemble(
        paths,
        &catch_up_rollup(paths)?,
        RuntimeScope::Runtime,
    ))
}

fn write_workspace_record(paths: &StatePaths, project_root: PathBuf, root_class: RootClass) {
    record::write(
        paths,
        &record::WorkspaceRecord {
            layout: 2,
            workspace_id: paths.workspace_id.clone(),
            project_root,
            worktree_root: None,
            session_name: "rimz-legacy".to_owned(),
            root_class,
            rimz_bin: None,
            rimz_build: None,
            host_pid_ns: None,
            pins: Default::default(),
            remote_control_off: Default::default(),
            agent_shell: None,
            terminal_path: None,
            skipped: Vec::new(),
            updated_at: Timestamp::UNIX_EPOCH,
        },
    )
    .expect("write workspace record");
}

#[test]
fn display_name_normalizes_a_legacy_dotted_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).expect("state paths");
    paths.ensure_dirs().expect("state dirs");
    write_workspace_record(
        &paths,
        PathBuf::from("/srv/projects/rimz/child/.."),
        RootClass::Repo,
    );

    let identity = WorkspaceSnapshotIdentity::from_paths(&paths);
    assert_eq!(identity.display_name, "rimz");
    assert_eq!(
        identity.project_root.as_deref(),
        Some(std::path::Path::new("/srv/projects/rimz"))
    );
}

#[test]
fn display_name_falls_back_to_the_id_for_a_root_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).expect("state paths");
    paths.ensure_dirs().expect("state dirs");
    write_workspace_record(&paths, PathBuf::from("/tmp/.."), RootClass::Directory);

    let identity = WorkspaceSnapshotIdentity::from_paths(&paths);
    assert_eq!(identity.display_name, workspace.as_str());
    assert_eq!(identity.project_root, Some(PathBuf::from("/")));
    assert_eq!(identity.root_class, RootClass::Directory);
}

#[test]
fn build_applies_workspace_identity_from_one_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).expect("state paths");
    paths.ensure_dirs().expect("state dirs");
    let project_root = PathBuf::from("/srv/projects/identity");
    write_workspace_record(&paths, project_root.clone(), RootClass::Marker);

    let snapshot = build_runtime(&paths).expect("build snapshot");

    assert_eq!(snapshot.display_name, "identity");
    assert_eq!(snapshot.project_root, Some(project_root));
    assert_eq!(snapshot.root_class, RootClass::Marker);
}

#[test]
fn workspace_identity_reuses_the_parse_until_the_record_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let paths = checkpoint_paths(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    write_workspace_record(&paths, PathBuf::from("/srv/root-a"), RootClass::Repo);
    let first = WorkspaceSnapshotIdentity::from_paths(&paths);
    let warm = WorkspaceSnapshotIdentity::from_paths(&paths);
    assert!(
        Arc::ptr_eq(&first, &warm),
        "a warm identity read must reuse its parse"
    );

    write_workspace_record(&paths, PathBuf::from("/srv/root-b"), RootClass::Marker);
    let replaced = WorkspaceSnapshotIdentity::from_paths(&paths);
    assert!(!Arc::ptr_eq(&first, &replaced));
    assert_eq!(
        replaced.project_root.as_deref(),
        Some(std::path::Path::new("/srv/root-b"))
    );
    assert_eq!(replaced.root_class, RootClass::Marker);
}

#[test]
fn missing_or_malformed_workspace_record_uses_identity_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).expect("state paths");
    paths.ensure_dirs().expect("state dirs");

    for corrupt in [false, true] {
        if corrupt {
            std::fs::write(&paths.workspace_record, b"not json").expect("corrupt record");
        }
        let identity = WorkspaceSnapshotIdentity::from_paths(&paths);
        assert_eq!(identity.display_name, workspace.as_str());
        assert_eq!(identity.project_root, None);
        assert_eq!(identity.root_class, RootClass::Repo);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn build_from_expels_dead_pid_agent_like_the_live_read() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let alive = lifecycle(&workspace, "sess-live", None);
    let dead = lifecycle(&workspace, "sess-dead", Some(u32::MAX));
    let ended_start = lifecycle(&workspace, "sess-ended", None);
    let ended = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionEnd",
        &AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-ended")),
            LifecycleSignal::Ended,
        ),
    );
    event_log::append(&paths.events_log, &alive).unwrap();
    event_log::append(&paths.events_log, &dead).unwrap();
    event_log::append(&paths.events_log, &ended_start).unwrap();
    event_log::append(&paths.events_log, &ended).unwrap();

    let snapshot = build_runtime(&paths).unwrap();
    let ids: Vec<&str> = snapshot
        .agents
        .iter()
        .map(|a| a.agent_id.as_str())
        .collect();
    assert!(
        ids.contains(&"sess-live"),
        "an ownerless (abstaining) agent must survive: {ids:?}"
    );
    assert!(
        !ids.contains(&"sess-dead"),
        "a dead-pid agent must be expelled so latest.json matches the live read: {ids:?}"
    );
    assert!(
        !ids.contains(&"sess-ended"),
        "an ended durable row must stay out of latest.json: {ids:?}"
    );
}

#[test]
fn assemble_keeps_ended_launched_child_on_live_parent_card() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let now = Timestamp::now();
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%parent");
    let mut pane = PaneRef::from_id(pane_id);
    pane.command = Some("claude".to_owned());
    pane.cwd = Some(dir.path().display().to_string());
    let mut parent = crate::testkit::agent_state("claude", "parent", now);
    parent.pane = Some(pane.clone());
    parent.worktree_path = pane.cwd.clone();

    let mut child = crate::testkit::agent_state("codex", "child", now);
    child.status = AgentStatus::Success;
    child.ended_at = Some(now);
    child.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "child",
        u32::MAX,
        None,
    ));
    child.parent_agent_kind = Some(parent.kind.clone());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);

    let snapshot = assemble(
        &paths,
        &Rollup::from_agents(vec![parent, child]),
        RuntimeScope::Runtime,
    )
    .with_live_panes(vec![pane]);
    let card = snapshot
        .rows()
        .find(|row| row.id == "parent")
        .expect("live parent card");
    let children = card.sub_agents();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "child");
    assert_eq!(children[0].status, AgentStatus::Success);
}

#[cfg(target_os = "linux")]
#[test]
fn build_from_fences_dead_pid_agent_before_reap() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    event_log::append(
        &paths.events_log,
        &lifecycle(&workspace, "sess-dead", Some(u32::MAX)),
    )
    .unwrap();

    let snapshot = build_runtime(&paths).unwrap();
    let dead_key = (
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-dead"),
    );
    assert!(snapshot.fenced_sessions.contains(&dead_key));
    assert!(
        snapshot
            .agents
            .iter()
            .all(|agent| agent.agent_id != "sess-dead")
    );
}

#[test]
fn published_snapshot_carries_fenced_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let live = lifecycle(&workspace, "sess-live", None);
    let ended_start = lifecycle(&workspace, "sess-ended", None);
    let ended = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionEnd",
        &AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-ended")),
            LifecycleSignal::Ended,
        ),
    );
    event_log::append(&paths.events_log, &live).unwrap();
    event_log::append(&paths.events_log, &ended_start).unwrap();
    event_log::append(&paths.events_log, &ended).unwrap();

    let ended_key = (
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-ended"),
    );
    let live_key = (
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("sess-live"),
    );
    let snapshot = build_runtime(&paths).unwrap();
    assert!(snapshot.fenced_sessions.contains(&ended_key));
    assert!(!snapshot.fenced_sessions.contains(&live_key));

    rebuild(&paths).unwrap();
    let published = read_fresh_latest(&paths).expect("published snapshot is fresh");
    assert!(published.fenced_sessions.contains(&ended_key));
    assert!(!published.fenced_sessions.contains(&live_key));
    assert_eq!(published.agents, snapshot.agents);
    assert_eq!(published.agent_panes, snapshot.agent_panes);
    assert_eq!(published.resume_outcomes, snapshot.resume_outcomes);
}

#[test]
fn populated_snapshot_preserves_json_round_trip() {
    use crate::store::snapshot::testkit::{epoch, room_with_agent_panes};
    let mut snapshot =
        room_with_agent_panes(vec![crate::testkit::agent_state("claude", "live", epoch())]);
    snapshot.resume_outcomes = Some(
        vec![ResumeOutcome {
            message_id: crate::ids::MessageId::new(),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("ended"),
            agent_name: Some("ended".into()),
            status: crate::store::message::MessageStatus::Delivered,
            enqueued_at: epoch(),
            updated_at: epoch(),
        }]
        .into(),
    );
    Arc::make_mut(&mut snapshot.fenced_sessions).insert((
        AgentKind::new_unchecked("claude"),
        AgentSessionId::from("ended"),
    ));
    snapshot.worktree_roots.push(PathBuf::from("/tmp/x"));
    assert!(!snapshot.agent_panes.is_empty());
    assert_eq!(snapshot.rows().count(), 1);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let decoded: SidebarSnapshot = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bytes, serde_json::to_vec(&decoded).unwrap());
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for name in [
        "agents",
        "agent_panes",
        "resume_outcomes",
        "fenced_sessions",
        "worktree_roots",
    ] {
        assert!(json[name].is_array(), "{name} keeps its array wire shape");
        assert_eq!(json[name].as_array().unwrap().len(), 1);
    }
    assert!(json["worktree_groups"][0]["rows"].is_array());
}

#[test]
fn read_fresh_latest_serves_only_when_it_reflects_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    assert!(read_fresh_latest(&paths).is_none());

    event_log::append(&paths.events_log, &lifecycle(&workspace, "a", None)).unwrap();
    rebuild(&paths).unwrap();

    assert!(
        read_fresh_latest(&paths).is_some(),
        "stamp matches the live log → serve the published view"
    );

    event_log::append(&paths.events_log, &lifecycle(&workspace, "b", None)).unwrap();
    std::fs::File::open(&paths.events_log)
        .unwrap()
        .set_modified(SystemTime::now() - std::time::Duration::from_secs(60))
        .unwrap();
    assert!(
        read_fresh_latest(&paths).is_none(),
        "log outran the stamp → a just-appended event is unreflected; re-project"
    );

    rebuild(&paths).unwrap();
    assert!(
        read_fresh_latest(&paths).is_some(),
        "republish reflects the appended event → served again"
    );
}

#[test]
fn read_fresh_latest_caches_stale_parse_for_repeated_reads() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "a", None)).unwrap();
    rebuild(&paths).unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "b", None)).unwrap();

    let latest = paths.latest_snapshot().unwrap();
    let cached = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert!(
                    read_fresh_latest(&paths).is_none(),
                    "stale latest.json must not serve as fresh"
                );
                LATEST_PARSE_CACHE.with(|cache| cache.get_stamped(&StampedPath::of(&latest)))
            })
            .join()
            .unwrap()
    });
    assert!(
        cached.is_some(),
        "stale latest.json parse must still populate the identity-keyed parse cache"
    );
}

#[test]
fn read_fresh_latest_restamps_clock_on_parse_cache_hit() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "a", None)).unwrap();
    rebuild(&paths).unwrap();

    let latest = paths.latest_snapshot().unwrap();
    let mut stale_clock = read_fresh_latest(&paths).expect("fresh snapshot");
    stale_clock.display_name = "cached-parse".to_owned();
    stale_clock.now = Timestamp::UNIX_EPOCH;
    let stamped = StampedPath::of(&latest);
    LATEST_PARSE_CACHE.with(|cache| cache.store_stamped(&stamped, Arc::new(stale_clock)));

    let before = Timestamp::now();
    let hit = read_fresh_latest(&paths).expect("fresh snapshot from cache");
    assert_eq!(
        hit.display_name, "cached-parse",
        "unchanged file stamp must serve the cached parse"
    );
    assert!(
        hit.now >= before,
        "parse-cache hit must re-stamp snapshot.now at the read instant"
    );
}

#[test]
fn read_fresh_latest_reloads_equal_length_same_mtime_rename() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "sess-aaaa", None)).unwrap();
    rebuild(&paths).unwrap();

    let warmed = read_fresh_latest(&paths).expect("fresh snapshot");
    assert_eq!(warmed.agents[0].agent_id, "sess-aaaa");

    let latest = paths.latest_snapshot().unwrap();
    let before = std::fs::metadata(&latest).unwrap();
    let mtime = before.modified().unwrap();
    let swapped = std::fs::read_to_string(&latest)
        .unwrap()
        .replace("sess-aaaa", "sess-bbbb");
    let temp = latest.with_extension("json.swap");
    std::fs::write(&temp, &swapped).unwrap();
    std::fs::File::open(&temp)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    std::fs::rename(&temp, &latest).unwrap();

    let after = std::fs::metadata(&latest).unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified().unwrap(), mtime);
    assert_ne!((after.dev(), after.ino()), (before.dev(), before.ino()));

    let reloaded = read_fresh_latest(&paths).expect("reloaded snapshot");
    assert_eq!(reloaded.agents[0].agent_id, "sess-bbbb");
}

#[test]
fn read_fresh_latest_rejects_another_generation_even_at_the_same_length() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "a", None)).unwrap();
    rebuild(&paths).unwrap();
    assert!(read_fresh_latest(&paths).is_some());
    atomic::write_temp_then_rename(&paths.log_generation, &serde_json::json!({"generation": 7}))
        .unwrap();

    let warm = read_fresh_latest(&paths);
    let cold = read_fresh_latest_cold(&paths);
    assert_eq!(
        (warm.is_none(), cold.is_none()),
        (true, true),
        "neither a cached parse nor a cold read may alias equal offsets across generations"
    );
    rebuild(&paths).unwrap();
    let current = read_fresh_latest(&paths).unwrap();
    assert_eq!(current.reflects_log.unwrap().generation, 7);
}

#[test]
fn read_fresh_latest_rejects_version_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "a", None)).unwrap();
    rebuild(&paths).unwrap();
    assert!(
        read_fresh_latest(&paths).is_some(),
        "rebuilt snapshots carry the current version"
    );

    let bytes = std::fs::read(paths.latest_snapshot().unwrap()).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    legacy["snapshot_version"] = serde_json::json!(70);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();

    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "old latest.json with a mismatched version is not fresh"
    );
    let rebuilt = build_runtime(&paths).unwrap();
    assert!(
        rebuilt.snapshot_version == SNAPSHOT_VERSION,
        "fallback rebuild stamps the current snapshot version"
    );
}

#[test]
fn pre_molt_latest_snapshot_refolds_the_succession_link() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    event_log::append(&paths.events_log, &EventEnvelope::new(
        workspace, "session", "claude", "agent", "agent.launched",
        serde_json::json!({"agent_id": "launch_new", "agent_name": "successor", "molted_from": "launch_old"}),
    )).unwrap();
    const LAST_PRE_MOLT_SNAPSHOT_VERSION: u32 = 39;
    let mut legacy = rebuild(&paths).unwrap();
    legacy.snapshot_version = LAST_PRE_MOLT_SNAPSHOT_VERSION;
    for agent in Arc::make_mut(&mut legacy.agents) {
        agent.molted_from = None;
    }
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "a pre-molt latest.json cannot serve a lost succession link"
    );
    let rebuilt = build_runtime(&paths).unwrap();
    assert_eq!(
        rebuilt
            .agents
            .iter()
            .find(|agent| agent.agent_id == "launch_new")
            .unwrap()
            .molted_from
            .as_deref(),
        Some("launch_old")
    );
}

#[test]
fn pre_rewarm_estimate_snapshot_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(42);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "pre-estimate snapshots must be reprojected"
    );
}

#[test]
fn a_reaped_unended_swap_holder_keeps_the_replaced_session_out_of_the_role() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let mut predecessor = crate::testkit::agent_state("claude", "predecessor", now);
    predecessor.launch_id = Some("launch_old".into());
    predecessor.role = Some("reviewer".to_owned());
    predecessor.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%3")));
    let stale = Timestamp::from_second(
        now.as_second() - crate::store::session_death::GHOST_SESSION_TTL_SECS - 1,
    )
    .unwrap();
    let mut successor = crate::testkit::agent_state("claude", "launch_successor", stale);
    successor.launch_id = predecessor.launch_id.clone();
    successor.epoch = 1;
    successor.launch_bound = true;
    successor.role = predecessor.role.clone();
    successor.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%4")));

    let snapshot = assemble(
        &paths,
        &Rollup::from_agents(vec![predecessor, successor]),
        RuntimeScope::Runtime,
    );

    assert_eq!(
        snapshot
            .agents
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        Vec::<&str>::new(),
        "the replaced session never comes back as the agent's card"
    );
    assert!(crate::address::role_holders(snapshot.agents.iter(), "reviewer").is_empty());
}

#[test]
fn pre_workflow_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let snapshot = rebuild(&paths).unwrap();
    let mut legacy = serde_json::to_value(snapshot).unwrap();
    legacy["snapshot_version"] = serde_json::json!(44);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "a pre-workflow view must be refolded"
    );
}

#[test]
fn pre_reached_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(77);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "a snapshot without journal-derived reached flags must be refolded"
    );
}

#[test]
fn pre_130_launched_kind_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(129);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before SidebarLaunched carried solo provider kind must refold"
    );
}

#[test]
fn pre_129_report_to_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(128);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentState carried report_to must refold"
    );
}

#[test]
fn snapshot_card_yolo_contract_is_version_159() {
    assert_eq!(crate::store::snapshot::SNAPSHOT_VERSION, 159);
}

#[test]
fn pre_159_card_yolo_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(158);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentCard carried yolo must refold"
    );
}

#[test]
fn pre_158_unstamped_swap_stale_fence_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(157);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before unstamped cross-pane swap events were fenced stale must refold"
    );
}

#[test]
fn pre_157_keepalive_ping_task_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(156);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before keepalive pings preserved task must refold"
    );
}

#[test]
fn pre_156_card_wake_error_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(155);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before a card carried its refused wake must refold"
    );
}

#[test]
fn pre_155_hibernation_vocabulary_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(154);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before hibernation vocabulary fields were unified must refold"
    );
}

#[test]
fn pre_154_request_retry_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(153);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentContext carried request_retry must refold"
    );
}

#[test]
fn pre_153_session_end_reason_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(152);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentCard carried predecessor_end_reason must refold"
    );
}

#[test]
fn pre_152_live_permission_mode_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(151);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentContext carried permission_mode must refold"
    );
}

#[test]
fn pre_151_native_child_outcome_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(150);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before SidebarSubAgent carried outcome must refold"
    );
}

#[test]
fn pre_150_plan_body_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(149);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before OpenAsk and AgentCard carried plan_excerpt must refold"
    );
}

#[test]
fn pre_149_permission_tool_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(148);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before OpenAsk and AgentCard carried permission_tool must refold"
    );
}

#[test]
fn pre_148_current_tool_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(147);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentCard carried current_tool must refold"
    );
}

#[test]
fn pre_147_labels_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(146);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentState carried labels must refold"
    );
}

#[test]
fn pre_146_middleware_stamp_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(145);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentState carried middleware must refold"
    );
}

#[test]
fn pre_145_workflow_tier_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(144);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before Automation::Workflow carried tier must refold"
    );
}

#[test]
fn pre_144_context_reading_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(143);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentCard carried context_reading and D folded whole readings must refold"
    );
}

#[test]
fn pre_143_diff_review_ask_kind_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(142);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before OpenAsk carried diff_review must refold"
    );
}

#[test]
fn pre_142_assumed_cache_clock_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(141);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before CacheClock carried assumed must refold"
    );
}

#[test]
fn pre_141_auto_approve_granted_mode_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(140);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before OpenAsk carried granted_mode must refold"
    );
}

#[test]
fn pre_140_auto_approve_mode_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(139);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentState carried the additive auto_approve mode key must refold"
    );
}

#[test]
fn pre_139_superseded_turn_report_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(138);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before superseded turn reports preserved the prior row must refold"
    );
}

#[test]
fn pre_138_launch_record_harness_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(137);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before LaunchRecord carried harness must refold"
    );
}

#[test]
fn pre_137_provider_panel_balance_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(136);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before SidebarProviderPanel carried balance must refold"
    );
}

#[test]
fn pre_136_existing_session_launch_noop_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(135);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before reduce_agent_launch ignored duplicate or stale Bound events for already-bound non-provisional sessions must refold"
    );
}

#[test]
fn pre_135_card_hibernating_badge_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(134);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentCard carried hibernation badge state must refold"
    );
}

#[test]
fn pre_134_rotated_clear_successor_link_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(133);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before post-rotation /clear successors hydrated their carried same-instance predecessor must refold"
    );
}

#[test]
fn pre_133_hand_started_clear_link_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(132);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before hand-started /clear successors inherited their root's launch id must refold"
    );
}

#[test]
fn pre_132_launch_record_code_mode_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(131);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before LaunchRecord carried code_mode must refold"
    );
}

#[test]
fn pre_131_stall_interrupt_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(130);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before AgentState carried stall_interrupt must refold"
    );
}

#[test]
fn pre_128_launched_facts_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(127);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before SidebarLaunched carried finish instant, round, verdict, and reopen session must refold"
    );
}

#[test]
fn pre_127_subagent_quiet_since_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(126);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before subagents carried quiet_since must refold"
    );
}

#[test]
fn pre_126_workflow_slot_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(125);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views with one workflow slot per worktree group must refold into run lines"
    );
}

#[test]
fn pre_125_fire_onless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(124);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before rows carried their booking's `on` must refold"
    );
}

#[test]
fn pre_124_launch_reannounce_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(123);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views that kept a row for a launch re-announced after a rotation must refold"
    );
}

#[test]
fn pre_123_no_request_window_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(122);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views published before the no-request window rode the attention config must refold"
    );
}

#[test]
fn pre_120_resumable_reopen_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(119);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views that offered to reopen a child whose session cannot resume must refold"
    );
}

#[test]
fn pre_121_past_stop_less_continue_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(120);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose owed continues dropped whether they survive a stop must refold"
    );
}

#[test]
fn pre_119_script_held_by_ask_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(118);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose scripts held by their own ask still counted as running must refold"
    );
}

#[test]
fn pre_122_launchedless_card_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(121);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose cards carry no launched entries must refold"
    );
}

#[test]
fn pre_118_adopted_subagent_identity_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(117);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose adopted subagents kept their parent's launch identity, or whose stopped \
         children kept their shells, must refold"
    );
}

#[test]
fn pre_117_subagent_reopenless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(116);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose subagent entries lack reopenable/rested_at, the round rule, and the kept \
         verdict must refold"
    );
}

#[test]
fn pre_116_unmarked_delegated_wait_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(115);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views built before delegated_wait projection must refold"
    );
}

#[test]
fn pre_115_in_turn_latch_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(114);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views folded before in-turn automatic closes cleared compacted_awaiting_prompt must refold"
    );
}

#[test]
fn pre_114_untracked_low_water_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(113);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose soft-compact marks lack low-water fill must refold"
    );
}

#[test]
fn pre_113_bracket_counted_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(112);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose rows counted false compaction closes must refold"
    );
}

#[test]
fn pre_112_scriptless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(111);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose rows carry no background scripts must refold"
    );
}

#[test]
fn pre_111_compaction_stampless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(110);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose rows carry no last compaction instant must refold"
    );
}

#[test]
fn pre_110_drain_lagless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(109);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views that cannot carry the hook drain lag must refold"
    );
}

#[test]
fn pre_109_entry_grammarless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(108);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose entries carry no profile, lane or description must refold"
    );
}

#[test]
fn pre_108_account_unstamped_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(107);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose live accounts carry no source read instant must refold"
    );
}

#[test]
fn pre_107_depthless_automation_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(106);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose workflow automation carries no depth must refold"
    );
}

#[test]
fn pre_106_uploadless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(105);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views that carry no paste upload row must refold"
    );
}

#[test]
fn pre_105_soft_compact_cycle_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(104);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose rows carry the soft-compaction cycle's progress mark must refold"
    );
}

#[test]
fn pre_104_chainless_owner_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(103);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent owners carry no ancestor pids must refold"
    );
}

#[test]
fn pre_103_awaitless_card_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(102);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent cards carry no awaited-agents list must refold"
    );
}

#[test]
fn pre_102_fireless_agent_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(101);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent rows carry no loop fire stamp must refold"
    );
}

#[test]
fn pre_101_epochless_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(100);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent rows carry no swap epoch or replaced mark must refold"
    );
}

#[test]
fn pre_100_bookingless_card_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(99);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent cards carry no loop bookings, or whose fired bookings cannot say \
         they are starting, must refold"
    );
}

#[test]
fn pre_99_two_state_redeem_forecast_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(98);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose redeem forecast predates the user's soon and now states must refold"
    );
}

#[test]
fn pre_98_trunk_basename_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(97);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views that read trunk's basename or a lane-less row as trunk must refold"
    );
}

#[test]
fn pre_97_chainless_loop_launch_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(96);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose loop-fired rows carry no booking chain must refold"
    );
}

#[test]
fn pre_96_prior_turn_less_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(95);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent rows carry no prior turn stamps must refold"
    );
}

#[test]
fn pre_95_branch_split_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(94);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views grouped per branch, with branch-named headers, must refold"
    );
}

#[test]
fn pre_94_row_lane_less_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(93);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose sidebar and pane rows carry no lane must refold"
    );
}

#[test]
fn pre_93_lane_less_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(92);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views whose agent rows carry no lane must refold"
    );
}

#[test]
fn pre_92_recorded_cache_request_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(91);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views without a ping's open stamp or a recorded cache request must refold"
    );
}

#[test]
fn pre_91_subagent_compacting_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(90);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views without a child's compacting reading must refold"
    );
}

#[test]
fn pre_90_skipped_settings_count_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(89);
    legacy["skipped_settings"] = serde_json::json!(2);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "a view carrying only a skipped count must refold"
    );
}

#[test]
fn pre_85_message_marks_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(84);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "views without message marks must refold"
    );
}

#[test]
fn pre_87_workflow_notice_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(86);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_tune_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(85);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_raised_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let paths = checkpoint_paths(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(87);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_89_client_modes_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(88);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_pr_conflict_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(81);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_notes_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(83);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_question_count_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(82);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_loop_section_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(83);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_capacity_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(80);
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(read_fresh_latest_cold(&paths).is_none());
}

#[test]
fn pre_stall_snapshot_is_not_a_fresh_view() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut legacy = serde_json::to_value(rebuild(&paths).unwrap()).unwrap();
    legacy["snapshot_version"] = serde_json::json!(78);
    legacy.as_object_mut().unwrap().remove("stall");
    atomic::write_temp_then_rename_cache(&paths.latest_snapshot().unwrap(), &legacy).unwrap();
    assert!(
        read_fresh_latest_cold(&paths).is_none(),
        "a pre-stall snapshot must be refolded"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_warm_fold_fences_a_dead_owner_once_the_record_names_this_host() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    write_workspace_record(&paths, dir.path().to_path_buf(), RootClass::Repo);
    let host_ns = crate::proc::pid_namespace_id().unwrap();
    let dead = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionStart",
        &AgentLifecycleObservation {
            agent_pid: Some(42),
            agent_process_start: Some(format!("ns:{host_ns}9:42")),
            ..AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-dead")),
                LifecycleSignal::Registered,
            )
        },
    );
    event_log::append(&paths.events_log, &dead).unwrap();
    let mut cursor = RollupCursor::new();
    let mut read = || {
        let rollup = cursor.fold(&paths).unwrap();
        let snapshot = assemble(&paths, &rollup, RuntimeScope::Runtime);
        (
            snapshot
                .agents
                .iter()
                .any(|agent| agent.agent_id == "sess-dead"),
            snapshot.fenced_sessions.contains(&(
                AgentKind::new_unchecked("claude"),
                AgentSessionId::from("sess-dead"),
            )),
        )
    };
    assert_eq!(
        read(),
        (true, false),
        "a reader the record does not name as the host cannot judge another namespace"
    );

    let mut stamped: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
    stamped["host_pid_ns"] = host_ns.into();
    std::fs::write(&paths.workspace_record, stamped.to_string()).unwrap();
    event_log::append(&paths.events_log, &lifecycle(&workspace, "sess-live", None)).unwrap();

    assert_eq!(
        read(),
        (false, true),
        "the fold that reads the delta learns the host namespace before liveness is judged"
    );
}

fn read_fresh_latest_cold(paths: &StatePaths) -> Option<SidebarSnapshot> {
    std::thread::scope(|scope| scope.spawn(|| read_fresh_latest(paths)).join().unwrap())
}

fn lifecycle(workspace: &WorkspaceId, agent_id: &str, agent_pid: Option<u32>) -> EventEnvelope {
    let observation = AgentLifecycleObservation {
        on_screen: None,
        state_snapshot: None,
        ask_queue: None,
        agent_id: Some(AgentSessionId::from(agent_id)),
        agent_name: None,
        launch_id: None,
        launch: LaunchParams::default(),
        signal: LifecycleSignal::Registered,
        end_reason: None,
        subagent_outcome: None,
        agent_pid,
        account_key: None,
        agent_process_start: None,
        runtime_owner: None,
        worktree_path: None,
        worktree_branch: None,
        task: None,
        prompt: None,
        description: None,
        transcript_path: None,
        origin: None,
        compacted_from: None,
        retired_context_tokens: None,
        compaction_evidence: None,
        usage: crate::agents::AgentUsageSummary::default(),
        pane_id: None,
        pane_stamp: None,
        parent_agent_id: None,
        background_shells: None,
        background_scripts: None,
        script_ask: false,
    };
    EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionStart",
        &observation,
    )
}

#[cfg(target_os = "linux")]
#[test]
fn build_audit_with_cursor_preserves_audit_rows_matches_fenced_sessions_and_reuses_warm_cursor() {
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let live = lifecycle(&workspace, "sess-live", None);
    let dead = lifecycle(&workspace, "sess-dead", Some(u32::MAX));
    let ended_start = lifecycle(&workspace, "sess-ended", None);
    let ended = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "SessionEnd",
        &AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-ended")),
            LifecycleSignal::Ended,
        ),
    );
    let mut old_ghost = lifecycle(&workspace, "sess-old-ghost", None);
    old_ghost.timestamp = Timestamp::now() - jiff::SignedDuration::from_hours(48);

    let attach_swap = |id: &str, epoch: u32, pane: &str| {
        EventEnvelope::agent_attached(
            workspace.clone(),
            "session",
            &AgentKind::new_unchecked("claude"),
            crate::store::event::AgentAttachPayload {
                record: None,
                tier: None,
                middleware: None,
                labels: Default::default(),
                mode: None,
                agent_id: AgentSessionId::from(id),
                isolation: None,
                effective_isolation: None,
                launch_id: Some(AgentSessionId::from("launch-swap")),
                epoch: Some(epoch),
                login: None,
                pane_id: PaneId::from_parts(MuxName::Tmux, pane),
                pane_pid: None,
                runtime_owner: crate::store::runtime::current_process_owner(
                    RuntimeOwnerKind::Agent,
                    id,
                ),
            },
        )
    };
    let replaced_old = attach_swap("sess-replaced", 1, "%11");
    let replacement = attach_swap("sess-winner", 2, "%12");

    for ev in [
        &live,
        &dead,
        &ended_start,
        &ended,
        &old_ghost,
        &replaced_old,
        &replacement,
    ] {
        event_log::append(&paths.events_log, ev).unwrap();
    }
    rebuild(&paths).unwrap();

    let mut runtime_cursor = RollupCursor::new();
    let runtime_rollup = runtime_cursor.fold(&paths).unwrap();
    let runtime_snap = assemble(&paths, &runtime_rollup, RuntimeScope::Runtime);

    let mut audit_cursor = RollupCursor::new();
    let latest_before = crate::testkit::WORK_COUNTERS
        .latest_bytes_parsed
        .load(Ordering::Relaxed);
    let audit_rollup = audit_cursor.fold(&paths).unwrap();
    let audit_snap = assemble(&paths, &audit_rollup, RuntimeScope::Audit);
    let latest_delta = crate::testkit::WORK_COUNTERS
        .latest_bytes_parsed
        .load(Ordering::Relaxed)
        - latest_before;
    assert_eq!(
        latest_delta, 0,
        "Audit assembly must never parse latest.json"
    );

    let by_id = |id: &str| audit_snap.agents.iter().find(|agent| agent.agent_id == id);
    assert!(by_id("sess-live").is_some(), "live row preserved");
    assert!(by_id("sess-dead").is_some(), "dead-owner row preserved");
    assert!(by_id("sess-ended").is_some(), "ended row preserved");
    assert!(
        by_id("sess-old-ghost").is_some(),
        "old pidless row preserved without reap_stale_sessions()"
    );
    assert!(
        by_id("sess-replaced").is_some_and(|agent| agent.replaced),
        "replaced row preserved with replaced=true"
    );
    assert!(
        by_id("sess-winner").is_some_and(|agent| !agent.replaced),
        "replacement winner preserved with replaced=false"
    );
    assert_eq!(
        audit_snap.fenced_sessions, runtime_snap.fenced_sessions,
        "Audit snapshot fenced_sessions must match runtime snapshot"
    );
    assert!(
        runtime_snap
            .agents
            .iter()
            .all(|agent| agent.agent_id != "sess-old-ghost"),
        "control: runtime snapshot reaped old pidless row"
    );

    let before_len = std::fs::metadata(&paths.events_log).unwrap().len();
    let active = EventEnvelope::agent_lifecycle(
        workspace.clone(),
        "session",
        "claude",
        "UserPromptSubmit",
        &AgentLifecycleObservation::new(
            Some(AgentSessionId::from("sess-live")),
            LifecycleSignal::TurnStarted { turn_id: None },
        ),
    );
    event_log::append(&paths.events_log, &active).unwrap();
    let delta_bytes = std::fs::metadata(&paths.events_log).unwrap().len() - before_len;
    assert!(delta_bytes > 0);

    let rollup_before = crate::testkit::WORK_COUNTERS
        .rollup_bytes_parsed
        .load(Ordering::Relaxed);
    let latest_before = crate::testkit::WORK_COUNTERS
        .latest_bytes_parsed
        .load(Ordering::Relaxed);
    let log_before = crate::store::event_log::testkit::bytes_read_under(&paths.events_log);
    let audit_rollup = audit_cursor.fold(&paths).unwrap();
    let _ = assemble(&paths, &audit_rollup, RuntimeScope::Audit);
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .rollup_bytes_parsed
            .load(Ordering::Relaxed)
            - rollup_before,
        0,
        "warm Audit cursor must perform 0 cold rollup.json parses"
    );
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .latest_bytes_parsed
            .load(Ordering::Relaxed)
            - latest_before,
        0,
        "warm Audit cursor must perform 0 latest.json parses"
    );
    assert_eq!(
        crate::store::event_log::testkit::bytes_read_under(&paths.events_log) - log_before,
        delta_bytes,
        "warm Audit cursor must scan the appended delta exactly once"
    );

    let idle_before = crate::store::event_log::testkit::bytes_read_under(&paths.events_log);
    let audit_rollup = audit_cursor.fold(&paths).unwrap();
    let _ = assemble(&paths, &audit_rollup, RuntimeScope::Audit);
    assert_eq!(
        crate::store::event_log::testkit::bytes_read_under(&paths.events_log) - idle_before,
        0,
        "steady-state warm Audit cursor must scan 0 log bytes"
    );
}

#[test]
fn native_child_outcome_projects_only_provider_reported_stops() {
    use crate::agents::SubagentOutcome;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();

    let now = Timestamp::now();
    let old = now - Duration::from_secs(7_200);
    let pane_id = PaneId::from_parts(MuxName::Tmux, "%parent");
    let mut pane = PaneRef::from_id(pane_id.clone());
    pane.session_name = "session".to_owned();
    pane.command = Some("dsh-tui".to_owned());
    pane.cwd = Some(dir.path().display().to_string());

    let append_obs = |event_name: &str, obs: &AgentLifecycleObservation, at: Timestamp| {
        let mut envelope = EventEnvelope::agent_lifecycle(
            workspace.clone(),
            "session",
            "deepseek",
            event_name,
            obs,
        );
        envelope.timestamp = at;
        event_log::append(&paths.events_log, &envelope).unwrap();
    };

    let mut parent_start = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    parent_start.pane_id = Some(pane_id.clone());
    parent_start.worktree_path = pane.cwd.clone();
    append_obs("turn_start", &parent_start, old);

    let start_child = |id: &str, at: Timestamp| {
        let mut obs = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::SubagentStarted,
        );
        obs.parent_agent_id = Some(AgentSessionId::from("parent"));
        obs.pane_id = Some(pane_id.clone());
        obs.worktree_path = pane.cwd.clone();
        append_obs("subagent_start", &obs, at);
    };
    let stop_child = |id: &str, errored: bool, outcome: Option<SubagentOutcome>, at: Timestamp| {
        let mut obs = AgentLifecycleObservation::new(
            Some(AgentSessionId::from(id)),
            LifecycleSignal::SubagentStopped { errored },
        );
        obs.parent_agent_id = Some(AgentSessionId::from("parent"));
        obs.subagent_outcome = outcome;
        obs.pane_id = Some(pane_id.clone());
        obs.worktree_path = pane.cwd.clone();
        append_obs("subagent_end", &obs, at);
    };

    for (id, errored, outcome) in [
        ("child-ok", false, Some(SubagentOutcome::Succeeded)),
        ("child-fail", true, Some(SubagentOutcome::Failed)),
        ("child-cancel", false, Some(SubagentOutcome::Cancelled)),
    ] {
        start_child(id, now - Duration::from_secs(60));
        stop_child(id, errored, outcome, now - Duration::from_secs(30));
    }
    start_child("child-stalled", old);
    let mut parent_ping = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::ToolUsed {
            effect: crate::agents::ToolEffect::Observed,
            name: None,
            native_key: None,
            turn_id: None,
        },
    );
    parent_ping.pane_id = Some(pane_id.clone());
    parent_ping.worktree_path = pane.cwd.clone();
    append_obs("tool_end", &parent_ping, now - Duration::from_secs(15));

    let running_snap = build_runtime(&paths)
        .unwrap()
        .with_live_panes(vec![pane.clone()]);
    let children = running_snap
        .rows()
        .find(|row| row.id == "parent")
        .expect("parent row")
        .sub_agents();
    let find_child = |id: &str| children.iter().find(|child| child.id == id).expect("child");
    assert_eq!(find_child("child-ok").status, AgentStatus::Success);
    assert_eq!(
        find_child("child-ok").reported_outcome(),
        Some(SubagentOutcome::Succeeded)
    );
    assert_eq!(find_child("child-fail").status, AgentStatus::Failed);
    assert_eq!(
        find_child("child-fail").reported_outcome(),
        Some(SubagentOutcome::Failed)
    );
    assert_eq!(find_child("child-cancel").status, AgentStatus::Success);
    assert_eq!(
        find_child("child-cancel").reported_outcome(),
        Some(SubagentOutcome::Cancelled)
    );
    assert!(find_child("child-stalled").stalled);
    assert_eq!(find_child("child-stalled").status, AgentStatus::Failed);
    assert_eq!(find_child("child-stalled").reported_outcome(), None);

    start_child("child-inferred", now - Duration::from_secs(20));
    let mut inferred_stop = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("child-inferred")),
        LifecycleSignal::SubagentStopped { errored: false },
    );
    inferred_stop.parent_agent_id = Some(AgentSessionId::from("parent"));
    inferred_stop.pane_id = Some(pane_id.clone());
    inferred_stop.worktree_path = pane.cwd.clone();
    append_obs(
        "SubagentReconciled",
        &inferred_stop,
        now - Duration::from_secs(10),
    );
    let mut parent_end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent")),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    parent_end.pane_id = Some(pane_id);
    parent_end.worktree_path = pane.cwd.clone();
    append_obs("turn_end", &parent_end, now - Duration::from_secs(10));

    let settled_snap = build_runtime(&paths).unwrap().with_live_panes(vec![pane]);
    let settled_children = settled_snap
        .rows()
        .find(|row| row.id == "parent")
        .expect("parent row")
        .sub_agents();
    let inferred = settled_children
        .iter()
        .find(|child| child.id == "child-inferred")
        .expect("inferred child");
    assert_eq!(inferred.status, AgentStatus::Success);
    assert_eq!(inferred.reported_outcome(), None);
}

#[test]
fn session_end_reason_joins_clear_to_successor_and_omits_synthetic_reaps() {
    use std::time::Duration;

    use crate::agents::{
        AgentLifecycleObservation, LifecycleSignal, SanitizedPrompt, SessionEndReason,
        SessionOrigin,
    };
    use crate::store::snapshot::CardDescription;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%7");
    let mut pane = crate::pane::PaneRef::from_id(pane_id.clone());
    pane.command = Some("claude".to_owned());
    pane.cwd = Some(dir.path().to_string_lossy().into_owned());

    let append_obs = |event_name: &str, obs: &AgentLifecycleObservation, at: Timestamp| {
        let mut envelope =
            EventEnvelope::agent_lifecycle(workspace.clone(), "s", "claude", event_name, obs);
        envelope.timestamp = at;
        event_log::append(&paths.events_log, &envelope).unwrap();
    };

    let mut s1_start =
        AgentLifecycleObservation::new(Some("sess-1".into()), LifecycleSignal::Registered);
    s1_start.origin = Some(SessionOrigin::Fresh);
    s1_start.pane_id = Some(pane_id.clone());
    s1_start.worktree_path = pane.cwd.clone();
    append_obs("SessionStart", &s1_start, now - Duration::from_secs(60));

    let mut s1_end = AgentLifecycleObservation::new(Some("sess-1".into()), LifecycleSignal::Ended);
    s1_end.end_reason = Some(SessionEndReason::Cleared);
    s1_end.pane_id = Some(pane_id.clone());
    s1_end.worktree_path = pane.cwd.clone();
    append_obs("SessionEnd", &s1_end, now - Duration::from_secs(50));

    let mut s2_start =
        AgentLifecycleObservation::new(Some("sess-2".into()), LifecycleSignal::Registered);
    s2_start.origin = Some(SessionOrigin::Fresh);
    s2_start.pane_id = Some(pane_id.clone());
    s2_start.worktree_path = pane.cwd.clone();
    append_obs("SessionStart", &s2_start, now - Duration::from_secs(45));

    let snap = build_runtime(&paths)
        .unwrap()
        .with_live_panes(vec![pane.clone()]);
    let row = snap
        .rows()
        .find(|row| row.id == "sess-2")
        .expect("successor row");
    let card = row.as_agent().expect("agent card");
    assert_eq!(
        card.predecessor_end_reason(),
        Some(SessionEndReason::Cleared)
    );
    assert_eq!(
        card.description(now),
        CardDescription::PredecessorEnded("after clear".to_owned())
    );

    let mut s2_prompt = AgentLifecycleObservation::new(
        Some("sess-2".into()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    s2_prompt.prompt = SanitizedPrompt::new(Some("continue work"));
    s2_prompt.pane_id = Some(pane_id.clone());
    s2_prompt.worktree_path = pane.cwd.clone();
    append_obs(
        "UserPromptSubmit",
        &s2_prompt,
        now - Duration::from_secs(40),
    );

    let prompted_snap = build_runtime(&paths)
        .unwrap()
        .with_live_panes(vec![pane.clone()]);
    let prompted_card = prompted_snap
        .rows()
        .find(|row| row.id == "sess-2")
        .expect("prompted successor row")
        .as_agent()
        .expect("agent card");
    assert_eq!(
        prompted_card.description(now),
        CardDescription::Activity("continue work".to_owned())
    );

    let mut reaped_start =
        AgentLifecycleObservation::new(Some("reaped-1".into()), LifecycleSignal::Registered);
    reaped_start.origin = Some(SessionOrigin::Fresh);
    reaped_start.pane_id = Some(crate::ids::PaneId::from_parts(
        crate::ids::MuxName::Tmux,
        "%9",
    ));
    append_obs("SessionStart", &reaped_start, now - Duration::from_secs(15));
    let reaped_end =
        AgentLifecycleObservation::new(Some("reaped-1".into()), LifecycleSignal::Ended);
    append_obs("ReapedDead", &reaped_end, now - Duration::from_secs(10));

    let audit_agents = crate::store::snapshot::catch_up_rollup(&paths)
        .unwrap()
        .agents;
    let reaped_row = audit_agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "reaped-1")
        .expect("reaped row");
    assert_eq!(reaped_row.end_reason, None);
}

fn append_claude_lifecycle(
    paths: &StatePaths,
    workspace: &WorkspaceId,
    pane_id: &crate::ids::PaneId,
    cwd: &str,
    event_name: &str,
    mut obs: crate::agents::AgentLifecycleObservation,
    at: Timestamp,
) {
    obs.pane_id = Some(pane_id.clone());
    obs.worktree_path = Some(cwd.to_owned());
    let mut envelope =
        EventEnvelope::agent_lifecycle(workspace.clone(), "s", "claude", event_name, &obs);
    envelope.timestamp = at;
    event_log::append(&paths.events_log, &envelope).unwrap();
}

#[test]
fn session_end_reason_clear_exit_relaunch_shows_no_predecessor_label() {
    use std::time::Duration;

    use crate::agents::{
        AgentLifecycleObservation, LifecycleSignal, SessionEndReason, SessionOrigin,
    };
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::snapshot::CardDescription;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let cwd = dir.path().to_string_lossy().into_owned();

    let live_pid = std::process::id();
    let old_pid = u32::MAX;
    let mut panes = Vec::new();
    for (raw_pane, prefix, first_owner, relaunch_owner) in [
        (
            "%7",
            "owned",
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                old_pid,
                None,
            )),
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                live_pid,
                None,
            )),
        ),
        ("%8", "pidless", None, None),
    ] {
        let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, raw_pane);
        let mut pane = crate::pane::PaneRef::from_id(pane_id.clone());
        pane.command = Some("claude".to_owned());
        pane.cwd = Some(cwd.clone());
        panes.push(pane);

        let mut s1_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Registered,
        );
        s1_start.origin = Some(SessionOrigin::Fresh);
        s1_start.runtime_owner = first_owner.clone();
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            s1_start,
            now - Duration::from_secs(60),
        );

        let mut s1_end = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Ended,
        );
        s1_end.end_reason = Some(SessionEndReason::Cleared);
        s1_end.runtime_owner = first_owner.clone();
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionEnd",
            s1_end,
            now - Duration::from_secs(50),
        );

        let mut s2_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-2").into()),
            LifecycleSignal::Registered,
        );
        s2_start.origin = Some(SessionOrigin::Fresh);
        s2_start.runtime_owner = first_owner.clone();
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            s2_start,
            now - Duration::from_secs(45),
        );

        let mut s2_end = AgentLifecycleObservation::new(
            Some(format!("{prefix}-2").into()),
            LifecycleSignal::Ended,
        );
        s2_end.end_reason = Some(SessionEndReason::UserExit);
        s2_end.runtime_owner = first_owner;
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionEnd",
            s2_end,
            now - Duration::from_secs(35),
        );

        let mut s3_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-3").into()),
            LifecycleSignal::Registered,
        );
        s3_start.origin = Some(SessionOrigin::Fresh);
        s3_start.runtime_owner = relaunch_owner;
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            s3_start,
            now - Duration::from_secs(20),
        );
    }

    let snap = build_runtime(&paths).unwrap().with_live_panes(panes);
    for id in ["owned-3", "pidless-3"] {
        let card = snap
            .rows()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("missing relaunched row {id}"))
            .as_agent()
            .expect("agent card");
        assert_eq!(card.predecessor_end_reason(), None, "{id}");
        assert_eq!(card.description(now), CardDescription::None, "{id}");
    }
}

#[test]
fn session_end_reason_resume_or_fork_then_clear_shows_after_clear() {
    use std::time::Duration;

    use crate::agents::{
        AgentLifecycleObservation, LifecycleSignal, SessionEndReason, SessionOrigin,
    };
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::snapshot::CardDescription;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let cwd = dir.path().to_string_lossy().into_owned();

    let live_pid = std::process::id();
    let mut panes = Vec::new();
    for (raw_pane, prefix, pred_origin) in [
        ("%7", "resume", None),
        ("%8", "fork", Some(SessionOrigin::Forked)),
    ] {
        let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, raw_pane);
        let mut pane = crate::pane::PaneRef::from_id(pane_id.clone());
        pane.command = Some("claude".to_owned());
        pane.cwd = Some(cwd.clone());
        panes.push(pane);
        let owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "claude", live_pid, None);

        let mut pred_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Registered,
        );
        pred_start.origin = pred_origin;
        pred_start.runtime_owner = Some(owner.clone());
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            pred_start,
            now - Duration::from_secs(60),
        );

        let mut pred_end = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Ended,
        );
        pred_end.end_reason = Some(SessionEndReason::Cleared);
        pred_end.runtime_owner = Some(owner.clone());
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionEnd",
            pred_end,
            now - Duration::from_secs(50),
        );

        let mut succ_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-2").into()),
            LifecycleSignal::Registered,
        );
        succ_start.origin = Some(SessionOrigin::Fresh);
        succ_start.runtime_owner = Some(owner);
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            succ_start,
            now - Duration::from_secs(45),
        );
    }

    let snap = build_runtime(&paths).unwrap().with_live_panes(panes);
    for id in ["resume-2", "fork-2"] {
        let card = snap
            .rows()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("missing successor row {id}"))
            .as_agent()
            .expect("agent card");
        assert_eq!(
            card.predecessor_end_reason(),
            Some(SessionEndReason::Cleared),
            "{id}"
        );
        assert_eq!(
            card.description(now),
            CardDescription::PredecessorEnded("after clear".to_owned()),
            "{id}"
        );
    }
}

#[test]
fn session_end_reason_two_clears_in_a_row_shows_after_clear_on_latest_successor() {
    use std::time::Duration;

    use crate::agents::{
        AgentLifecycleObservation, LifecycleSignal, SessionEndReason, SessionOrigin,
    };
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::snapshot::CardDescription;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let cwd = dir.path().to_string_lossy().into_owned();
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%7");
    let mut pane = crate::pane::PaneRef::from_id(pane_id.clone());
    pane.command = Some("claude".to_owned());
    pane.cwd = Some(cwd.clone());
    let owner = RuntimeOwner::new(RuntimeOwnerKind::Agent, "claude", std::process::id(), None);

    for (id, start_ago, end_ago) in [("clear-1", 60, Some(50)), ("clear-2", 45, Some(35))] {
        let mut start =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Registered);
        start.origin = Some(SessionOrigin::Fresh);
        start.runtime_owner = Some(owner.clone());
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            start,
            now - Duration::from_secs(start_ago),
        );
        if let Some(end_ago) = end_ago {
            let mut end = AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Ended);
            end.end_reason = Some(SessionEndReason::Cleared);
            end.runtime_owner = Some(owner.clone());
            append_claude_lifecycle(
                &paths,
                &workspace,
                &pane_id,
                &cwd,
                "SessionEnd",
                end,
                now - Duration::from_secs(end_ago),
            );
        }
    }

    let mut latest =
        AgentLifecycleObservation::new(Some("clear-3".into()), LifecycleSignal::Registered);
    latest.origin = Some(SessionOrigin::Fresh);
    latest.runtime_owner = Some(owner);
    append_claude_lifecycle(
        &paths,
        &workspace,
        &pane_id,
        &cwd,
        "SessionStart",
        latest,
        now - Duration::from_secs(30),
    );

    let snap = build_runtime(&paths).unwrap().with_live_panes(vec![pane]);
    let card = snap
        .rows()
        .find(|row| row.id == "clear-3")
        .expect("latest successor row")
        .as_agent()
        .expect("agent card");
    assert_eq!(
        card.predecessor_end_reason(),
        Some(SessionEndReason::Cleared)
    );
    assert_eq!(
        card.description(now),
        CardDescription::PredecessorEnded("after clear".to_owned())
    );
}

#[test]
fn session_end_reason_distinct_process_after_clear_shows_no_predecessor_label() {
    use std::time::Duration;

    use crate::agents::{
        AgentLifecycleObservation, LifecycleSignal, SessionEndReason, SessionOrigin,
    };
    use crate::pane::{RuntimeOwner, RuntimeOwnerKind};
    use crate::store::snapshot::CardDescription;

    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = checkpoint_paths(workspace.clone(), dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let now = Timestamp::now();
    let cwd = dir.path().to_string_lossy().into_owned();

    let live_pid = std::process::id();
    let old_pid = u32::MAX;
    let mut panes = Vec::new();
    for (raw_pane, prefix, pred_owner, succ_owner) in [
        (
            "%7",
            "distinct-pid",
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                old_pid,
                None,
            )),
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                live_pid,
                None,
            )),
        ),
        (
            "%8",
            "pred-only-owner",
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                old_pid,
                None,
            )),
            None,
        ),
        (
            "%9",
            "succ-only-owner",
            None,
            Some(RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                "claude",
                live_pid,
                None,
            )),
        ),
    ] {
        let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, raw_pane);
        let mut pane = crate::pane::PaneRef::from_id(pane_id.clone());
        pane.command = Some("claude".to_owned());
        pane.cwd = Some(cwd.clone());
        panes.push(pane);

        let mut pred_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Registered,
        );
        pred_start.origin = Some(SessionOrigin::Fresh);
        pred_start.runtime_owner = pred_owner.clone();
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            pred_start,
            now - Duration::from_secs(60),
        );

        let mut pred_end = AgentLifecycleObservation::new(
            Some(format!("{prefix}-1").into()),
            LifecycleSignal::Ended,
        );
        pred_end.end_reason = Some(SessionEndReason::Cleared);
        pred_end.runtime_owner = pred_owner;
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionEnd",
            pred_end,
            now - Duration::from_secs(50),
        );

        let mut succ_start = AgentLifecycleObservation::new(
            Some(format!("{prefix}-2").into()),
            LifecycleSignal::Registered,
        );
        succ_start.origin = Some(SessionOrigin::Fresh);
        succ_start.runtime_owner = succ_owner;
        append_claude_lifecycle(
            &paths,
            &workspace,
            &pane_id,
            &cwd,
            "SessionStart",
            succ_start,
            now - Duration::from_secs(40),
        );
    }

    let snap = build_runtime(&paths).unwrap().with_live_panes(panes);
    for id in ["distinct-pid-2", "pred-only-owner-2", "succ-only-owner-2"] {
        let card = snap
            .rows()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("missing successor row {id}"))
            .as_agent()
            .expect("agent card");
        assert_eq!(card.predecessor_end_reason(), None, "{id}");
        assert_eq!(card.description(now), CardDescription::None, "{id}");
    }
}
