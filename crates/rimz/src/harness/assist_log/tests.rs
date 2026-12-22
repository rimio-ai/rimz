use super::*;

fn ts(second: i64) -> Timestamp {
    Timestamp::from_second(second).expect("timestamp")
}

fn redeem(at: i64, request_id: impl Into<String>) -> AssistRecord {
    AssistRecord {
        at: ts(at),
        assist: Assist::AutoRedeem {
            kind: "codex".to_owned(),
            login: Some("work".parse().expect("login name")),
            reason: RedeemReason::ExpiryRescue,
            request_id: request_id.into(),
            credits: 2,
            soonest_expiry: Some(ts(30)),
            natural_reset: Some(ts(40)),
            outcome: Some("reset".to_owned()),
            windows_reset: true,
            window_resets: vec![AssistWindowReset {
                duration_mins: Some(300),
                resets_at: Some(ts(50)),
            }],
            error: None,
        },
    }
}

fn resumed(at: i64) -> AssistRecord {
    AssistRecord {
        at: ts(at),
        assist: Assist::AutoContinue {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: AgentSessionId::from("session-1"),
            label: Some("@coder".to_owned()),
            park: "rate_limit_window_reset".to_owned(),
            parked_since: Some(ts(10)),
            delivered: true,
            message_id: "msg_1".to_owned(),
        },
    }
}

fn compacted(at: i64) -> AssistRecord {
    AssistRecord {
        at: ts(at),
        assist: Assist::AutoCompact {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: AgentSessionId::from("session-1"),
            label: Some("@coder".to_owned()),
            threshold: crate::store::message::AutoCompact::Percent(70),
            occupied_tokens: Some(210_000),
            message_id: "msg_2".to_owned(),
        },
    }
}

fn restored(at: i64) -> AssistRecord {
    AssistRecord {
        at: ts(at),
        assist: Assist::AutoResume {
            workspace_id: crate::ids::WorkspaceId::parse("ws_0123456789abcdef01234567")
                .expect("workspace"),
            session_name: "rimz-test".to_owned(),
            cause: Some(crate::store::event::SessionDeathCause::Crash),
            recovered: 2,
            labels: vec!["@coder".to_owned(), "@reviewer".to_owned()],
        },
    }
}

fn idle_compacted(at: i64) -> AssistRecord {
    AssistRecord {
        at: ts(at),
        assist: Assist::IdleCompact {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("session-2"),
            label: Some("@planner".to_owned()),
            idle_secs: 3_540,
            idle_after_secs: None,
            occupied_tokens: 180_000,
            message_id: "msg_3".to_owned(),
            delivered: true,
            error: None,
        },
    }
}

#[test]
fn empty_dir_grants_round_trip_with_and_without_a_profile() {
    for profile in [Some("researcher"), None] {
        let mut json = serde_json::json!({
            "at": "2026-06-02T12:00:00Z", "assist": "empty_dir_grant",
            "kind": "claude", "login": "claude@work", "key": "/empty",
            "path": "/claude/.claude.json"
        });
        if let Some(profile) = profile {
            json["profile"] = profile.into();
        }
        let record = serde_json::from_value::<AssistRecord>(json.clone());
        assert!(record.is_ok(), "empty-dir grant must decode: {record:?}");
        assert_eq!(serde_json::to_value(record.unwrap()).unwrap(), json);
    }
}

#[test]
fn soft_compaction_attempts_round_trip_with_delivery_evidence() {
    for delivered in [true, false] {
        let mut wire = serde_json::json!({
            "at": ts(20), "assist": "soft_compact", "kind": "claude",
            "agent_id": "session-1", "threshold": crate::store::message::AutoCompact::Tokens(100_000),
            "message_id": "msg_1", "delivered": delivered,
        });
        if delivered {
            wire["label"] = serde_json::json!("@worker");
            wire["occupied_tokens"] = serde_json::json!(120_000);
        } else {
            wire["error"] = serde_json::json!("agent is waiting on input");
        }
        let decoded = serde_json::from_value::<AssistRecord>(wire.clone());
        assert!(
            decoded.is_ok(),
            "soft-compaction attempts are durable assists: {decoded:?}"
        );
        assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), wire);
    }
}

