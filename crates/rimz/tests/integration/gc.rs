//! Integration coverage for `rimz gc`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use assert_cmd::assert::OutputAssertExt;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
use rimz::wakeup::heartbeat::SidebarHeartbeat;
use rimz::{MuxName, SidebarInstanceId, StatePaths};
use serde_json::json;

use crate::common::Env;
use crate::common::git::git_missing;

#[test]
fn gc_transcript_retention_expires_both_histories_independently_of_older_than() {
    let env = Env::new();
    env.record(&env.project_root);
    let paths = env.state_path_for(&env.project_root);
    let mut old = Vec::new();
    let mut recent = Vec::new();
    for dir in [&paths.transcript_dir, &paths.message_history_dir] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::create_dir(dir.join("empty")).unwrap();
        for (name, age, files) in [
            ("old.jsonl", Duration::from_secs(2 * 86_400), &mut old),
            ("recent.jsonl", Duration::from_secs(3600), &mut recent),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, b"history").unwrap();
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - age)
                .unwrap();
            files.push(path);
        }
    }
    write_machine_config(&env, "[gc]\ntranscript_retention = \"1d\"\n");
    let read = |dry_run| {
        let mut command = env.rimz();
        command.args(["gc", "--json", "--older-than", "365d"]);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let preview = read(true);
    let row = |report: &serde_json::Value| {
        report["rooms"][0]["classes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["class"] == "transcript")
            .cloned()
    };
    assert!(
        row(&preview).is_some_and(|row| row["files_removed"] == 2 && row["bytes_retained"] == 14)
    );
    assert!(old.iter().chain(&recent).all(|path| path.exists()));
    let actual = read(false);
    assert_eq!(row(&actual), row(&preview));
    assert!(old.iter().all(|path| !path.exists()));
    assert!(recent.iter().all(|path| path.exists()));
    assert!(
        !paths.transcript_dir.join("empty").exists()
            && !paths.message_history_dir.join("empty").exists()
    );
    for class in actual["rooms"][0]["classes"].as_array().unwrap() {
        assert_eq!(
            class.get("bytes_retained").is_some(),
            matches!(
                class["class"].as_str(),
                Some("audit" | "transcript" | "team-notes")
            )
        );
    }
}

#[test]
fn team_notes_retention_removes_whole_runs_without_following_links() {
    let env = Env::new();
    env.record(&env.project_root);
    let root = env
        .state_path_for(&env.project_root)
        .root
        .join("team-notes");
    let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
    let date = root.join("20261107");
    for run in ["stale", "fresh", "open", "empty-fresh"] {
        std::fs::create_dir_all(date.join(run).join("nested")).unwrap();
        if run == "empty-fresh" {
            continue;
        }
        for file in ["blackboard.md", "nested/plan-notes.md"] {
            let path = date.join(run).join(file);
            let text = if file == "blackboard.md" {
                if run == "open" {
                    "Stage: Build\n"
                } else {
                    "Stage: Done\n"
                }
            } else {
                "notes"
            };
            std::fs::write(&path, text).unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let manifest = date.join(run).join("run.json");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&json!({
                "version": 2, "kind": "team", "team": "forge",
                "created_at": "2026-11-07T00:00:00Z", "checkout": env.project_root,
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::File::open(manifest)
            .unwrap()
            .set_modified(old)
            .unwrap();
        for dir in [date.join(run).join("nested"), date.join(run)] {
            std::fs::File::open(dir).unwrap().set_modified(old).unwrap();
        }
    }
    std::fs::File::open(date.join("fresh/nested/plan-notes.md"))
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    let outside = env.project_root.join("outside");
    std::fs::write(&outside, b"keep").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("foreign")).unwrap();
    let read = |dry_run| {
        let mut command = env.rimz();
        command.args(["gc", "--json"]);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        report["rooms"][0]["classes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["class"] == "team-notes")
            .expect("team-notes row")
            .clone()
    };
    assert!(read(false)["bytes_retained"].as_u64().unwrap() >= 20);
    assert!(
        date.join("stale/blackboard.md").exists(),
        "forever retains stale runs"
    );
    write_machine_config(&env, "[gc]\nteam_notes_retention = \"1d\"\n");
    let preview = read(true);
    assert!(preview["files_removed"].as_u64().unwrap() >= 2);
    assert!(date.join("stale/blackboard.md").exists());
    let actual = read(false);
    assert_eq!(actual, preview);
    assert!(!date.join("stale").exists());
    assert!(date.join("fresh/blackboard.md").exists());
    assert!(date.join("open/blackboard.md").exists());
    assert!(date.join("empty-fresh").exists());
    assert_eq!(std::fs::read(outside).unwrap(), b"keep");
}

fn stale_room_files(env: &Env, root: &Path) -> [std::path::PathBuf; 3] {
    env.record(root);
    let state = env.state_path_for(root);
    let runtime = rimz::RuntimePaths::for_state_under(&state, &env.runtime_root);
    runtime.ensure_dirs().unwrap();
    let stale_unit = state.temp_unit_dir(Some("gone"));
    std::fs::create_dir_all(state.out_reader_dir(None)).unwrap();
    std::fs::create_dir_all(&stale_unit).unwrap();
    let files = [
        runtime.heartbeat_dir.join("stale.json"),
        state.out_reader_dir(None).join("wait-old.output"),
        stale_unit.join("note"),
    ];
    let stale = SystemTime::now() - Duration::from_secs(15 * 86_400);
    for file in &files {
        std::fs::write(file, b"stale").unwrap();
        std::fs::File::open(file)
            .unwrap()
            .set_modified(stale)
            .unwrap();
    }
    std::fs::File::open(&stale_unit)
        .unwrap()
        .set_modified(stale)
        .unwrap();
    files
}

#[test]
fn gc_defaults_to_room_and_all_sweeps_both_rooms() {
    let env = Env::new();
    let other = env.home_root.join("other");
    let a = stale_room_files(&env, &env.project_root);
    let b = stale_room_files(&env, &other);
    let output = env.rimz().args(["gc", "--json"]).assert().success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["scope"], "room");
    assert_eq!(report["rooms"].as_array().unwrap().len(), 1);
    assert_eq!(
        report["rooms"][0]["name"],
        env.state_path_for(&env.project_root).dir_name.as_str()
    );
    assert_eq!(report["workspaces"]["skipped"], "room_scope");
    assert_eq!(report["runtime"]["roots_scanned"], 1);
    assert!(a.iter().all(|file| !file.exists()));
    assert!(b.iter().all(|file| file.exists()));
    let a = stale_room_files(&env, &env.project_root);
    let output = env
        .rimz()
        .args(["gc", "--all", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["scope"], "machine");
    let mut names: Vec<_> = report["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|room| room["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    let mut expected = vec![
        env.state_path_for(&env.project_root).dir_name.to_string(),
        env.state_path_for(&other).dir_name.to_string(),
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert!(a.iter().chain(&b).all(|file| !file.exists()));
}

#[test]
fn gc_follows_room_pin_with_explicit_root_override() {
    let env = Env::new();
    env.record(&env.project_root);
    let other = env.home_root.join("other");
    env.record(&other);
    for explicit in [false, true] {
        let mut cmd = env.rimz();
        cmd.current_dir(&env.home_root)
            .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
            .env("RIMZ_PROJECT_ROOT", &env.project_root)
            .args(["gc", "--dry-run", "--json"]);
        if explicit {
            cmd.arg("--root").arg(&other);
        }
        let output = cmd.assert().success();
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(report["rooms"].as_array().unwrap().len(), 1);
        let root = if explicit { &other } else { &env.project_root };
        assert_eq!(
            report["rooms"][0]["name"],
            env.state_path_for(root).dir_name.as_str()
        );
    }
}

#[test]
fn gc_does_not_create_an_abandoned_state_scaffold() {
    let env = Env::new();
    env.rimz().args(["gc", "--json"]).assert().success();
    assert!(!env.state_path_for(&env.project_root).root.exists());
    assert_eq!(
        std::fs::read_dir(env.rimz_home().join("ws"))
            .map(|entries| entries.count())
            .unwrap_or(0),
        0
    );
}

#[test]
fn gc_unattended_elects_one_machine_sweep_and_attributes_own_room() {
    let env = Env::new();
    let other = env.home_root.join("other");
    stale_room_files(&env, &env.project_root);
    stale_room_files(&env, &other);
    let dead = env.home_root.join("dead");
    env.record(&dead);
    let dead_state = env.state_path_for(&dead);
    std::fs::remove_dir_all(&dead).unwrap();
    let machine_stamp = env.rimz_home().join("cache/auto-gc.json");
    let mut first_stamp = Vec::new();
    for (root, scope) in [(&env.project_root, "machine"), (&other, "room")] {
        stale_room_files(&env, root);
        let output = env
            .rimz()
            .args(["gc", "--unattended", "--json", "--root"])
            .arg(root)
            .assert()
            .success();
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(report["scope"], scope);
        assert!(!dead_state.root.exists());
        assert!(
            report["rooms"]
                .as_array()
                .unwrap()
                .iter()
                .all(|room| room["name"] != dead_state.dir_name.as_str())
        );
        let state = env.state_path_for(root);
        assert!(state.auto_gc_stamp.exists());
        let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
        let record = records.iter().find(|record| matches!(&record.assist, rimz::harness::assist_log::Assist::AutoGc { workspace_id, .. } if workspace_id == &state.workspace_id)).unwrap();
        let assist = serde_json::to_value(&record.assist).unwrap();
        assert_eq!(assist["scope"], scope);
        assert_eq!(assist["workspaces_pruned"], usize::from(scope == "machine"));
        let own = report["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|room| room["name"] == state.dir_name.as_str())
            .unwrap();
        let expected: serde_json::Map<String, serde_json::Value> = own["classes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|class| {
                (
                    class["class"].as_str().unwrap().to_owned(),
                    class["bytes_removed"].clone(),
                )
            })
            .collect();
        assert_eq!(assist["class_bytes"], serde_json::Value::Object(expected));
        let stamp = std::fs::read(&machine_stamp).unwrap();
        if scope == "machine" {
            first_stamp = stamp;
        } else {
            assert_eq!(stamp, first_stamp);
        }
    }
}

#[test]
fn gc_preserves_quiet_loop_and_message_wake_lanes() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().unwrap();
    let lanes = [
        rt.lane_path("loop-fire.json"),
        rt.lane_path("message-wake.json"),
    ];
    for lane in &lanes {
        std::fs::write(lane, b"{}").unwrap();
        std::fs::File::open(lane)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(30 * 86_400))
            .unwrap();
    }
    env.rimz().args(["gc", "--json"]).assert().success();
    for lane in lanes {
        assert!(lane.exists(), "quiet lane lost: {}", lane.display());
    }
}

#[test]
fn sidebar_snapshot_does_not_create_an_abandoned_state_scaffold() {
    let env = Env::new();

    let output = env
        .rimz()
        .args([
            "sidebar",
            "snapshot",
            "--workspace-id",
            env.workspace_id.as_str(),
            "--no-produce",
            "--json",
        ])
        .output()
        .expect("spawn sidebar snapshot");
    assert!(
        output.status.success(),
        "snapshot failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("snapshot json");
    assert_eq!(snapshot["agents"], json!([]));

    let workspace_state = env.state_path_for(&env.project_root).root;
    assert!(
        !workspace_state.exists(),
        "read-only snapshot should not create a state scaffold"
    );
}

#[test]
fn gc_expires_stale_live_entries_including_unknown_heartbeat_names() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");

    let heartbeat = SidebarHeartbeat::new(
        env.workspace_id.clone(),
        SidebarInstanceId::new(),
        MuxName::Tmux,
        "rimz-test",
        rt.sock_dir.join("event.old.sock"),
        None,
    );
    let heartbeat_path = rt.heartbeat_dir.join("sidebar.old.json");
    rimz::disk::atomic::write_temp_then_rename(&heartbeat_path, &heartbeat)
        .expect("write heartbeat");
    let unknown_file = rt.heartbeat_dir.join("unknown.opus-policy.json");
    std::fs::write(&unknown_file, br#"{"legacy":true}"#).expect("write unknown file");
    let old = SystemTime::now() - Duration::from_secs(7200);
    std::fs::File::open(&heartbeat_path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    std::fs::File::open(&unknown_file)
        .unwrap()
        .set_modified(old)
        .unwrap();

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("reclaimed"))
        .stdout(contains("heartbeat"));

    assert!(
        !heartbeat_path.exists(),
        "stale heartbeat should be removed"
    );
    assert!(!unknown_file.exists(), "all stale live-class files expire");
}

#[test]
fn gc_removes_stale_sidebar_read_marks() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");

    let read_marks_path = rt
        .read_marks_dir
        .join(format!("sidebar.{}.json", SidebarInstanceId::new()));
    std::fs::write(&read_marks_path, br#"{"marks":{"row-a":1000}}"#).expect("write read marks");
    let old = SystemTime::now() - Duration::from_secs(7200);
    std::fs::File::open(&read_marks_path)
        .unwrap()
        .set_modified(old)
        .unwrap();

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("reclaimed"))
        .stdout(contains("sidecar"));

    assert!(
        !read_marks_path.exists(),
        "stale read marks should be removed"
    );
}

#[test]
fn gc_prunes_dead_root_workspace() {
    let env = Env::new();
    let gone_root = env.project_root.join("gone-project");
    env.record(&gone_root);
    let gone_paths = env.state_path_for(&gone_root);
    let tmp_file = gone_paths
        .ensure_temp_unit(None)
        .expect("tmp dir")
        .join("agent-work");
    std::fs::write(&tmp_file, b"tmp").expect("write tmp");
    std::fs::remove_dir_all(&gone_root).expect("remove gone root");

    // `gc --all` is the global garbage collector: it reaps provably-dead workspaces
    // alongside runtime liveness hints.
    env.rimz()
        .args(["gc", "--all", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("reclaimed"));

    assert!(
        !gone_paths.root.exists(),
        "gc should reap the workspace whose project root is gone"
    );
    assert!(!tmp_file.exists(), "dead workspace tmp is reclaimed");
}

#[test]
fn gc_all_dry_run_previews_a_pruned_room_only_as_a_workspace() {
    let env = Env::new();
    let gone_root = env.home_root.join("gone-project");
    stale_room_files(&env, &gone_root);
    let paths = env.state_path_for(&gone_root);
    let gone = paths.dir_name.to_string();
    let agent = paths.empty_agent_dir("otter");
    std::fs::create_dir_all(&agent).unwrap();
    let file = agent.join("file");
    std::fs::write(&file, b"agent output").unwrap();
    std::fs::File::open(&agent)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
    std::fs::remove_dir_all(&gone_root).unwrap();
    let run = |dry_run: bool| {
        let mut cmd = env.rimz();
        cmd.args(["gc", "--all", "--json"]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let output = cmd.assert().success();
        serde_json::from_slice::<serde_json::Value>(&output.get_output().stdout).unwrap()
    };
    let preview = run(true);
    assert_eq!(preview["workspaces"]["empty_dirs"][0]["dir_name"], gone);
    assert_eq!(preview["workspaces"]["empty_dirs"][0]["files_removed"], 1);
    assert_eq!(preview["workspaces"]["empty_dirs"][0]["agent_dirs_kept"], 0);
    assert!(file.exists());
    assert_eq!(
        preview["workspaces"]["removed"][0]["project_root"],
        json!(gone_root)
    );
    let named = |report: &serde_json::Value| {
        report["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|room| room["name"] == gone.as_str())
    };
    assert!(!named(&preview), "{preview}");
    let applied = run(false);
    assert!(!paths.empty_room_dir().exists());
    assert_eq!(
        preview["workspaces"]["empty_dirs"],
        applied["workspaces"]["empty_dirs"]
    );
    assert!(!named(&applied), "{applied}");
    assert_eq!(preview["reclaimed_bytes"], applied["reclaimed_bytes"]);
}

#[test]
fn gc_prunes_wait_outputs_despite_another_projects_invalid_config() {
    let env = Env::new();
    let other = env.home_root.join("other-project");
    env.record(&other);
    std::fs::create_dir_all(other.join(".rimz")).unwrap();
    std::fs::write(
        other.join(".rimz/config.toml"),
        "[tasks.bad]\nwatch = \"true\"\n",
    )
    .unwrap();
    let paths = env.state_path_for(&other);
    std::fs::create_dir_all(paths.out_reader_dir(Some("armer"))).unwrap();
    let log = paths
        .out_reader_dir(Some("armer"))
        .join("wait-retired.output");
    std::fs::write(&log, "old command output").unwrap();
    std::fs::File::open(&log)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(15 * 24 * 3600))
        .unwrap();

    let damaged = env.home_root.join("damaged-project");
    env.record(&damaged);
    let damaged_paths = env.state_path_for(&damaged);
    damaged_paths.ensure_dirs().unwrap();
    std::fs::write(&damaged_paths.out_dir, "not a directory").unwrap();

    let gone = env.home_root.join("gone-project");
    env.record(&gone);
    let gone_paths = env.state_path_for(&gone);
    std::fs::remove_dir_all(gone).unwrap();
    env.rimz()
        .args(["gc", "--all"])
        .assert()
        .success()
        .stdout(contains("1 wait log pruned"));
    assert!(
        !log.exists(),
        "retired log is pruned without loading project config"
    );
    assert!(
        damaged_paths.out_dir.is_file(),
        "unreadable wait area is kept"
    );
    assert!(
        !gone_paths.root.exists(),
        "later workspace sweep still runs"
    );

    assert!(
        !log.parent().unwrap().exists(),
        "the emptied reader dir goes"
    );
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "another retired log").unwrap();
    std::fs::File::open(&log)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(15 * 24 * 3600))
        .unwrap();
    let output = env
        .rimz()
        .args(["gc", "--all", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["wait_logs_pruned"], 1);
    assert!(!log.exists());
}

#[test]
fn gc_reaps_scaffold_but_keeps_unreadable_history() {
    let env = Env::new();
    let workspaces = env.rimz_home().join("ws");
    std::fs::create_dir_all(&workspaces).expect("mkdir workspaces");

    // An abandoned `rimz start` scaffold: the classed dirs `ensure_dirs`
    // creates plus the lock dir, all empty, and no workspace.json.
    let paths =
        StatePaths::for_project_root_under(&env.home_root.join("scaffold"), &env.rimz_home())
            .expect("scaffold paths");
    paths.ensure_dirs().expect("mkdir scaffold dirs");
    let lock_dir = paths.workspace_lock.parent().expect("lock dir");
    std::fs::create_dir_all(lock_dir).expect("mkdir scaffold lock dir");
    let scaffold = paths.root;

    // An unreadable record that still holds history: kept and reported.
    let history = workspaces.join("history-abcd");
    let events_log = StatePaths::history_paths(&history).events_log;
    std::fs::create_dir_all(events_log.parent().expect("log dir")).expect("mkdir history");
    std::fs::write(history.join("workspace.json"), b"{ not json").expect("garbled record");
    std::fs::write(&events_log, b"{}\n").expect("history");

    let debris = workspaces.join("checkpoint-only-abcd");
    let legacy = debris.join("cache/snapshots");
    std::fs::create_dir_all(&legacy).expect("mkdir legacy checkpoint");
    std::fs::write(debris.join("workspace.json"), b"{ not json").expect("garbled debris record");
    std::fs::write(legacy.join("latest.json"), b"{}").expect("legacy checkpoint debris");

    env.rimz()
        .args(["gc", "--all", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("reclaimed"))
        .stdout(contains("abandoned setup, never used"))
        .stdout(contains("kept with unreadable record"));

    assert!(!scaffold.exists(), "abandoned scaffold should be reaped");
    assert!(
        history.exists(),
        "unreadable record with history should be kept"
    );
    assert!(
        !debris.exists(),
        "a legacy latest view without a log or archive is not history"
    );
}

#[test]
fn gc_reaps_dead_loop_delivery_schedule() {
    let env = Env::new();
    for signal in [LifecycleSignal::Registered, LifecycleSignal::Ended] {
        let observation = AgentLifecycleObservation::new(Some("sess-ended".into()), signal);
        env.store()
            .append_event(&rimz::EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                "rimz-test",
                "claude",
                "test",
                &observation,
            ))
            .unwrap();
    }
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    let config_path = config_dir.join("loop.toml");
    std::fs::write(
        &config_path,
        format!(
            "[tasks.dead]\n\
             wait = {{ kind = \"claude\", session = \"sess-dead\", handle = \"@claude\" }}\n\
             prompt = \"wake up\"\n\
             root = \"{}\"\n\
             cron = \"0 * * * *\"\n\
             [tasks.ended]\n\
             wait = {{ kind = \"claude\", session = \"sess-ended\", handle = \"@claude\" }}\n\
             prompt = \"wake up\"\n\
             root = \"{}\"\n\
             cron = \"0 * * * *\"\n",
            env.project_root.display(),
            env.project_root.display()
        ),
    )
    .expect("write agents config");

    env.rimz()
        .args(["gc", "--all", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("loop schedules"))
        .stdout(contains("2 dead reaped"));

    let config = std::fs::read_to_string(config_path).expect("read agents config");
    assert!(
        !config.contains("[tasks.dead]"),
        "dead schedule should be removed"
    );
    assert!(
        !config.contains("[tasks.ended]"),
        "ended schedule should be removed"
    );
    assert!(
        env.store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == "sess-ended" && agent.ended_at.is_some())
    );
}

#[test]
fn gc_reaps_instance_rows_without_an_action_and_keeps_user_rows() {
    let env = Env::new();
    env.record(&env.project_root);
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-live", "feature-live");
    let root = env.project_root.display().to_string();
    let team_row = |channel: &str| {
        let dir = env.home_root.join("worktrees").join(channel);
        json!({
            "team": format!("forge#{channel}"),
            "root": root,
            "dir": dir,
            "signal": "ci.failed",
            "match": { "path": dir },
        })
    };
    let mut live = team_row("live");
    live["wait"] = json!({ "kind": "claude", "session": "sess-live", "handle": "@coder" });
    let instances = json!({
        "team-forge-a-coder-ci-failed": team_row("a"),
        "team-forge-b-coder-ci-failed": team_row("b"),
        "legacy-wake": {
            "prompt": "wake up",
            "root": root,
            "cron": "0 * * * *",
        },
        "team-forge-live-coder-ci-failed": live,
    });
    let instances_path = env
        .state_path_for(&env.project_root)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().expect("instances dir")).expect("mkdir state");
    std::fs::write(&instances_path, instances.to_string()).expect("write instances");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    let config_path = config_dir.join("loop.toml");
    std::fs::write(
        &config_path,
        format!(
            "[tasks.actionless]\nprompt = \"fix me\"\nroot = \"{root}\"\ncron = \"0 * * * *\"\n"
        ),
    )
    .expect("write loop config");

    let reaped = |env: &Env| {
        let output = env.rimz().args(["gc", "--json"]).output().expect("gc");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("gc json");
        report["schedules_reaped"].clone()
    };
    assert_eq!(reaped(&env), json!(3));

    let kept: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&instances_path).expect("read instances"))
            .expect("instances json");
    let names = kept
        .as_object()
        .expect("instance map")
        .keys()
        .collect::<Vec<_>>();
    assert_eq!(names, ["team-forge-live-coder-ci-failed"], "{kept}");
    assert_eq!(
        kept["team-forge-live-coder-ci-failed"]["wait"]["session"],
        "sess-live"
    );
    let config = std::fs::read_to_string(&config_path).expect("read loop config");
    assert!(config.contains("[tasks.actionless]"), "{config}");

    let list = env
        .rimz()
        .args(["loop", "list", "--color", "never"])
        .output()
        .expect("loop list");
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(
        list.lines()
            .any(|line| line.starts_with("✗ invalid") && line.contains("actionless")),
        "{list}"
    );
    assert!(
        !list.contains("legacy-wake") && !list.contains("forge-a"),
        "{list}"
    );

    assert_eq!(reaped(&env), json!(0));
}

#[test]
fn gc_sweeps_orphan_temps_and_probe_markers() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");
    let state = env.state_path_for(&env.project_root);
    let state_shared = env.rimz_home().join("cache").join("providers");
    std::fs::create_dir_all(&state_shared).expect("mkdir state shared");

    let nonce = "00000000000000000000000000000000";
    let old_state_shared = state_shared.join(format!("spending.json.tmp.1.{nonce}"));
    let old_state_rollup = state
        .cache_dir
        .join("snapshots")
        .join(format!("rollup.json.tmp.1.{nonce}"));
    std::fs::create_dir_all(old_state_rollup.parent().unwrap()).expect("mkdir legacy snapshots");
    let old_runtime_shared = rt
        .shared_root
        .join(format!("rate_limits.json.tmp.1.{nonce}"));
    let fresh_temp = state_shared.join(format!("fresh.json.tmp.1.{nonce}"));
    for path in [
        &old_state_shared,
        &old_state_rollup,
        &old_runtime_shared,
        &fresh_temp,
    ] {
        std::fs::write(path, b"temp").expect("write temp");
    }

    let old_session_marker = rt
        .shared_root
        .join(format!("session-context-probe.{nonce}"));
    let recent_session_marker = rt
        .shared_root
        .join("session-context-probe.11111111111111111111111111111111");
    let spending_lock = rt.shared_root.join("spending.lock");
    for path in [&old_session_marker, &recent_session_marker] {
        std::fs::write(path, b"probe").expect("write probe marker");
    }
    std::fs::write(&spending_lock, b"lock").expect("write lock");

    let old = SystemTime::now() - Duration::from_secs(7200);
    for path in [
        &old_state_shared,
        &old_state_rollup,
        &old_runtime_shared,
        &old_session_marker,
        &spending_lock,
    ] {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let recently_dead = SystemTime::now() - Duration::from_secs(301);
    std::fs::File::open(&recent_session_marker)
        .unwrap()
        .set_modified(recently_dead)
        .unwrap();

    env.rimz()
        .args(["gc", "--all", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("reclaimed"))
        .stdout(contains("temp"))
        .stdout(contains("probe"));

    assert!(!old_state_shared.exists());
    assert!(!old_state_rollup.exists());
    assert!(!old_runtime_shared.exists());
    assert!(!old_session_marker.exists());
    assert!(recent_session_marker.exists());
    assert!(fresh_temp.exists());
    assert!(spending_lock.exists());
}

#[test]
fn gc_json_emits_report() {
    let env = Env::new();

    let assert = env.rimz().args(["gc", "--json"]).assert().success();
    let value: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("gc json");

    assert_eq!(value["dry_run"], false);
    assert_eq!(value["wait_logs_pruned"], 0);
    assert_eq!(value["older_than_secs"], 7 * 86_400, "default cutoff is 7d");
    assert!(
        value.get("reclaimed_bytes").is_some(),
        "json includes reclaimed_bytes: {value}"
    );
}

#[test]
fn gc_preserves_owned_state_when_the_rollup_needs_repair() {
    let env = Env::new();
    env.record(&env.project_root);
    register_running_agent(&env, "needs-repair", "main");
    let store = env.store();
    let paths = store.paths();
    let owned = paths.agents_dir.join("unresolved/scratch");
    std::fs::create_dir_all(&owned).unwrap();
    std::fs::write(owned.join("note"), "retain until ownership can be read").unwrap();
    std::fs::File::open(owned.parent().unwrap())
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
    let mut bytes = std::fs::read(&paths.events_log).unwrap();
    let first_newline = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    bytes[..first_newline].fill(0);
    std::fs::write(&paths.events_log, &bytes).unwrap();
    for cache in [
        &paths.latest_snapshot().unwrap(),
        &paths.rollup_cache().unwrap(),
    ] {
        let _ = std::fs::remove_file(cache);
    }

    env.rimz().args(["gc", "--json"]).assert().success();
    assert!(
        owned.join("note").exists(),
        "unreadable ownership never means unowned"
    );
    assert!(
        std::fs::metadata(&paths.events_log).unwrap().len() < bytes.len() as u64,
        "gc still repairs the current log"
    );
}

#[test]
fn gc_older_than_takes_day_spans_and_the_configured_default() {
    let env = Env::new();
    let older_than_secs = |args: &[&str]| {
        let assert = env.rimz().args(args).assert().success();
        let value: serde_json::Value =
            serde_json::from_slice(&assert.get_output().stdout).expect("gc json");
        value["older_than_secs"].clone()
    };

    assert_eq!(
        older_than_secs(&["gc", "--older-than", "3d", "--json"]),
        3 * 86_400
    );
    env.rimz()
        .args(["gc", "--older-than", "0d"])
        .assert()
        .failure()
        .stderr(contains("must be greater than zero"));

    write_machine_config(&env, "[gc]\nolder_than = \"8h\"\n");
    assert_eq!(older_than_secs(&["gc", "--json"]), 8 * 3_600);
}

#[test]
fn gc_unattended_records_removed_worktree_paths() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/followup");
    env.rimz().args(["gc", "--unattended"]).assert().success();
    assert!(!path.exists());
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    assert_eq!(records.len(), 1);
    let record = serde_json::to_value(&records[0]).unwrap();
    assert_eq!(record["worktree_paths"], serde_json::json!([path]));
    assert_eq!(record["worktrees_removed"], 1);
}

#[test]
fn gc_unattended_records_the_assist_and_stamp_unless_auto_is_off() {
    let env = Env::new();
    let state = env.state_path_for(&env.project_root);
    let assists = env.rimz_home().join("logs/assists.log.jsonl");
    let unattended = || {
        env.rimz()
            .args(["gc", "--unattended", "--root"])
            .arg(&env.project_root)
            .assert()
            .success();
    };

    write_machine_config(&env, "[gc]\nauto = false\n");
    env.record(&env.project_root);
    unattended();
    assert!(
        !state.auto_gc_stamp.exists(),
        "auto = false skips the sweep"
    );
    assert!(!assists.exists(), "auto = false records nothing");

    write_machine_config(&env, "[gc]\nauto = false\nolder_than = \"2w\"\n");
    unattended();
    assert!(
        !state.auto_gc_stamp.exists(),
        "a config that fails to parse keeps the opt-out"
    );

    write_machine_config(&env, "[gc]\nolder_than = \"3d\"\n");
    unattended();
    let stamp: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state.auto_gc_stamp).expect("stamp written"))
            .expect("stamp json");
    assert!(
        stamp["swept_at"].is_string(),
        "unattended sweep stamps the workspace: {stamp}"
    );
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    assert_eq!(records.len(), 1, "one assist per sweep: {records:?}");
    match &records[0].assist {
        rimz::harness::assist_log::Assist::AutoGc {
            workspace_id,
            older_than_secs,
            error,
            ..
        } => {
            assert_eq!(workspace_id, &state.workspace_id);
            assert_eq!(*older_than_secs, 3 * 86_400);
            assert_eq!(error, &None);
        }
        other => panic!("expected an auto_gc assist, got {other:?}"),
    }
}

