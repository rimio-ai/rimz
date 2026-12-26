use super::{progress_label, unscheduled_clock};
use rimz::config::TaskEntry;
use rimz::harness::schedule::{arming::Arming, catalog::TaskSource, parse_trigger};

#[test]
fn progress_label_tracks_oldest_in_flight_check() {
    assert_eq!(
        progress_label(&["temp units", "hooks", "lsp"]),
        "checking temp units (+2 more)"
    );
    assert_eq!(
        progress_label(&["hooks", "lsp"]),
        "checking hooks (+1 more)"
    );
    assert_eq!(progress_label(&["lsp"]), "checking lsp");
    assert_eq!(progress_label(&[]), "checking doctor");
}

#[test]
fn refusals_clear_only_for_matching_success_or_later_start() {
    let shortfall = serde_json::json!({
        "root": "/checkout", "server": "rust", "estimate_bytes": 8_000_000_000_u64,
        "available_bytes": 3_000_000_000_u64, "reserve_bytes": 1_000_000_000_u64,
        "holders": [{"root": "/holder", "server": "rust", "rss_bytes": 4_000_000_000_u64}]
    });
    for (event, details, memory) in [
        (
            "refused",
            serde_json::json!({"reason": "server exited"}),
            false,
        ),
        ("refused", shortfall.clone(), true),
        ("queue_timeout", shortfall, true),
    ] {
        let record = rimz::diag::lsp::Record {
            at: jiff::Timestamp::from_millisecond(1000).unwrap(),
            root: "/checkout".into(),
            server: "rust".into(),
            event: event.into(),
            details,
        };
        refusal_clears(&record, memory);
    }
}

/// A probe `Started` bypasses admission, so it clears only a configuration
/// refusal; a running server or a later start clears either kind.
fn refusal_clears(record: &rimz::diag::lsp::Record, memory: bool) {
    use rimz::lsp::broker::probe::{Check, Outcome};
    for (root, server, outcome, expected) in [
        (
            "/checkout",
            "rust",
            Outcome::Started { version: None },
            !memory,
        ),
        (
            "/checkout",
            "rust",
            Outcome::Running {
                state: rimz::lsp::registry::State::Ready,
            },
            true,
        ),
        ("/other", "rust", Outcome::Started { version: None }, false),
        (
            "/checkout",
            "other",
            Outcome::Started { version: None },
            false,
        ),
        (
            "/checkout",
            "rust",
            Outcome::Invalid {
                error: "bad config".into(),
                fix: "repair".into(),
            },
            false,
        ),
    ] {
        assert_eq!(
            super::refusal_recovered(
                record,
                &[Check {
                    root: root.into(),
                    server: server.into(),
                    outcome
                }],
                &[]
            ),
            expected,
            "{} {root} {server}",
            record.event
        );
    }
    for (root, server, started, expected) in [
        ("/checkout", "rust", 1001, true),
        ("/checkout", "rust", 1000, false),
        ("/checkout", "rust", 999, false),
        ("/other", "rust", 1001, false),
        ("/checkout", "other", 1001, false),
    ] {
        let entry = serde_json::from_value(serde_json::json!({
            "root": root, "server": server, "nonce": "nonce", "broker_pid": 1, "broker_start_token": "token",
            "state": "ready", "started_at_ms": started, "estimate_bytes": 0, "settings_hash": "hash", "request_count": 0, "peak_rss_kb": 0, "leases": []
        })).unwrap();
        assert_eq!(
            super::refusal_recovered(record, &[], &[entry]),
            expected,
            "{root} {server} {started}"
        );
    }
    for (state, started, ready, expected) in [
        (
            serde_json::json!({"dormant": {"reason": "memory pressure", "since_ms": 1001}}),
            1001,
            None,
            false,
        ),
        (serde_json::json!("starting"), 1001, None, true),
        (serde_json::json!("ready"), 999, Some(1001), true),
        (serde_json::json!("ready"), 1001, Some(1000), false),
    ] {
        let entry = serde_json::from_value(serde_json::json!({
            "root": "/checkout", "server": "rust", "nonce": "nonce", "broker_pid": 1, "broker_start_token": "token",
            "state": state, "started_at_ms": started, "ready_at_ms": ready, "estimate_bytes": 0, "settings_hash": "hash", "request_count": 0, "peak_rss_kb": 0, "leases": []
        })).unwrap();
        assert_eq!(super::refusal_recovered(record, &[], &[entry]), expected);
    }
}