#[test]
fn stall_interrupt_attempts_round_trip_every_outcome() {
    for (outcome, error) in [
        (StallInterruptOutcome::StopConfirmed, None),
        (StallInterruptOutcome::StopNotConfirmed, None),
        (
            StallInterruptOutcome::StoppedNotTyped {
                reason: "claim expired; sender gone".to_owned(),
            },
            None,
        ),
        (
            StallInterruptOutcome::NotSent {
                reason: "someone is using the receiver's pane".to_owned(),
            },
            Some("pane typing hold".to_owned()),
        ),
    ] {
        let record = AssistRecord {
            at: ts(42),
            assist: Assist::StallInterrupt {
                kind: AgentKind::new_unchecked("antigravity"),
                agent_id: AgentSessionId::from("sess-stalled"),
                label: Some("@bold-pillar".to_owned()),
                silent_secs: 920,
                message_id: "msg_stall_1".to_owned(),
                outcome,
                error,
            },
        };
        let json = serde_json::to_value(&record).expect("serialize");
        assert_eq!(json["assist"], "stall_interrupt");
        assert_eq!(json["silent_secs"], 920);
        assert_eq!(
            serde_json::from_value::<AssistRecord>(json).expect("deserialize"),
            record
        );
    }
}

#[test]
fn auto_approve_attempts_round_trip_every_outcome() {
    let ask_id = crate::ids::AskId::parse("ask_0123456789abcdef").expect("ask id");
    for outcome in [
        AutoApproveOutcome::Confirmed,
        AutoApproveOutcome::Unconfirmed,
        AutoApproveOutcome::Failed {
            reason: "pane write failed".to_owned(),
        },
    ] {
        let record = AssistRecord {
            at: ts(43),
            assist: Assist::AutoApprove {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: AgentSessionId::from("sess-aa"),
                label: Some("@claude".to_owned()),
                ask_id: ask_id.clone(),
                waited_secs: 62,
                outcome,
            },
        };
        let json = serde_json::to_value(&record).expect("serialize");
        assert_eq!(json["assist"], "auto_approve");
        assert_eq!(json["waited_secs"], 62);
        assert!(json.get("error").is_none());
        assert_eq!(
            serde_json::from_value::<AssistRecord>(json).expect("deserialize"),
            record
        );
    }
}

#[test]
fn flip_compaction_round_trips_known_and_missing_attempt_evidence() {
    for delivered in [true, false] {
        let record = AssistRecord {
            at: ts(20),
            assist: Assist::FlipCompact {
                kind: AgentKind::new_unchecked("codex"),
                agent_id: AgentSessionId::from("session-1"),
                role: "coder".to_owned(),
                threshold: 180_000,
                from: delivered.then(|| "Implement".to_owned()),
                to: "Review".to_owned(),
                occupied_tokens: delivered.then_some(204_000),
                message_id: delivered.then(|| "msg_4".to_owned()),
                delivered,
                error: (!delivered).then(|| "no bound pane".to_owned()),
            },
        };
        let json = serde_json::to_value(&record).expect("serialize");
        assert_eq!(json["assist"], "flip_compact");
        assert_eq!(json["role"], "coder");
        assert_eq!(json["threshold"], 180_000);
        assert_eq!(
            serde_json::from_value::<AssistRecord>(json).expect("deserialize"),
            record
        );
    }
}