#[test]
fn gc_tmp_grace_is_independent_of_runtime_and_owned_retention() {
    let env = Env::new();
    write_machine_config(&env, "[gc]\ntmp_grace = \"1h\"\n");
    for machine in [false, true] {
        let files = stale_room_files(&env, &env.project_root);
        let state = env.state_path_for(&env.project_root);
        let unit = state.temp_unit_dir(Some("gone"));
        let old = SystemTime::now() - Duration::from_secs(2 * 3_600);
        for path in [&files[2], &unit] {
            std::fs::File::open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let owned = state.agents_dir.join("orphan");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::File::open(&owned)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400))
            .unwrap();
        for dry_run in [true, false] {
            let mut command = env.rimz();
            command.args(["gc", "--json", "--older-than", "30d"]);
            if machine {
                command.arg("--all");
            }
            if dry_run {
                command.arg("--dry-run");
            }
            let output = command.assert().success();
            let report: serde_json::Value =
                serde_json::from_slice(&output.get_output().stdout).unwrap();
            let tmp = report["rooms"][0]["classes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|class| class["class"] == "tmp")
                .unwrap();
            assert_eq!(tmp["files_removed"], 1, "tmp uses its configured grace");
            assert_eq!(unit.exists(), dry_run);
            assert!(files[0].exists(), "runtime still uses --older-than");
            assert!(owned.exists(), "owned still uses its seven-day grace");
        }
    }
}

