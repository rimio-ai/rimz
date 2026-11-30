//! Warm-read bound on the consumer enrichment sidecars.
//!
//! Consumer reads fold the current agent keys, never historical sidecar files.
//! Unheld context and activity keys cost one stat per wakeup; hibernated keys
//! retain their checked values between minute checks. With a fixed unheld
//! count, growing the frozen fleet must not increase warm-fetch sidecar IO.
//! The `(mtime, len)` parse caches serve unchanged records without a reparse.
//!
//! Proven structurally, not by wall clock: every sidecar is rewritten in
//! place with *different* content but identical `(mtime, len)`. A warm pass
//! that re-parsed would see the swapped bytes; serving the originals proves
//! zero re-parses across the whole fleet. A moved mtime then proves the gate
//! does not pass vacuously — that one file re-parses and the swap shows.

use std::path::Path;

use jiff::Timestamp;
use rimz::agent_activity;
use rimz::agents::AgentContext;
use rimz::disk::paths::RuntimePaths;
use rimz::ids::WorkspaceId;
use rimz::store::agent_context;

const FLEET: usize = 20;

#[test]
fn warm_fetch_reads_only_agent_keys_despite_orphan_contexts() {
    let harness = crate::common::Harness::new();
    let paths = harness.store.paths();
    let runtime = &harness.runtime_paths;
    let frame = rimz::testkit::fleet::seed_scale_room(
        paths,
        runtime,
        rimz::testkit::fleet::ScaleRoom {
            agents: 200,
            panes: 100,
            ended_sessions: 0,
            orphan_contexts: 3_000,
        },
    )
    .expect("scale room");
    let now: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    for slot in 0..200 {
        let id = format!("sess-{slot}");
        agent_context::write(runtime, "claude", &id, &context_at(now), None, false).unwrap();
        rimz::store::subagent_context::update(
            runtime,
            "claude",
            &id,
            rimz::store::subagent_context::SubagentReporter::StatusLine,
            |_| {
                (
                    serde_json::from_value(serde_json::json!({
                        "description": "child context",
                        "observed_at": now.to_string(),
                    }))
                    .unwrap(),
                    None,
                )
            },
        )
        .unwrap();
    }
    let mut cycle =
        rimz::sidebar_pane::app::IdleCycleFixture::new(paths.clone(), runtime.clone(), frame, 100);
    cycle.run_cycle();
    let before = rimz::testkit::sidecar_read_counts();
    cycle.run_cycle();
    let after = rimz::testkit::sidecar_read_counts();
    assert_eq!(after.2 - before.2, 0, "warm contexts must not reparse");
    assert_eq!(after.1 - before.1, 0, "fetch must not enumerate sidecars");
    assert!(
        after.0 - before.0 <= 400,
        "at most one stat per agent key in each context store, got {}",
        after.0 - before.0,
    );
}

#[test]
fn warm_fetch_sidecar_stats_depend_on_unheld_agents_not_frozen_fleet_size() {
    let mut counts = Vec::new();
    for total in [100, 200] {
        let harness = crate::common::Harness::new();
        let paths = harness.store.paths();
        let runtime = &harness.runtime_paths;
        let frame = rimz::testkit::fleet::seed_scale_room(
            paths,
            runtime,
            rimz::testkit::fleet::ScaleRoom {
                agents: total,
                panes: 100,
                ended_sessions: 0,
                orphan_contexts: 3_000,
            },
        )
        .unwrap();
        let now = Timestamp::now();
        for slot in 0..total {
            let id = format!("agent-{slot}");
            agent_context::write(runtime, "claude", &id, &context_at(now), None, false).unwrap();
            rimz::store::subagent_context::update(
                runtime,
                "claude",
                &id,
                rimz::store::subagent_context::SubagentReporter::StatusLine,
                |_| {
                    (
                        serde_json::from_value(serde_json::json!({
                            "description": "child", "observed_at": now.to_string(),
                        }))
                        .unwrap(),
                        None,
                    )
                },
            )
            .unwrap();
            if slot < total - 20 {
                rimz::store::hibernate::record(
                    paths,
                    rimz::store::hibernate::Entry {
                        kind: rimz::ids::AgentKind::new_unchecked("claude"),
                        agent_id: id.into(),
                        pane_id: rimz::PaneId::from_parts(
                            rimz::MuxName::Zellij,
                            format!("terminal_{}", slot % 100),
                        ),
                        scope: Default::default(),
                        provider_pid: 1,
                        frozen_at: now,
                        anon_at_freeze: 0,
                        step: 0,
                        wake_error: None,
                        reclaimed_bytes: 0,
                        stage: rimz::store::hibernate::Stage::Swap,
                        unloaded_at: None,
                        wrapper_pid: None,
                        wrapper_start: None,
                    },
                )
                .unwrap();
            }
        }
        let mut cycle = rimz::sidebar_pane::app::IdleCycleFixture::new(
            paths.clone(),
            runtime.clone(),
            frame,
            100,
        );
        cycle.run_cycle();
        let before = rimz::testkit::sidecar_read_counts();
        cycle.run_cycle();
        let after = rimz::testkit::sidecar_read_counts();
        assert_eq!(after.1 - before.1, 0, "no directory enumeration");
        assert_eq!(after.2 - before.2, 0, "no warm reparse");
        counts.push(after.0 - before.0);
    }
    assert_eq!(
        counts,
        [40, 40],
        "only the 20 unheld keys in each store are stat'd"
    );
}