#[test]
fn variants_round_trip_through_the_wire_shape() {
    let rebuilt = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "spend_rebuild",
        "days": ["2026-05-10"], "files": 2,
        "rebuilt": [
            {
                "login": "claude@default", "day": "2026-05-10",
                "before_usd": 2.0, "after_usd": 5.0
            },
            {"login": "codex@default", "day": "2026-05-10", "after_usd": 1.0}
        ],
        "kept": [{"login": "claude@default", "day": "2026-05-09"}]
    });
    let decoded = serde_json::from_value::<AssistRecord>(rebuilt.clone());
    assert!(
        decoded.is_ok(),
        "spend rebuild is an accountable assist: {decoded:?}"
    );
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), rebuilt);
    let forwarded = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "port_forward",
        "host": "dev-box", "remote": 3000, "local": 3001
    });
    let decoded = serde_json::from_value::<AssistRecord>(forwarded.clone());
    assert!(decoded.is_ok(), "port forwarding is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), forwarded);
    for opened in [
        serde_json::json!({
            "at": "2026-06-02T12:00:00Z", "assist": "link_open",
            "host": "dev-box", "scheme": "https", "url_host": "github.com"
        }),
        serde_json::json!({
            "at": "2026-06-02T12:00:00Z", "assist": "link_open",
            "host": "dev-box", "scheme": "https", "url_host": "github.com",
            "error": "xdg-open is not installed"
        }),
    ] {
        let decoded = serde_json::from_value::<AssistRecord>(opened.clone());
        assert!(decoded.is_ok(), "a relayed open is an assist: {decoded:?}");
        assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), opened);
    }
    let molted = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "molt",
        "kind": "claude", "agent_id": "session-1", "label": "@fox",
        "successor_kind": "codex", "successor_id": "launch_new", "successor_label": "@otter",
        "generation": 3
    });
    let decoded = serde_json::from_value::<AssistRecord>(molted.clone());
    assert!(decoded.is_ok(), "molt is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), molted);
    let hibernated = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "hibernate",
        "kind": "claude", "agent_id": "session-1", "label": "@coder",
        "idle_secs": 600, "hibernated": true, "reclaimed_bytes": 200
    });
    let decoded = serde_json::from_value::<AssistRecord>(hibernated.clone());
    assert!(decoded.is_ok(), "hibernation is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), hibernated);
    let stalled = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "stall_notice",
        "kind": "codex", "agent_id": "session-1", "label": "@still-silver",
        "parent": "@planner", "silent_secs": 1920, "message_id": "msg_1",
        "delivered": false
    });
    let decoded = serde_json::from_value::<AssistRecord>(stalled.clone());
    assert!(decoded.is_ok(), "stall notice is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), stalled);
    let fallback = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "tier_fallback",
        "kind": "codex", "agent_id": "session-1", "profile": "worker",
        "tier": "senior", "model": "gpt-6-astra",
        "skipped": [{"model": "opus", "reason": "daily_cap", "spend_usd": 10, "cap_usd": 5}]
    });
    let decoded = serde_json::from_value::<AssistRecord>(fallback.clone());
    assert!(decoded.is_ok(), "tier fallback is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), fallback);
    let mut unbuildable = fallback.clone();
    unbuildable["skipped"] = serde_json::json!([]);
    unbuildable["unbuildable"] = serde_json::json!([
        {"model": "opus", "error": "drop the user-only skill"}
    ]);
    let decoded: AssistRecord = serde_json::from_value(unbuildable.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), unbuildable);
    #[derive(Deserialize)]
    struct OldFallback {
        model: String,
        skipped: Vec<crate::agents::TierSkip>,
    }
    let old: OldFallback = serde_json::from_value(unbuildable).unwrap();
    assert_eq!(old.model, "gpt-6-astra");
    assert!(old.skipped.is_empty());
    for record in [
        AssistRecord {
            at: ts(20),
            assist: Assist::ModelAlias {
                kind: AgentKind::new_unchecked("codex"),
                login: "codex@default".parse().unwrap(),
                alias: "sol".into(),
                from: "gpt-6-sol".into(),
                to: "gpt-6.1-sol".into(),
            },
        },
        redeem(20, "request-1"),
        resumed(20),
        compacted(20),
        idle_compacted(20),
        AssistRecord {
            at: ts(20),
            assist: Assist::CacheKeepalive {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "session-1".into(),
                label: Some("@coder".into()),
                idle_secs: 3540,
                waits: 2,
                horizon_secs: Some(7200),
                message_id: "msg_1".into(),
                delivered: true,
                error: None,
                capped: true,
                forced: true,
            },
        },
        restored(20),
        AssistRecord {
            at: ts(20),
            assist: Assist::ResidentLaunch {
                task: "sweep".into(),
                checkout: "/repo-worktrees/auth".into(),
                condition: None,
                stopped: vec!["@coder#auth".into()],
                handles: vec!["@sweep".into()],
            },
        },
        AssistRecord {
            at: ts(20),
            assist: Assist::IdleStop {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "session-1".into(),
                label: "@coder".into(),
                idle_secs: 200,
                idle_after_secs: 180,
                requested_by: Some("@lead".into()),
                stopped: false,
                error: Some("agent coder has no bound pane".into()),
            },
        },
        AssistRecord {
            at: ts(20),
            assist: Assist::LaunchRetry {
                kind: AgentKind::new_unchecked("codex"),
                label: "@otter".into(),
                run_id: Some(
                    crate::ids::RunId::parse("run_0123456789abcdef0123456789abcdef")
                        .expect("run id"),
                ),
                attempt: 2,
                exit_code: None,
                startup_ms: 17_250,
                relaunched: false,
                error: Some("No such file or directory".into()),
            },
        },
    ] {
        let json = serde_json::to_string(&record).expect("serialize");
        let decoded: AssistRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, record);
    }
    let retried = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "launch_retry", "kind": "codex",
        "label": "@otter", "run_id": "run_0123456789abcdef0123456789abcdef",
        "exit_code": 1, "startup_ms": 17250, "relaunched": true
    });
    let decoded = serde_json::from_value::<AssistRecord>(retried).expect("pre-cap line");
    assert!(
        matches!(
            decoded.assist,
            Assist::LaunchRetry {
                run_id: Some(_),
                attempt: 1,
                relaunched: true,
                ..
            }
        ),
        "{decoded:?}"
    );
    let uncapped = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "cache_keepalive", "kind": "claude",
        "agent_id": "session-1", "idle_secs": 3540, "waits": 1, "message_id": "msg_1",
        "delivered": true
    });
    let decoded = serde_json::from_value::<AssistRecord>(uncapped.clone()).expect("pre-cap line");
    assert!(
        matches!(decoded.assist, Assist::CacheKeepalive { capped: false, .. }),
        "{decoded:?}"
    );
    assert_eq!(serde_json::to_value(decoded).unwrap(), uncapped);
    let rootless = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "launch_retry", "kind": "codex",
        "label": "@otter", "attempt": 3, "exit_code": 1, "startup_ms": 900,
        "relaunched": true
    });
    let decoded: AssistRecord = serde_json::from_value(rootless.clone()).expect("no run");
    assert_eq!(serde_json::to_value(decoded).unwrap(), rootless);
    let stopped = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "idle_stop", "kind": "claude",
        "agent_id": "session-1", "label": "@coder", "idle_secs": 200,
        "idle_after_secs": 180, "stopped": true
    });
    let decoded: AssistRecord = serde_json::from_value(stopped.clone()).expect("idle stop");
    assert_eq!(serde_json::to_value(decoded).unwrap(), stopped);
}