#[test]
fn gc_tmp_floor_evicts_machine_wide_oldest_first_and_keeps_live_units() {
    let env = Env::new();
    let other = env.home_root.join("other");
    env.record(&env.project_root);
    env.record(&other);
    let paths = env.state_path_for(&env.project_root);
    let other_paths = env.state_path_for(&other);
    let now = jiff::Timestamp::now();
    for (name, hours, live) in [
        ("recent", 2, false),
        ("oldest", 5, false),
        ("live", 8, true),
    ] {
        let mut observation =
            AgentLifecycleObservation::new(Some(name.into()), LifecycleSignal::Ended);
        observation.agent_name = Some(name.into());
        if live {
            observation.runtime_owner = Some(rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                name,
            ));
        }
        let mut event = rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionEnd",
            &observation,
        );
        event.timestamp = now - jiff::SignedDuration::from_hours(hours);
        env.store().append_event(&event).unwrap();
        std::fs::create_dir_all(paths.temp_unit_dir(Some(name))).unwrap();
    }
    let orphan = other_paths.temp_unit_dir(Some("orphan"));
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::File::open(&orphan)
        .unwrap()
        .set_modified(
            std::time::SystemTime::try_from(now - jiff::SignedDuration::from_hours(3)).unwrap(),
        )
        .unwrap();
    let unnamed = paths.temp_unit_dir(None);
    std::fs::create_dir_all(&unnamed).unwrap();

    let mut outcomes = Vec::new();
    let mut outputs = Vec::new();
    for (config, reason) in [
        (
            "[gc]\nauto = false\n",
            "pressure eviction is paused by gc.auto = false; rimz gc --all removes temp units past gc.tmp_grace; rimz config set gc.auto true resumes pressure eviction.",
        ),
        (
            "[gc]\ntmp_floor_min = \"broken\"\n",
            "gc.tmp_floor_min size `broken` is not an integer: cannot parse integer from empty string; use B/KB/KiB/MB/MiB/GB/GiB",
        ),
    ] {
        write_machine_config(&env, config);
        for json in [false, true] {
            let mut command = env.rimz();
            command.args(["gc", "--tmp-floor"]);
            command.env("RIMZ_TEST_DISK_SPACE", "1,100");
            if json {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            outcomes.push((
                output.status.success(),
                output.stdout.is_empty(),
                stderr.contains(reason),
                !stderr.contains("--tmp-floor"),
            ));
            outputs.push(output);
            assert!(paths.temp_unit_dir(Some("oldest")).exists());
            assert!(!env.rimz_home().join("logs/assists.log.jsonl").exists());
        }
    }
    assert_eq!(
        outcomes,
        [
            (true, true, true, true),
            (true, true, true, true),
            (false, true, true, true),
            (false, true, true, true),
        ],
        "{outputs:?}"
    );
    write_machine_config(
        &env,
        "[gc]\ntmp_floor_percent = 10\ntmp_floor_min = \"1GiB\"\n",
    );
    let output = env
        .rimz()
        .args(["gc", "--tmp-floor", "--json"])
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["floor_bytes"], 1_073_741_824_u64);
    assert!(!paths.temp_unit_dir(Some("oldest")).exists());
    assert!(!paths.temp_unit_dir(Some("recent")).exists());
    assert!(!orphan.exists());
    assert!(paths.temp_unit_dir(Some("live")).exists());
    assert!(unnamed.exists());
    let records = rimz::harness::assist_log::recent(&env.rimz_home().join("logs"), None);
    let handles: Vec<_> = records
        .iter()
        .map(|record| match &record.assist {
            rimz::harness::assist_log::Assist::TmpEvict { handle, error, .. } => {
                assert!(error.is_none());
                handle.as_str()
            }
            other => panic!("unexpected assist {other:?}"),
        })
        .collect();
    assert_eq!(handles, ["oldest", "orphan", "recent"]);
}

