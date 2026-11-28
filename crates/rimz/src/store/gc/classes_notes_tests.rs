use super::*;
use crate::store::{event::EventEnvelope, notes};
use serde_json::json;
use std::path::PathBuf;

fn expire(run: &Path) {
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    for entry in fs::read_dir(run).unwrap() {
        fs::File::open(entry.unwrap().path())
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    fs::File::open(run).unwrap().set_modified(old).unwrap();
}

/// The last record version the table engine wrote, whose homes GC still collects.
const TABLE_VERSION: u32 = 19;

/// A table-engine run's live home, its record written as that engine wrote it, owning a fresh
/// notes archive.
fn workflow_record(
    paths: &crate::StatePaths,
    home: &Path,
    state: &str,
) -> (serde_json::Value, PathBuf) {
    let id = crate::ids::WorkflowRunId::new();
    let at = jiff::Timestamp::now();
    let relative = notes::allocate(
        paths,
        notes::Kind::Workflow {
            workflow: "test".into(),
            run: id.clone(),
        },
        home,
        at,
    )
    .unwrap();
    let record = json!({
        "version":TABLE_VERSION,"id":id,"workflow":"test","spec_dir":home,
        "project_root":home,"notes":relative,
        "scope":{"kind":"worktree","path":home},"state":state,"node":"build",
        "created_at":at,"entered_at":at,"terminal_at":at,
        "deadline_fired":false,"next_seq":1,"visits":{},
    });
    let live = paths.workflow(&id);
    fs::create_dir_all(&live.work).unwrap();
    fs::write(&live.record, serde_json::to_vec(&record).unwrap()).unwrap();
    (record, relative)
}

fn table_id(record: &serde_json::Value) -> crate::ids::WorkflowRunId {
    serde_json::from_value(record["id"].clone()).unwrap()
}

/// A run of the script engine owning a fresh notes archive, ended with `ending` when given.
fn run_record(
    paths: &crate::StatePaths,
    home: &Path,
    ending: Option<crate::store::workflow_run::Ending>,
) -> (crate::store::workflow_run::Record, PathBuf) {
    let id = crate::ids::WorkflowRunId::new();
    let at = jiff::Timestamp::now();
    let relative = notes::allocate(
        paths,
        notes::Kind::Workflow {
            workflow: "test".into(),
            run: id.clone(),
        },
        home,
        at,
    )
    .unwrap();
    let record = crate::store::workflow_run::Record {
        ended: ending.map(|ending| crate::store::workflow_run::Ended {
            ending,
            at,
            open: Vec::new(),
        }),
        ..crate::store::workflow_run::Record::sample(id.clone(), home)
    };
    let live = paths.workflow_run(&id);
    fs::create_dir_all(&live.home).unwrap();
    fs::write(&live.record, serde_json::to_vec(&record).unwrap()).unwrap();
    (record, relative)
}

fn age(path: &Path) {
    fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
}

#[test]
fn finished_homes_expire_by_record_age_after_their_history_reaches_the_notes() {
    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut actual = Vec::new();
    // Each case: whether the notes archive refuses the copy, and whether the record is aged.
    for (blocked, aged) in [(false, true), (true, true), (false, false)] {
        let (record, relative) = workflow_record(&paths, home.path(), "done");
        let id = table_id(&record);
        let live = paths.workflow(&id);
        if aged {
            age(&live.record);
        }
        let archive = paths.notes_run(Class::AutomationNotes, &relative);
        if blocked {
            fs::create_dir_all(archive.join("history.txt").join("blocker")).unwrap();
        }
        // The table engine's finish wrote the history, then moved the home by one rename, which
        // keeps the record's mtime: the grace runs from the run's last write.
        fs::write(live.history(), b"history").unwrap();
        let finished = paths.finished_workflow(&id);
        fs::create_dir_all(finished.home.parent().unwrap()).unwrap();
        fs::rename(&live.home, &finished.home).unwrap();
        collect_owned(
            &paths,
            &Vec::new().into(),
            &mut Sweep::new(false),
            &mut GcReport::default(),
        )
        .unwrap();
        actual.push((
            paths.finished_workflow(&id).home.exists(),
            fs::read(archive.join("history.txt")).ok(),
        ));
    }
    assert_eq!(
        actual,
        [
            (false, Some(b"history".to_vec())),
            (true, None),
            (true, None),
        ]
    );
}

#[test]
fn live_homes_stay_unless_they_never_got_a_record() {
    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let (current, _) = workflow_record(&paths, home.path(), "done");
    let (stranded, _) = workflow_record(&paths, home.path(), "active");
    let (newer, _) = workflow_record(&paths, home.path(), "active");
    for (record, version) in [(&stranded, 3), (&newer, TABLE_VERSION + 1)] {
        let live = paths.workflow(&table_id(record));
        let mut value = record.clone();
        value["version"] = json!(version);
        fs::write(&live.record, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let recordless = paths.workflow(&crate::ids::WorkflowRunId::new());
    fs::create_dir_all(&recordless.home).unwrap();
    for record in [&current, &stranded, &newer] {
        age(&paths.workflow(&table_id(record)).record);
    }
    age(&recordless.home);
    collect_owned(
        &paths,
        &Vec::new().into(),
        &mut Sweep::new(false),
        &mut GcReport::default(),
    )
    .unwrap();
    assert_eq!(
        [&current, &stranded, &newer]
            .map(|record| paths.workflow(&table_id(record)).home.exists())
            .into_iter()
            .chain([recordless.home.exists()])
            .collect::<Vec<_>>(),
        [true, true, true, false]
    );
}

#[test]
fn notes_stay_held_by_live_and_unreadable_runs_but_not_by_ended_or_gone_ones() {
    use crate::store::workflow_run::Ending;

    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut actual = Vec::new();
    for case in ["live", "unreadable", "ended", "gone"] {
        let ending = (case == "ended").then_some(Ending::Canceled);
        let (record, relative) = run_record(&paths, home.path(), ending);
        let live = paths.workflow_run(&record.id);
        match case {
            "unreadable" => fs::write(&live.record, b"{").unwrap(),
            "gone" => fs::remove_dir_all(&live.home).unwrap(),
            _ => {}
        }
        let run = paths.notes_run(Class::AutomationNotes, &relative);
        expire(&run);
        collect_automation_notes(
            &paths,
            HistoryRetention::Duration(Duration::from_secs(1)),
            &mut Sweep::new(false),
            &mut GcReport::default(),
        )
        .unwrap();
        actual.push(run.exists());
    }
    assert_eq!(actual, [true, true, false, false]);
}

#[test]
fn automation_notes_sweep_reads_workflow_ownership_and_live_launch_records() {
    use crate::store::workflow_run::Ending;

    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let mut actual = Vec::new();
    for ending in [
        None,
        Some(Ending::Done {
            result: serde_json::Value::Null,
        }),
        Some(Ending::Failed {
            reason: "failed".to_owned(),
            step: None,
            failure: None,
        }),
        Some(Ending::Canceled),
    ] {
        let (_, relative) = run_record(&paths, home.path(), ending);
        let run = paths.notes_run(Class::AutomationNotes, &relative);
        expire(&run);
        collect_automation_notes(
            &paths,
            HistoryRetention::Duration(Duration::from_secs(1)),
            &mut Sweep::new(false),
            &mut GcReport::default(),
        )
        .unwrap();
        actual.push(run.exists());
    }
    let at = jiff::Timestamp::now();
    let relative = notes::allocate(
        &paths,
        notes::Kind::Loop {
            task: "review".into(),
        },
        home.path(),
        at,
    )
    .unwrap();
    let run = paths.notes_run(Class::AutomationNotes, &relative);
    expire(&run);
    let mut observation = crate::agents::AgentLifecycleObservation::new(
        Some("loop-agent".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    observation.launch.record = Some(Box::new(
        serde_json::from_value(json!({
            "model":null,"effort":null,"agent":null,"notes":relative,
        }))
        .unwrap(),
    ));
    let event = EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "claude",
        "test",
        &observation,
    );
    crate::store::event_log::append(&paths.events_log, &event).unwrap();
    collect_automation_notes(
        &paths,
        HistoryRetention::Duration(Duration::from_secs(1)),
        &mut Sweep::new(false),
        &mut GcReport::default(),
    )
    .unwrap();
    actual.push(run.exists());
    observation.signal = crate::agents::LifecycleSignal::Ended;
    let event = EventEnvelope::agent_lifecycle(
        paths.workspace_id.clone(),
        "room",
        "claude",
        "test",
        &observation,
    );
    crate::store::event_log::append(&paths.events_log, &event).unwrap();
    collect_automation_notes(
        &paths,
        HistoryRetention::Duration(Duration::from_secs(1)),
        &mut Sweep::new(false),
        &mut GcReport::default(),
    )
    .unwrap();
    actual.push(run.exists());
    assert_eq!(actual, [true, false, false, false, true, false]);
}

#[test]
fn unreadable_rollup_keeps_automation_notes() {
    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let relative = notes::allocate(
        &paths,
        notes::Kind::Loop {
            task: "test".into(),
        },
        home.path(),
        jiff::Timestamp::now(),
    )
    .unwrap();
    let run = paths.notes_run(Class::AutomationNotes, &relative);
    expire(&run);
    fs::create_dir_all(&paths.events_log).unwrap();
    collect_automation_notes(
        &paths,
        HistoryRetention::Duration(Duration::from_secs(1)),
        &mut Sweep::new(false),
        &mut GcReport::default(),
    )
    .unwrap();
    assert!(
        run.exists(),
        "no ownership decision without a readable rollup"
    );
}