#[test]
fn wake_recovery_wire_format_round_trips() {
    let json = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "wake_recovery",
        "kind": "claude", "agent_id": "session-1", "label": "@coder", "refusals": 3
    });
    let decoded: AssistRecord = serde_json::from_value(json.clone()).expect("wake recovery");
    assert_eq!(serde_json::to_value(decoded).unwrap(), json);
}

#[test]
fn idle_stop_withdrawal_wire_format_round_trips() {
    let json = serde_json::json!({
        "at": "2026-06-02T12:00:00Z", "assist": "idle_stop_withdrawn",
        "kind": "claude", "agent_id": "session-1", "label": "@coder",
        "idle_after_secs": 180, "requested_by": "@lead",
        "requested_at": "2026-06-02T11:00:00Z"
    });
    let decoded = serde_json::from_value::<AssistRecord>(json.clone());
    assert!(decoded.is_ok(), "withdrawal is an assist: {decoded:?}");
    assert_eq!(serde_json::to_value(decoded.unwrap()).unwrap(), json);
    let mut minimal = json;
    minimal.as_object_mut().unwrap().remove("label");
    minimal.as_object_mut().unwrap().remove("requested_by");
    let decoded: AssistRecord = serde_json::from_value(minimal.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), minimal);
}

#[test]
fn a_redeem_record_names_its_account_and_reads_without_one() {
    let mut json = serde_json::to_value(redeem(20, "request-1")).expect("serialize");
    assert_eq!(json["login"], "work");
    json.as_object_mut().expect("object").remove("login");
    let older: AssistRecord = serde_json::from_value(json).expect("deserialize");
    assert!(matches!(
        older.assist,
        Assist::AutoRedeem { login: None, .. }
    ));
}