#[test]
fn gc_tmp_floor_reports_a_busy_pressure_lock_without_eviction() {
    let env = Env::new();
    env.record(&env.project_root);
    let unit = env
        .state_path_for(&env.project_root)
        .temp_unit_dir(Some("orphan"));
    std::fs::create_dir_all(&unit).unwrap();
    let lock = env.runtime_paths().shared_root.join("tmp-floor.lock");
    let _guard = rimz::disk::lock::WorkspaceLock::try_acquire(&lock)
        .unwrap()
        .expect("hold machine pressure lock");
    let mut outcomes = Vec::new();
    for json in [false, true] {
        let mut command = env.rimz();
        command.args(["gc", "--tmp-floor"]);
        command.env("RIMZ_TEST_DISK_SPACE", "1,100");
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        outcomes.push((
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        ));
        assert!(unit.exists());
        assert!(!env.rimz_home().join("logs/assists.log.jsonl").exists());
    }
    assert_eq!(
        outcomes,
        vec![
            (
                true,
                String::new(),
                "another free-space pass is already running\n".to_owned(),
            );
            2
        ]
    );
}

#[test]
fn gc_tmp_floor_continues_when_the_assist_log_is_unwritable() {
    let env = Env::new();
    write_machine_config(&env, "[gc]\ntmp_floor_min = \"1GiB\"\n");
    env.record(&env.project_root);
    let paths = env.state_path_for(&env.project_root);
    for handle in ["first", "second"] {
        std::fs::create_dir_all(paths.temp_unit_dir(Some(handle))).unwrap();
    }
    std::fs::create_dir_all(env.rimz_home().join("logs/assists.log.jsonl")).unwrap();
    env.rimz()
        .args(["gc", "--tmp-floor"])
        .env("RIMZ_TEST_DISK_SPACE", "1,100")
        .assert()
        .success()
        .stderr(contains("tmp eviction assist append failed"));
    for handle in ["first", "second"] {
        assert!(
            !paths.temp_unit_dir(Some(handle)).exists(),
            "failed logging must not halt eviction"
        );
    }
}