fn context_at(now: Timestamp) -> AgentContext {
    serde_json::from_value(serde_json::json!({
        "source": "claude",
        "model_id": "claude-opus-4-8",
        "observed_at": now.to_string(),
    }))
    .expect("minimal context parses — every other field is optional")
}

/// Rewrite `path` in place, swapping `from` → `to` (same byte length), then
/// restore the original mtime so the `(mtime, len)` stat gate cannot tell.
fn swap_in_place(path: &Path, from: &str, to: &str) {
    assert_eq!(
        from.len(),
        to.len(),
        "the swap must preserve the file length"
    );
    let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
    let body = String::from_utf8(std::fs::read(path).unwrap()).unwrap();
    let swapped = body.replace(from, to);
    assert_ne!(body, swapped, "the marker must occur in {path:?}");
    std::fs::write(path, swapped).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(mtime).unwrap();
}

#[test]
fn warm_sidecar_read_is_one_stat_per_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(Path::new("/tmp/perf-enrich"));
    let runtime = RuntimePaths::under(workspace, dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");

    // Seed a fleet: one context sidecar and one activity touch per session.
    let now = Timestamp::now();
    let ids: Vec<String> = (0..FLEET).map(|i| format!("sess-{i:02}")).collect();
    for id in &ids {
        agent_context::write(&runtime, "claude", id, &context_at(now), None, false)
            .expect("write context");
        agent_activity::touch(
            &runtime,
            "claude",
            id,
            agent_activity::ToolRun::Reset,
            false,
            now,
        )
        .expect("touch activity");
    }
    let keys: Vec<(&str, &str)> = ids.iter().map(|id| ("claude", id.as_str())).collect();

    // Cold pass primes this thread's parse caches.
    assert_eq!(agent_context::read_all(&runtime).len(), FLEET);
    assert_eq!(
        agent_activity::read_for_keys(&runtime, keys.iter().copied()).len(),
        FLEET
    );

    // Poison every sidecar under an unchanged stat. (`sess-` → `boom-` keeps
    // the byte length; a re-parse would surface the poisoned ids.)
    for dir in [&runtime.agent_context_dir, &runtime.agent_activity_dir] {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
                swap_in_place(&path, "sess-", "boom-");
            }
        }
    }

    // Warm pass: every record must come from the cache — zero re-parses
    // across the fleet, or a poisoned id leaks through.
    let contexts = agent_context::read_all(&runtime);
    assert_eq!(contexts.len(), FLEET);
    assert!(
        contexts
            .iter()
            .all(|r| r.agent_id.as_str().starts_with("sess-")),
        "an unchanged (mtime, len) sidecar must serve the cached parse"
    );
    let touches = agent_activity::read_for_keys(&runtime, keys.iter().copied());
    assert_eq!(touches.len(), FLEET);
    assert!(
        touches
            .iter()
            .all(|t| t.agent_id.as_str().starts_with("sess-")),
        "an unchanged (mtime, len) touch must serve the cached parse"
    );

    // Not vacuous: move one context sidecar's mtime and the gate re-parses
    // exactly that file — the poison shows.
    let one = std::fs::read_dir(&runtime.agent_context_dir)
        .unwrap()
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .unwrap()
        .path();
    let f = std::fs::OpenOptions::new().write(true).open(&one).unwrap();
    let mtime = std::fs::metadata(&one).unwrap().modified().unwrap();
    f.set_modified(mtime + std::time::Duration::from_secs(3))
        .unwrap();
    drop(f);
    let poisoned = agent_context::read_all(&runtime)
        .into_iter()
        .filter(|r| r.agent_id.as_str().starts_with("boom-"))
        .count();
    assert_eq!(poisoned, 1, "a moved stat re-parses exactly that file");
}