#[test]
fn append_rotates_and_reader_folds_both_generations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = redeem(10, "x".repeat(256));
    append_to(dir.path(), &first, 1);
    let second = resumed(20);
    append_to(dir.path(), &second, 1);

    assert!(dir.path().join("assists.log.jsonl").is_file());
    assert_eq!(recent(dir.path(), None), vec![first, second]);
}

#[test]
fn recent_filters_by_inclusive_timestamp_and_skips_bad_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = log_path(dir.path());
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &path,
        format!(
            "{}\nnot-json\n{}\n{}\n",
            serde_json::to_string(&redeem(10, "old")).expect("old"),
            r#"{"at":"1970-01-01T00:00:15Z","assist":"focus_repair","workspace_id":"ws_0123456789abcdef01234567","session_name":"rimz-test","generation":1,"evidence":[],"target":"zellij:terminal_2","outcome":"confirmed"}"#,
            serde_json::to_string(&resumed(20)).expect("new")
        ),
    )
    .expect("write log");

    assert_eq!(recent(dir.path(), Some(ts(20))), vec![resumed(20)]);
}

#[test]
fn recent_skips_legacy_account_amendment_and_unknown_assist_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = log_path(dir.path());
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            serde_json::to_string(&redeem(10, "before")).expect("before"),
            r#"{"at":"1970-01-01T00:00:12Z","assist":"account_amendment","kind":"claude","agent_id":"launch_1","label":"amber","profile":"lead","from":"default","to":"work"}"#,
            r#"{"at":"1970-01-01T00:00:13Z","assist":"account_amendment","kind":"claude","agent_id":"launch_2","label":"cobalt","to":"default"}"#,
            r#"{"at":"1970-01-01T00:00:15Z","assist":"unknown_future_assist","kind":"claude","agent_id":"launch_9","to":"work"}"#,
            serde_json::to_string(&resumed(20)).expect("after"),
        ),
    )
    .expect("write log");
    assert_eq!(
        recent(dir.path(), None),
        vec![redeem(10, "before"), resumed(20)]
    );
}