#[test]
fn gc_removes_the_ledger_a_shared_account_left_behind() {
    let env = Env::new();
    let rt = env.runtime_paths();
    rt.ensure_dirs().expect("runtime dirs");
    std::fs::create_dir_all(&rt.persistent_shared_root).expect("mkdir providers cache");
    write_machine_config(
        &env,
        "[accounts.claude.work]\nhome = \"/srv/gc-test-work\"\n",
    );
    let orphan = rt
        .persistent_shared_root
        .join("budget.account.claude@work.json");
    let pool = rt
        .persistent_shared_root
        .join("budget.account.claude@default.json");
    for path in [&orphan, &pool] {
        std::fs::write(path, b"{}").expect("write ledger");
    }
    let gc_json = |args: &[&str]| {
        let assert = env.rimz().args(args).assert().success();
        serde_json::from_slice::<serde_json::Value>(&assert.get_output().stdout).expect("gc json")
    };

    let preview = gc_json(&["gc", "--dry-run", "--json"]);
    assert_eq!(preview["budget_ledgers_removed"], 1, "{preview}");
    assert!(orphan.exists(), "a dry run keeps the ledger");

    let swept = gc_json(&["gc", "--json"]);
    assert_eq!(swept["budget_ledgers_removed"], 1, "{swept}");
    assert!(!orphan.exists(), "the shared account's own ledger is gone");
    assert!(pool.exists(), "the pool's ledger stays");
}

