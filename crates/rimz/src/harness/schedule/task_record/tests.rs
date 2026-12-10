use super::*;

fn binding(name: &str) -> Binding {
    Binding {
        scope: Scope::Machine,
        name: name.to_owned(),
    }
}

fn mark(
    scope: crate::harness::schedule::task_record::ScopeKind,
    result: Option<LoopRunResult>,
) -> FireMark {
    FireMark {
        fire: FireId::new(&TaskId::new()),
        at: Timestamp::UNIX_EPOCH,
        booked_by: Vec::new(),
        on: None,
        report: None,
        once: true,
        run: None,
        scope,
        result,
        kind: None,
        target: None,
        manual: false,
        opener: None,
        child: None,
    }
}

#[test]
fn a_missing_record_is_empty_and_an_unreadable_or_newer_one_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    assert_eq!(load_from(&path).unwrap(), TaskRecords::empty());

    std::fs::write(&path, b"not json").unwrap();
    let error = load_from(&path).unwrap_err();
    assert!(matches!(error, TaskRecordErr::Decode { .. }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains(&path.display().to_string()), "{text}");
    assert!(text.contains("move it aside"), "{text}");

    std::fs::write(&path, br#"{"version": 2, "tasks": {"later": "shape"}}"#).unwrap();
    let error = load_from(&path).unwrap_err();
    assert!(
        matches!(error, TaskRecordErr::Newer { version: 2, .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("upgraded"), "{error}");
}

#[test]
fn records_round_trip_and_look_up_by_binding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let (old, live) = (TaskId::new(), TaskId::new());
    let mut records = TaskRecords::empty();
    let mut retired = TaskRecord::new(binding("nightly"));
    retired.retired_at = Some(Timestamp::UNIX_EPOCH);
    records.tasks.insert(old.clone(), retired);
    records
        .tasks
        .insert(live.clone(), TaskRecord::new(binding("nightly")));
    std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();

    let loaded = load_from(&path).unwrap();
    assert_eq!(loaded, records);
    assert_eq!(
        loaded.live("machine::nightly").map(|(id, _)| id),
        Some(&live)
    );
    assert_eq!(
        loaded.named("machine::nightly").map(|(id, _)| id),
        Some(&live)
    );
    assert_eq!(loaded.by_key().len(), 1);

    records.tasks.remove(&live);
    assert!(records.live("machine::nightly").is_none());
    assert_eq!(
        records.named("machine::nightly").map(|(id, _)| id),
        Some(&old),
        "a consumed one-off is still found by name"
    );
}

#[test]
fn a_checkout_is_held_by_a_project_mark_or_its_own_unfailed_one() {
    use crate::harness::schedule::task_record::ScopeKind;
    let mut record = TaskRecord::new(binding("once"));
    let (here, there) = (PathBuf::from("/here"), PathBuf::from("/there"));
    record
        .marks
        .insert(here.clone(), mark(ScopeKind::Worktree, None));
    assert!(record.launched(&here).is_some(), "an open fire holds it");
    assert!(record.launched(&there).is_none());

    record.marks.insert(
        here.clone(),
        mark(ScopeKind::Worktree, Some(LoopRunResult::Failed)),
    );
    assert!(record.launched(&here).is_none(), "a failed fire frees it");
    record.marks.insert(
        here.clone(),
        mark(ScopeKind::Worktree, Some(LoopRunResult::Completed)),
    );
    assert!(record.launched(&here).is_some());

    record
        .marks
        .insert(there.clone(), mark(ScopeKind::Project, None));
    assert_eq!(
        record
            .launched(&PathBuf::from("/elsewhere"))
            .map(|mark| mark.scope),
        Some(ScopeKind::Project)
    );

    let mut uncounted = mark(ScopeKind::Project, None);
    uncounted.once = false;
    record.marks = BTreeMap::from([(there, uncounted)]);
    assert!(
        record.launched(&here).is_none(),
        "a fire that does not count holds nothing"
    );
}

#[test]
fn condition_latches_default_absent_on_old_records_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let id = TaskId::new();
    let legacy = serde_json::json!({
        "version": VERSION,
        "tasks": {
            id.as_str(): {
                "binding": { "scope": "machine", "name": "watch-stage" }
            }
        }
    });
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let loaded = load_from(&path).unwrap();
    let record = loaded.get(&id).expect("legacy record loads");
    assert!(
        record.condition_latches.is_empty(),
        "missing field defaults to empty: {:?}",
        record.condition_latches
    );
    let serialized: serde_json::Value = serde_json::to_value(&loaded).unwrap();
    assert!(
        serialized["tasks"][id.as_str()]
            .as_object()
            .unwrap()
            .get("condition_latches")
            .is_none(),
        "empty latches are omitted on serialize: {serialized}"
    );

    let mut with_latches = loaded;
    let task_latch = ConditionLatch {
        when: "team.stage=Done".to_owned(),
        hold: None,
        run_dir: PathBuf::from("/repo"),
    };
    let worktree_latch = ConditionLatch {
        when: "team.stage=Done".to_owned(),
        hold: Some(std::time::Duration::from_secs(1800)),
        run_dir: PathBuf::from("/repo"),
    };
    let record = with_latches.tasks.get_mut(&id).unwrap();
    record
        .condition_latches
        .insert(checkout_key(None), task_latch.clone());
    record.condition_latches.insert(
        checkout_key(Some(Path::new("/repo-wt/alpha"))),
        worktree_latch.clone(),
    );
    std::fs::write(&path, serde_json::to_vec(&with_latches).unwrap()).unwrap();

    let reloaded = load_from(&path).unwrap();
    assert_eq!(reloaded, with_latches);
    let latches = &reloaded.get(&id).unwrap().condition_latches;
    assert_eq!(latches.get(""), Some(&task_latch));
    assert_eq!(latches.get("/repo-wt/alpha"), Some(&worktree_latch));
}

#[test]
fn checkout_gone_is_true_only_for_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("wt-live");
    std::fs::create_dir(&existing).unwrap();
    assert!(!checkout_gone(&existing));
    assert!(checkout_gone(&dir.path().join("wt-gone")));

    // A path beneath a regular file fails metadata with ENOTDIR (not NotFound), regardless of uid.
    let blocker = dir.path().join("not-a-dir");
    std::fs::write(&blocker, "").unwrap();
    assert!(!checkout_gone(&blocker.join("wt-unreadable")));
}