#[test]
fn held_assist_log_matches_recent_across_appends_and_forced_rotation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut held = HeldAssistLog::new(dir.path());
    assert!(!held.refresh());
    assert!(held.records().is_empty());

    let steps = [
        (u64::MAX, redeem(10, "first")),
        (u64::MAX, resumed(20)),
        (1, compacted(30)),
        (u64::MAX, idle_compacted(40)),
        (1, restored(50)),
        (u64::MAX, redeem(60, "sixth")),
    ];
    for (cap, record) in steps {
        append_to(dir.path(), &record, cap);
        let before_refresh = crate::disk::rotating::testkit::open_count();
        assert!(held.refresh(), "append must report a changed record set");
        let opens = crate::disk::rotating::testkit::open_count() - before_refresh;
        if cap == u64::MAX && dir.path().join("assists.log.1.jsonl").is_file() {
            assert_eq!(
                opens, 1,
                "steady-state active append opens only the active file"
            );
        }
        assert_eq!(held.records(), recent(dir.path(), None).as_slice());

        let before_idle = crate::disk::rotating::testkit::open_count();
        assert!(!held.refresh(), "unchanged log must report no change");
        assert_eq!(
            crate::disk::rotating::testkit::open_count() - before_idle,
            0,
            "unchanged steady-state refresh opens no files"
        );
        assert_eq!(held.records(), recent(dir.path(), None).as_slice());
    }
}

#[test]
fn held_assist_log_orders_out_of_order_timestamps_with_stable_ties() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = log_path(dir.path());
    let rotated = crate::disk::rotating::rotated_path(&active);
    let write_lines = |path: &Path, records: &[AssistRecord]| {
        let mut body = String::new();
        for record in records {
            body.push_str(&serde_json::to_string(record).expect("serialize"));
            body.push('\n');
        }
        std::fs::write(path, body).expect("write log");
    };
    let r1 = redeem(20, "rot-20-a");
    let r2 = redeem(10, "rot-10-a");
    let r3 = redeem(20, "rot-20-b");
    let r4 = redeem(20, "act-20-a");
    let r5 = redeem(15, "act-15");
    let r6 = redeem(10, "act-10-a");
    write_lines(&rotated, &[r1.clone(), r2.clone(), r3.clone()]);
    write_lines(&active, &[r4.clone(), r5.clone(), r6.clone()]);

    let mut held = HeldAssistLog::new(dir.path());
    assert!(held.refresh());
    assert_eq!(
        held.records(),
        &[
            r2.clone(),
            r6.clone(),
            r5.clone(),
            r1.clone(),
            r3.clone(),
            r4.clone()
        ]
    );
    assert_eq!(held.records(), recent(dir.path(), None).as_slice());

    let r7 = redeem(10, "act-10-b");
    let r8 = redeem(20, "act-20-b");
    append_to(dir.path(), &r7, u64::MAX);
    append_to(dir.path(), &r8, u64::MAX);
    assert!(held.refresh());
    assert_eq!(held.records(), &[r2, r6, r7, r5, r1, r3, r4, r8]);
    assert_eq!(held.records(), recent(dir.path(), None).as_slice());
}

#[test]
fn held_assist_log_reports_changes_across_unchanged_empty_and_replaced_resets() {
    use std::io::Write as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = log_path(dir.path());
    let mut held = HeldAssistLog::new(dir.path());
    assert!(!held.refresh());
    assert!(!held.refresh());

    let first = redeem(10, "a");
    append_to(dir.path(), &first, u64::MAX);
    assert!(held.refresh());
    assert_eq!(held.records(), std::slice::from_ref(&first));
    assert!(!held.refresh());

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open active")
        .write_all(b"not-json\n")
        .expect("append malformed");
    assert!(!held.refresh());
    assert_eq!(held.records(), &[first]);

    let old_handle = std::fs::File::open(&path).expect("hold old inode");
    let replaced = redeem(10, "b");
    let staged = dir.path().join("staged.jsonl");
    std::fs::write(
        &staged,
        format!("{}\n", serde_json::to_string(&replaced).expect("serialize")),
    )
    .expect("write staged");
    std::fs::rename(&staged, &path).expect("replace active");
    assert!(held.refresh());
    assert_eq!(held.records(), &[replaced]);
    drop(old_handle);
    assert!(!held.refresh());

    std::fs::remove_file(&path).expect("remove active");
    assert!(held.refresh());
    assert!(held.records().is_empty());
    assert!(!held.refresh());

    let third = redeem(20, "c");
    append_to(dir.path(), &third, u64::MAX);
    assert!(held.refresh());
    assert_eq!(held.records(), &[third]);
    std::fs::write(&path, b"").expect("truncate active");
    assert!(held.refresh());
    assert!(held.records().is_empty());
    assert!(!held.refresh());
}