fn write_machine_config(env: &Env, text: &str) {
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    std::fs::write(config_dir.join("config.toml"), text).expect("write config");
}

#[test]
fn gc_keeps_spawn_and_live_loop_schedules() {
    let env = Env::new();
    env.install_agent_hooks("claude");
    register_running_agent(&env, "sess-live", "feature-live");
    let config_dir = env.rimz_home();
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    let config_path = config_dir.join("loop.toml");
    std::fs::write(
        &config_path,
        format!(
            "[tasks.spawn]\n\
             args = [\"true\"]\n\
             timeout = \"1m\"\n\
             root = \"{}\"\n\
             every = \"1h\"\n\
             \n\
             [tasks.live]\n\
             wait = {{ kind = \"claude\", session = \"sess-live\", handle = \"@claude\" }}\n\
             prompt = \"live wait\"\n\
             root = \"{}\"\n\
             every = \"1h\"\n",
            env.project_root.display(),
            env.project_root.display()
        ),
    )
    .expect("write agents config");

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success();

    let config = std::fs::read_to_string(config_path).expect("read agents config");
    assert!(
        config.contains("[tasks.spawn]"),
        "spawn schedule should be kept: {config}"
    );
    assert!(
        config.contains("[tasks.live]"),
        "live delivery schedule should be kept: {config}"
    );
}