#[test]
fn only_live_clock_tasks_without_a_scheduler_are_unscheduled() {
    let now = "2026-01-01T00:00:00Z".parse().unwrap();
    for (trigger, enabled, pause_until, room, timer, expected) in [
        ("cron = '* * * * *'", true, None, false, false, true),
        ("cron = '* * * * *'", true, None, true, false, false),
        ("cron = '* * * * *'", true, None, false, true, false),
        ("cron = '* * * * *'", false, None, false, false, false),
        (
            "cron = '* * * * *'",
            true,
            Some("2026-01-02T00:00:00Z"),
            false,
            false,
            false,
        ),
        (
            "cron = '* * * * *'",
            true,
            Some("2025-12-31T00:00:00Z"),
            false,
            false,
            true,
        ),
        ("signal = 'ci.failed'", true, None, false, false, false),
        ("watch = 'true'", true, None, false, false, false),
        ("every = 'invalid'", true, None, false, false, false),
    ] {
        let entry: TaskEntry = toml::from_str(&format!(
            "args = ['true']\ntimeout = '1m'\nroot = '/tmp/project'\n{trigger}"
        ))
        .unwrap();
        let parsed = parse_trigger("morning", &entry);
        let record = Arming {
            enabled,
            at: None,
            pause_until: pause_until.map(|s| s.parse().unwrap()),
            strikes: None,
        };
        assert_eq!(
            unscheduled_clock(&parsed, Some(&record), TaskSource::Config, room, timer, now),
            expected,
            "{trigger}, {record:?}, room={room}, timer={timer}"
        );
    }
}

#[test]
fn collect_lsp_omits_dead_brokers_while_keeping_refusal_recovery_and_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("runtime");
    let home = dir.path().join("home");
    let root = dir.path().join("project");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();

    let pid = std::process::id();
    let token = rimz::proc::process_start_token(pid).unwrap();
    for (server, start_token, started_at_ms) in [
        ("live-server", token.as_str(), 100_u64),
        ("dead-server", "stale-token", 2000_u64),
    ] {
        let row = runtime
            .join("rimz/lsp")
            .join(rimz::lsp::registry::key(&root, server).unwrap());
        std::fs::create_dir_all(&row).unwrap();
        std::fs::write(
            row.join("entry.json"),
            serde_json::to_vec(&serde_json::json!({
                "root": root,
                "server": server,
                "nonce": "nonce",
                "broker_pid": pid,
                "broker_start_token": start_token,
                "state": "ready",
                "started_at_ms": started_at_ms,
                "estimate_bytes": 0,
                "settings_hash": "hash",
                "request_count": 0,
                "peak_rss_kb": 0,
                "leases": []
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let env = std::collections::BTreeMap::from([
        (
            "XDG_RUNTIME_DIR".to_owned(),
            runtime.to_string_lossy().into_owned(),
        ),
        ("RIMZ_HOME".to_owned(), home.to_string_lossy().into_owned()),
    ]);
    let probe = rimz::utils::env::with_frame(env, root.clone(), || {
        let log_dir = rimz::disk::paths::logs_dir();
        std::fs::create_dir_all(&log_dir).unwrap();
        let record = rimz::diag::lsp::Record {
            at: jiff::Timestamp::from_millisecond(1000).unwrap(),
            root: root.clone(),
            server: "dead-server".into(),
            event: "refused".into(),
            details: serde_json::json!({"reason": "server exited"}),
        };
        std::fs::write(
            log_dir.join("lsp.log.jsonl"),
            format!("{}\n", serde_json::to_string(&record).unwrap()),
        )
        .unwrap();
        super::collect_lsp(
            None,
            &super::GlobalFlags {
                mux: None,
                zellij: false,
                tmux: false,
                root: None,
                color: crate::cli::ColorWhen::Auto,
            },
        )
    });
    let super::model::Probe::Ready(lsp) = probe else {
        panic!("expected ready LSP probe");
    };
    let servers: Vec<_> = lsp
        .servers
        .iter()
        .map(|row| row.entry.server.as_str())
        .collect();
    assert_eq!(servers, ["live-server"]);
    assert!(
        lsp.last_refusal.is_none(),
        "dead row that started after refusal still marks refusal recovered"
    );
    assert!(
        !runtime.join("rimz/lsp/admission.lock").exists(),
        "doctor LSP collection must stay read-only"
    );
}