#[test]
fn middleware_change_wire_round_trip_and_record_gating() {
    use crate::agents::{LaunchParams, MiddlewareFieldChange, MiddlewareStamp, MiddlewareValue};

    let changes = vec![
        MiddlewareFieldChange {
            field: "model".to_owned(),
            before: None,
            after: Some(MiddlewareValue::String("sonnet".to_owned())),
        },
        MiddlewareFieldChange {
            field: "maxTurns".to_owned(),
            before: Some(MiddlewareValue::Number(5)),
            after: Some(MiddlewareValue::Number(12)),
        },
    ];
    for notes in [vec!["routed".to_owned()], Vec::new()] {
        let mut wire = serde_json::json!({
            "at": "2026-06-02T12:00:00Z",
            "assist": "middleware_change",
            "kind": "claude",
            "agent_id": "launch-1",
            "label": "bright-otter",
            "profile": "worker",
            "changes": [
                {"field": "model", "before": null, "after": "sonnet"},
                {"field": "maxTurns", "before": 5, "after": 12}
            ]
        });
        if !notes.is_empty() {
            wire["notes"] = serde_json::json!(notes);
        }
        let decoded: AssistRecord = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
    }

    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("launch-1");
    let at = ts(100);
    assert!(
        middleware_change_record(&kind, &agent_id, Some("a"), &LaunchParams::default(), at)
            .is_none()
    );
    let note_only = LaunchParams {
        profile: Some("worker".to_owned()),
        middleware: Some(Box::new(MiddlewareStamp::from_evaluation(
            Vec::new(),
            vec!["checked".to_owned()],
        ))),
        ..Default::default()
    };
    assert!(middleware_change_record(&kind, &agent_id, Some("a"), &note_only, at).is_none());

    let stored_stamp = MiddlewareStamp::new(changes.clone(), vec!["routed".to_owned()]);
    let replayed = LaunchParams {
        profile: Some("worker".to_owned()),
        middleware: Some(Box::new(stored_stamp)),
        ..Default::default()
    };
    assert!(middleware_change_record(&kind, &agent_id, Some("a"), &replayed, at).is_none());

    let fresh_stamp = MiddlewareStamp::from_evaluation(changes.clone(), vec!["routed".to_owned()]);
    let deserialized_stamp: MiddlewareStamp =
        serde_json::from_value(serde_json::to_value(&fresh_stamp).unwrap()).unwrap();
    let deserialized = LaunchParams {
        profile: Some("worker".to_owned()),
        middleware: Some(Box::new(deserialized_stamp)),
        ..Default::default()
    };
    assert!(middleware_change_record(&kind, &agent_id, Some("a"), &deserialized, at).is_none());

    let fresh = LaunchParams {
        profile: Some("worker".to_owned()),
        middleware: Some(Box::new(fresh_stamp)),
        ..Default::default()
    };
    let record = middleware_change_record(&kind, &agent_id, Some("bright-otter"), &fresh, at)
        .expect("fresh changed seat must produce assist record");
    assert_eq!(
        record,
        AssistRecord {
            at,
            assist: Assist::MiddlewareChange {
                kind,
                agent_id,
                label: Some("bright-otter".to_owned()),
                profile: "worker".to_owned(),
                changes,
                notes: vec!["routed".to_owned()],
            },
        }
    );
}