#[test]
fn gc_keeps_loop_root_until_task_is_removed() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/followup");
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!(
            "[tasks.nightly]\nargs = ['true']\ntimeout = '1m'\nroot = '{}'\ncron = '0 * * * *'\n",
            worktree.display()
        ),
    )
    .unwrap();
    let project_config = env.project_root.join(".rimz/config.toml");
    for name in ["good", "bad", "removed"] {
        env.rimz()
            .args([
                "loop",
                "add",
                "--project",
                name,
                "--cron",
                "0 * * * *",
                "--",
                "true",
            ])
            .assert()
            .success();
    }
    std::fs::write(
        &project_config,
        "[tasks.good]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n\n\
         [tasks.bad]\nargs = ['true']\ntimeout = '1m'\n",
    )
    .unwrap();
    env.rimz().args(["trust", "grant"]).assert().success();
    let failures =
        rimz::config::effective::project_task_failures(&env.project_root, &env.rimz_home());
    assert!(failures.load_error.is_none());
    assert!(failures.refused_rows.contains_key("bad"));
    assert!(!failures.refused_rows.contains_key("good"));
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("loop task nightly"));
    assert!(worktree.exists());
    let records: rimz::harness::schedule::task_record::TaskRecords =
        serde_json::from_slice(&std::fs::read(env.rimz_home().join("loops/tasks.json")).unwrap())
            .unwrap();
    assert!(
        records
            .named_in(&env.project_root, "good")
            .is_some_and(|(_, record)| record.is_live()),
        "loaded project task record stays live across gc"
    );
    assert!(
        records
            .named_in(&env.project_root, "bad")
            .is_some_and(|(_, record)| record.is_live()),
        "refused project task record stays live across gc"
    );
    assert!(
        records.named_in(&env.project_root, "removed").is_none(),
        "removed project task record is pruned by gc"
    );
    env.rimz().args(["gc", "--unattended"]).assert().success();
    assert!(
        worktree.exists(),
        "unattended gc also keeps the booked tree"
    );
    env.rimz()
        .args(["loop", "remove", "nightly", "--root"])
        .arg(&worktree)
        .assert()
        .success();
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("removed: followup"));
    assert!(!worktree.exists());
}

#[test]
fn gc_fanout_does_not_pin_its_arming_directory() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/followup");
    std::fs::write(env.rimz_home().join("loop.toml"), format!("[tasks.fanout]\nargs = ['true']\ntimeout = '1m'\nroot = '{}'\ndir = '{}'\ncron = '0 * * * *'\neach-worktree = true\n", env.project_root.display(), worktree.display())).unwrap();
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("removed: followup"));
    assert!(!worktree.exists());
}

#[test]
fn gc_skips_worktrees_when_another_rooms_workflow_runs_cannot_be_listed() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let tree = env.home_root.join("project-worktrees/followup");
    let other = env.home_root.join("other");
    env.record(&other);
    let state = env.state_path_for(&other);
    let dry_run_skip = || {
        let output = env
            .rimz()
            .args(["gc", "--dry-run", "--json"])
            .assert()
            .success();
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        report["worktrees"]["skipped"].clone()
    };
    assert_ne!(dry_run_skip(), "workflow_runs_unavailable");
    // A run record this RimZ cannot read might hold the tree, so it stops the sweep.
    let paths = state.workflow_run(&rimz::ids::WorkflowRunId::new());
    std::fs::create_dir_all(&paths.home).unwrap();
    std::fs::write(&paths.record, "broken JSON").unwrap();
    assert_eq!(dry_run_skip(), "workflow_runs_unavailable");
    assert!(tree.exists());
    // So does a runs directory that cannot be listed: a file fails the listing for any uid.
    let runs = state.workflow_runs_dir();
    std::fs::remove_dir_all(&runs).unwrap();
    std::fs::write(&runs, "").unwrap();
    let output = env.rimz().args(["gc", "--json"]).assert().success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["worktrees"]["skipped"], "workflow_runs_unavailable");
    assert!(tree.exists());
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("workflow runs unavailable").and(contains(runs.display().to_string())));
    env.rimz()
        .args(["worktree", "sweep", "--dry-run"])
        .assert()
        .failure()
        .stderr(
            contains("reading protection facts before sweeping worktrees")
                .and(contains(runs.display().to_string())),
        );
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&tree)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(tree.exists());
    env.rimz()
        .args(["worktree", "remove", "followup"])
        .assert()
        .success();
    assert!(!tree.exists());
}

#[test]
fn gc_skips_worktrees_when_another_rooms_instances_are_broken() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/followup");
    let other = env.home_root.join("other");
    env.record(&other);
    let file = env
        .state_path_for(&other)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "broken json").unwrap();
    let output = env.rimz().args(["gc", "--json"]).assert().success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["worktrees"]["skipped"], "loop_tasks_unavailable");
    assert!(worktree.exists());
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("loop tasks"))
        .stdout(contains(file.display().to_string()));
}

#[test]
fn gc_keeps_workspace_task_records_when_project_tasks_are_not_a_table() {
    let env = Env::new();
    env.record(&env.project_root);
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    let valid = "[tasks.nightly]\ncron = \"* * * * *\"\nargs = [\"true\"]\ntimeout = \"1m\"\n";
    std::fs::write(&project_config, valid).unwrap();
    env.rimz()
        .args(["loop", "enable", "nightly"])
        .assert()
        .success();
    std::fs::write(&project_config, "tasks = 'not-a-table'\n").unwrap();
    let other = env.home_root.join("other");
    env.record(&other);
    let instances = env
        .state_path_for(&other)
        .root
        .join("records/loop-instances.json");
    std::fs::create_dir_all(instances.parent().unwrap()).unwrap();
    std::fs::write(&instances, "broken json").unwrap();

    env.rimz().arg("gc").assert().success();

    std::fs::write(&project_config, valid).unwrap();
    env.rimz()
        .args(["trust", "grant", "task:nightly"])
        .assert()
        .success();
    let output = env
        .rimz()
        .args(["loop", "list", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let task = report["rooms"][0]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "nightly")
        .expect("nightly task present after restore");
    assert_eq!(task["state"], "waits_for_room", "{task}");
}

#[test]
fn gc_skips_worktrees_when_machine_loop_file_is_unreadable() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/followup");
    let file = env.rimz_home().join("loop.toml");
    std::fs::create_dir(&file).unwrap();
    env.rimz()
        .arg("gc")
        .assert()
        .success()
        .stdout(contains("loop tasks"))
        .stdout(contains(file.display().to_string()));
    assert!(worktree.exists());
    let output = env
        .rimz()
        .args(["gc", "--unattended", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["worktrees"]["skipped"], "loop_tasks_unavailable");
    assert!(worktree.exists());
}

#[test]
fn gc_keeps_worktree_with_live_agent() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees").join("demo");
    register_running_agent_at(&env, "sess-worktree-live", "demo", &worktree, &[]);

    let assert = env
        .rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);

    assert!(worktree.exists(), "live agent should keep the worktree");
    assert!(
        stdout.contains("1 kept — 1 in use"),
        "gc should report why the worktree was kept: {stdout}"
    );
    assert!(
        stdout.contains("kept: demo — in use"),
        "gc should name the kept worktree and its reason: {stdout}"
    );
    assert!(
        !stdout.contains("removed: demo"),
        "gc should not remove a live worktree: {stdout}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn gc_dry_run_previews_worktree_after_agent_dies() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees").join("demo");
    register_running_agent_at(
        &env,
        "sess-worktree-dead",
        "demo",
        &worktree,
        &[("RIMZ_AGENT_PID", &u32::MAX.to_string())],
    );

    env.rimz()
        .args(["gc", "--older-than", "1h", "--dry-run"])
        .assert()
        .success()
        .stdout(contains("would remove: demo"))
        .stdout(contains("dry run"));

    assert!(worktree.exists(), "dry-run should keep the worktree");

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("removed: demo"));

    assert!(!worktree.exists(), "real gc should sweep the worktree");
}

#[cfg(target_os = "linux")]
#[test]
fn gc_sweeps_worktree_after_agent_dies() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees").join("demo");
    register_running_agent_at(
        &env,
        "sess-worktree-dead",
        "demo",
        &worktree,
        &[("RIMZ_AGENT_PID", &u32::MAX.to_string())],
    );
    let message_id = queue_channel_message(&env, "demo", "old work");

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    assert!(!worktree.exists(), "dead agent should release the worktree");
    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.archived"
                && event.params_value()["message_id"] == message_id.as_str()
        })
        .expect("archived message");
    assert_eq!(archived.params_value()["reason"], "worktree removed");
    let store = env.store();
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    assert!(audit.agents.iter().any(|agent| {
        agent.agent_id.as_str() == "sess-worktree-dead" && agent.ended_at.is_some()
    }));
    let runtime = store
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .expect("runtime projection");
    assert!(
        runtime
            .agents
            .iter()
            .all(|agent| agent.agent_id.as_str() != "sess-worktree-dead")
    );
}

#[cfg(target_os = "linux")]
fn queue_channel_message(env: &Env, channel: &str, text: &str) -> rimz::MessageId {
    use rimz::ids::AgentSessionId;
    use rimz::store::message::{DeliveryGate, MessageRecord};

    let session_id = AgentSessionId::from(format!("sess-{channel}-message"));
    let mut observation =
        AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
    observation.worktree_branch = Some(channel.to_owned());
    let event = rimz::EventEnvelope::agent_lifecycle(
        env.workspace_id.clone(),
        "rimz-test",
        "claude",
        "SessionStart",
        &observation,
    );
    env.store().append_event(&event).expect("append agent");
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == session_id)
        .expect("agent");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        text.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed(channel)));
    let message_id = message.message_id.clone();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue message");
    message_id
}

fn register_running_agent(env: &Env, session_id: &str, branch: &str) {
    register_running_agent_at(env, session_id, branch, &env.project_root, &[]);
}

fn register_running_agent_at(
    env: &Env,
    session_id: &str,
    branch: &str,
    cwd: &Path,
    pane_env: &[(&str, &str)],
) {
    let cwd = cwd.display().to_string();
    run_hook(
        env,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "worktree_branch": branch,
            "cwd": cwd.clone(),
        }),
        pane_env,
    );
    run_hook(
        env,
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": "work",
            "worktree_branch": branch,
            "cwd": cwd,
        }),
        pane_env,
    );
}

fn run_hook(env: &Env, payload: serde_json::Value, pane_env: &[(&str, &str)]) {
    let payload = serde_json::to_string(&payload).expect("payload");
    let output = env.run_installed_hook_in_pane("claude", &payload, pane_env);
    assert!(
        output.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(path: &Path) {
    git(path, &["init", "-b", "main"]);
    git(path, &["config", "user.email", "rimz@example.com"]);
    git(path, &["config", "user.name", "RimZ Test"]);
    commit_file(path, "README.md", "fixture\n", "initial");
}

fn commit_file(repo: &Path, name: &str, contents: &str, message: &str) {
    std::fs::write(repo.join(name), contents).expect("write committed file");
    git(repo, &["add", name]);
    git(repo, &["commit", "-m", message]);
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {} failed\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
