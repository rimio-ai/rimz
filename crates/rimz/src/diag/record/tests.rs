use super::*;
use crate::ids::MuxName;

#[test]
fn hidden_view_records_without_remaining_default_to_zero() {
    let decoded = serde_json::from_str::<DiagEvent>(
        r#"{"kind":"hidden_views_fitted","trigger":"sweep","target_cols":240,"target_rows":65,"fitted":8,"failed":1,"skipped":2}"#,
    );
    assert!(
        decoded.is_ok(),
        "older fit records must still decode: {decoded:?}"
    );
    let event = decoded.unwrap();
    assert!(matches!(
        event,
        DiagEvent::HiddenViewsFitted { remaining: 0, .. }
    ));
    assert_eq!(event.severity(), DiagSeverity::Info);
    assert!(!event.summary().contains("remaining"));
}

#[test]
fn interrupted_hidden_view_records_render_the_remainder() {
    let event = DiagEvent::HiddenViewsFitted {
        trigger: ViewFitTrigger::Sweep,
        target_cols: 240,
        target_rows: 65,
        fitted: 8,
        failed: 1,
        skipped: 2,
        remaining: 19,
    };
    assert!(event.summary().ends_with(", 19 remaining"));
}

#[test]
fn hook_drainer_gaps_round_trip_and_partition_transitions_not_room_incidents() {
    let cases = [
        ("hook_drainer_reconnected", None, DiagSeverity::Info),
        ("hook_drainer_unreachable", None, DiagSeverity::Warn),
        ("hook_drainer_unreachable", Some(12_000), DiagSeverity::Warn),
    ];
    let results = cases.map(|(kind, recovered, severity)| {
        let mut wire = serde_json::json!({
            "kind": kind, "agent_kind": "claude", "agent_name": "coder",
            "since_ms": 100, "error": "connection refused",
        });
        if kind == "hook_drainer_reconnected" {
            wire["gap_ms"] = 650.into();
        } else {
            wire["recovered_after_ms"] = recovered.into();
        }
        let Ok(event) = serde_json::from_value::<DiagEvent>(wire.clone()) else {
            return false;
        };
        assert_eq!(serde_json::to_value(&event).unwrap(), wire);
        assert_eq!(event.severity(), severity);
        assert_eq!(event.kind_name(), kind);
        assert_eq!(event.family_key(), kind);
        assert!(event.summary().contains("coder"));
        assert!(event.summary().contains("connection refused"));
        if kind == "hook_drainer_reconnected" {
            assert!(event.summary().contains("650ms"));
        } else if recovered.is_some() {
            assert!(event.summary().contains("12000ms"));
        }
        for (field, value) in [
            ("agent_kind", serde_json::json!("codex")),
            ("agent_name", serde_json::json!("reviewer")),
            ("since_ms", serde_json::json!(101)),
        ] {
            let mut other = wire.clone();
            other[field] = value;
            let other = serde_json::from_value::<DiagEvent>(other).unwrap();
            assert_ne!(event.identity_key(), other.identity_key(), "{field}");
            assert_eq!(event.family_key(), other.family_key());
        }
        if kind == "hook_drainer_unreachable" {
            let mut other = wire.clone();
            other["recovered_after_ms"] = if recovered.is_some() {
                serde_json::Value::Null
            } else {
                12_000.into()
            };
            let other = serde_json::from_value::<DiagEvent>(other).unwrap();
            assert_ne!(event.identity_key(), other.identity_key());
        }
        wire["error"] = serde_json::Value::Null;
        wire["agent_name"] = serde_json::Value::Null;
        let unnamed = serde_json::from_value::<DiagEvent>(wire).unwrap();
        assert!(unnamed.summary().contains("claude"));
        true
    });
    assert_eq!(
        results, [true; 3],
        "every drainer transition must be recorded"
    );
}

#[test]
fn sidebar_view_repairs_round_trip_and_distinguish_each_effect() {
    for added in [None, Some("tmux:%2")] {
        let mut wire = serde_json::json!({
            "kind": "sidebar_view_repaired", "view": "@0", "closed": ["tmux:%1"],
        });
        if let Some(added) = added {
            wire["added"] = added.into();
        }
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(
            decoded.is_ok(),
            "repair diagnostic must decode: {decoded:?}"
        );
        let event = decoded.unwrap();
        assert_eq!(event.severity(), DiagSeverity::Info);
        assert_eq!(event.kind_name(), "sidebar_view_repaired");
        assert_eq!(serde_json::to_value(&event).unwrap(), wire);
        assert!(event.summary().contains("@0"));
        assert!(event.summary().contains("tmux:%1"));
        if let Some(added) = added {
            assert!(event.summary().contains(added));
        }
        for (field, value) in [
            ("view", serde_json::json!("@1")),
            ("closed", serde_json::json!(["tmux:%9"])),
            ("added", serde_json::json!("tmux:%8")),
        ] {
            let mut other = wire.clone();
            other[field] = value;
            let other = serde_json::from_value::<DiagEvent>(other).unwrap();
            assert_ne!(event.identity_key(), other.identity_key(), "{field}");
        }
    }
}

#[test]
fn sidebar_view_repair_failures_round_trip_as_warnings_per_operation() {
    for (step, pane) in [
        ("add", None),
        ("cleanup_kill", Some("tmux:%88")),
        ("close", Some("tmux:%3")),
    ] {
        let mut wire = serde_json::json!({
            "kind": "sidebar_view_repair_failed", "view": "@12", "step": step,
            "error": "kill-pane: can't find pane",
        });
        if let Some(pane) = pane {
            wire["pane"] = pane.into();
        }
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(decoded.is_ok(), "repair failure must decode: {decoded:?}");
        let event = decoded.unwrap();
        assert_eq!(event.severity(), DiagSeverity::Warn);
        assert_eq!(event.kind_name(), "sidebar_view_repair_failed");
        assert_eq!(serde_json::to_value(&event).unwrap(), wire);
        let summary = event.summary();
        assert!(
            summary.contains("@12") && summary.contains(step),
            "{summary}"
        );
        assert!(summary.contains("can't find pane"), "{summary}");
        if let Some(pane) = pane {
            assert!(summary.contains(pane), "{summary}");
        }
        for (field, value) in [
            ("view", serde_json::json!("@13")),
            (
                "step",
                serde_json::json!(if step == "add" { "close" } else { "add" }),
            ),
            ("pane", serde_json::json!("tmux:%99")),
        ] {
            let mut other = wire.clone();
            other[field] = value;
            let other = serde_json::from_value::<DiagEvent>(other).unwrap();
            assert_ne!(event.identity_key(), other.identity_key(), "{field}");
        }
    }
}

#[test]
fn stale_presence_rosters_round_trip_and_group_by_session_and_writer() {
    let wire = serde_json::json!({
        "kind": "presence_roster_stale", "session_name": "room",
        "ghost_panes": ["zellij:terminal_3"],
        "produced_at_ms": 200, "observed_at_ms": 100,
        "plugin_id": 7, "loaded_at_ms": 50,
    });
    let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
    assert!(
        decoded.is_ok(),
        "stale roster diagnostic must decode: {decoded:?}"
    );
    let event = decoded.unwrap();
    assert_eq!(event.severity(), DiagSeverity::Warn);
    assert_eq!(event.kind_name(), "presence_roster_stale");
    assert_eq!(event.identity_key(), "presence_roster_stale:room:50:7");
    assert_eq!(event.family(), event.kind_name());
    assert_eq!(event.family_key(), event.identity_key());
    assert!(event.evidence_refs().is_empty());
    assert!(event.summary().contains("room"));
    assert!(event.summary().contains("frozen"));
    assert!(event.summary().contains("reattach or restart"));
    assert_eq!(serde_json::to_value(&event).unwrap(), wire);
    let mut repeated = wire.clone();
    repeated["produced_at_ms"] = 300.into();
    repeated["ghost_panes"] = serde_json::json!(["zellij:terminal_2"]);
    let repeated = serde_json::from_value::<DiagEvent>(repeated).unwrap();
    assert_eq!(event.identity_key(), repeated.identity_key());
    for (field, value) in [
        ("session_name", serde_json::json!("other")),
        ("loaded_at_ms", 51.into()),
        ("plugin_id", 8.into()),
    ] {
        let mut other = wire.clone();
        other[field] = value;
        let other = serde_json::from_value::<DiagEvent>(other).unwrap();
        assert_ne!(event.identity_key(), other.identity_key());
    }
}

#[test]
fn client_reattaches_round_trip_exit_evidence_as_warnings() {
    for (attempt, exit_code) in [(1, 1), (2, 23)] {
        let wire = serde_json::json!({
            "kind": "client_reattached", "attempt": attempt,
            "exit_code": exit_code, "elapsed_ms": 50,
            "zellij_version": "zellij 0.45.1",
        });
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(
            decoded.is_ok(),
            "re-attach evidence must decode: {decoded:?}"
        );
        let event = decoded.unwrap();
        assert_eq!(event.severity(), DiagSeverity::Warn);
        assert_eq!(event.kind_name(), "client_reattached");
        assert_eq!(event.identity_key(), format!("client_reattached:{attempt}"));
        assert!(event.summary().contains("50ms"));
        assert!(event.summary().contains("0.45.1"));
        assert_eq!(serde_json::to_value(event).unwrap(), wire);
        let mut missing_exit_code = wire.clone();
        missing_exit_code["exit_code"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<DiagEvent>(missing_exit_code).is_err());
    }
}

#[test]
fn subagent_pane_bind_timeouts_round_trip_with_run_identity() {
    let run_id = crate::RunId::new();
    for (caller, expected) in [
        ("launch", SubagentPaneBindCaller::Launch),
        ("resume", SubagentPaneBindCaller::Resume),
    ] {
        for last_read in [
            serde_json::json!({"error": "projection unreadable"}),
            serde_json::json!([]),
            serde_json::json!([{"kind": "codex", "pane": null, "ended_at": "2026-01-01T00:00:00Z"}]),
        ] {
            let wire = serde_json::json!({
                "kind": "subagent_pane_bind_timeout", "run_id": run_id,
                "launch_id": "launch_child", "agent_kind": "codex", "caller": caller,
                "open_ms": 17, "waited_ms": 3000, "polls": 121, "last_read": last_read,
            });
            let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
            assert!(
                decoded.is_ok(),
                "bind timeout diagnostic must decode: {decoded:?}"
            );
            let event = decoded.unwrap();
            assert!(matches!(
                &event,
                DiagEvent::SubagentPaneBindTimeout { caller, .. } if *caller == expected
            ));
            assert_eq!(event.severity(), DiagSeverity::Warn);
            assert_eq!(
                event.identity_key(),
                format!("subagent_pane_bind_timeout:{run_id}")
            );
            assert!(event.summary().contains(&run_id.to_string()));
            assert!(event.summary().contains(caller));
            assert_eq!(serde_json::to_value(event).unwrap(), wire);
        }
    }
}

#[test]
fn subagent_zone_lookup_failures_round_trip_and_distinguish_run_and_lookup() {
    let run_id = crate::RunId::new();
    let mut identities = std::collections::BTreeSet::new();
    for lookup in ["projection", "caller", "pane_listing", "companion_stack"] {
        let wire = serde_json::json!({
            "kind": "subagent_zone_lookup_failed", "run_id": run_id,
            "lookup": lookup, "error": "placement unavailable",
        });
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(
            decoded.is_ok(),
            "placement diagnostic must decode: {decoded:?}"
        );
        let event = decoded.unwrap();
        assert_eq!(event.severity(), DiagSeverity::Warn);
        assert!(identities.insert(event.identity_key()));
        assert!(event.summary().contains("placement unavailable"));
        assert!(event.summary().contains(&run_id.to_string()));
        assert_eq!(serde_json::to_value(&event).unwrap(), wire);
        let mut other_run = wire;
        other_run["run_id"] = serde_json::to_value(crate::RunId::new()).unwrap();
        let other = serde_json::from_value::<DiagEvent>(other_run).unwrap();
        assert_ne!(event.identity_key(), other.identity_key());
    }
}

#[test]
fn hook_diagnostics_round_trip_with_distinct_failure_and_room_lag_identities() {
    let ingress = crate::ids::EventId::new();
    for (wire, identity) in [
        (
            serde_json::json!({"kind": "hook_ingress_dropped", "dropped": 3, "first_ingress": ingress, "last_ingress": crate::ids::EventId::new()}),
            format!("hook_ingress_dropped:{ingress}"),
        ),
        (
            serde_json::json!({"kind": "hook_drain_lag", "ingress": ingress, "hook_event": "Stop", "lag_ms": 60_000, "pending_bytes": 123}),
            "hook_drain_lag".to_owned(),
        ),
        (
            serde_json::json!({"kind": "hook_apply_failed", "ingress": ingress, "error": "bad payload"}),
            format!("hook_apply_failed:{ingress}"),
        ),
        (
            serde_json::json!({"kind": "hook_ingress_skipped", "start": 12, "end": 34, "error": "corrupt"}),
            "hook_ingress_skipped:12:34".to_owned(),
        ),
        (
            serde_json::json!({"kind": "hook_ingress_truncated", "start": 34, "end": 56}),
            "hook_ingress_truncated:34:56".to_owned(),
        ),
    ] {
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(decoded.is_ok(), "hook diagnostic must decode: {decoded:?}");
        let event = decoded.unwrap();
        assert_eq!(event.severity(), DiagSeverity::Warn);
        assert_eq!(event.kind_name(), wire["kind"].as_str().unwrap());
        assert_eq!(event.identity_key(), identity);
        assert!(!event.summary().is_empty());
        assert_eq!(serde_json::to_value(event).unwrap(), wire);
    }
}

#[test]
fn dropped_ingress_runs_keep_the_first_identity_and_summarize_the_range() {
    let first = crate::ids::EventId::new();
    let last = crate::ids::EventId::new();
    let wire = serde_json::json!({
        "kind": "hook_ingress_dropped", "dropped": 3500,
        "first_ingress": first, "last_ingress": last,
    });
    let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
    assert!(decoded.is_ok(), "drop run must decode: {decoded:?}");
    let event = decoded.unwrap();
    assert_eq!(event.severity(), DiagSeverity::Warn);
    assert_eq!(
        event.identity_key(),
        format!("hook_ingress_dropped:{first}")
    );
    for evidence in ["3500".to_owned(), first.to_string(), last.to_string()] {
        assert!(event.summary().contains(&evidence), "missing {evidence}");
    }
    assert_eq!(serde_json::to_value(&event).unwrap(), wire);
    let mut repeated = wire;
    repeated["dropped"] = serde_json::json!(3501);
    repeated["last_ingress"] = serde_json::json!(crate::ids::EventId::new());
    let repeated = serde_json::from_value::<DiagEvent>(repeated).unwrap();
    assert_eq!(event.identity_key(), repeated.identity_key());
}

#[test]
fn recovery_child_ends_are_informational_session_diagnostics() {
    let wire = r#"{"kind":"recovery_child_ended","agent_kind":"codex","agent_id":"child"}"#;
    let decoded = serde_json::from_str::<DiagEvent>(wire);
    assert!(
        decoded.is_ok(),
        "child end diagnostic must decode: {decoded:?}"
    );
    let event = decoded.unwrap();
    assert_eq!(event.kind_name(), "recovery_child_ended");
    assert_eq!(event.severity(), DiagSeverity::Info);
    assert_eq!(event.identity_key(), "recovery_child_ended:codex:child");
    assert_eq!(
        event.summary(),
        "codex/child ended: recovery never resumes a launched child"
    );
    assert_eq!(serde_json::to_string(&event).unwrap(), wire);
}

#[test]
fn recovery_seat_refills_are_informational_session_diagnostics() {
    let wire = r#"{"kind":"recovery_seat_refilled","agent_kind":"codex","agent_id":"old-coder"}"#;
    let decoded = serde_json::from_str::<DiagEvent>(wire);
    assert!(
        decoded.is_ok(),
        "refill diagnostic must decode: {decoded:?}"
    );
    let event = decoded.unwrap();
    assert_eq!(event.kind_name(), "recovery_seat_refilled");
    assert_eq!(event.severity(), DiagSeverity::Info);
    assert_eq!(
        event.identity_key(),
        "recovery_seat_refilled:codex:old-coder"
    );
    assert!(event.summary().contains("old-coder"));
    assert!(event.summary().contains("live replacement"));
    assert_eq!(serde_json::to_string(&event).unwrap(), wire);
}

#[test]
fn provider_startup_exits_round_trip_exit_codes_and_signals() {
    let wires = [
        r#"{"kind":"provider_startup_exit","agent_kind":"codex","agent_name":"pruner","action":"launch","exit_code":2,"signal":null,"startup_ms":1,"relaunches":0}"#,
        r#"{"kind":"provider_startup_exit","agent_kind":"codex","agent_name":"pruner","action":"resume","exit_code":null,"signal":15,"startup_ms":5,"relaunches":3}"#,
    ];
    let decoded = wires.map(serde_json::from_str::<DiagEvent>);
    assert!(decoded.iter().all(Result::is_ok), "{decoded:?}");
    for (event, wire) in decoded.into_iter().zip(wires) {
        let event = event.unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), wire);
        assert_eq!(event.severity(), DiagSeverity::Warn);
        assert_eq!(
            event.identity_key(),
            "provider_startup_exit:codex:Some(\"pruner\")"
        );
    }
}

#[test]
fn legacy_provider_aggregates_decode_as_default_logins() {
    for line in [
        r#"{"aggregate":"provider_spend","kind":"claude"}"#,
        r#"{"aggregate":"provider_mana","kind":"claude","duration_mins":300}"#,
    ] {
        let decoded = serde_json::from_str::<AggregateKey>(line);
        assert!(decoded.is_ok(), "legacy record: {decoded:?}");
        let decoded = decoded.unwrap();
        assert!(decoded.identity().contains("claude@default"));
        let json = serde_json::to_value(&decoded).unwrap();
        assert_eq!(json["login"], "claude@default");
        assert_eq!(
            serde_json::from_value::<AggregateKey>(json).unwrap(),
            decoded
        );
    }
}

#[test]
fn provider_key_vocabulary_keeps_prior_shapes_and_round_trips_new_ones() {
    let login = || "claude@default".parse::<crate::ids::LoginKey>().unwrap();
    let mana_field = |field| AggregateKey::ProviderManaField {
        login: login(),
        scope_id: None,
        duration_mins: Some(300),
        field,
    };
    let period = |period| AggregateKey::ProviderSpendPeriod {
        login: login(),
        period,
    };
    let rows = [
        (
            AggregateKey::ProviderSpend { login: login() },
            r#"{"aggregate":"provider_spend","login":"claude@default"}"#,
            "provider_spend:claude@default",
        ),
        (
            period(SpendPeriod::Headline),
            r#"{"aggregate":"provider_spend_period","login":"claude@default","period":"headline"}"#,
            "provider_spend:claude@default:headline",
        ),
        (
            period(SpendPeriod::Week),
            r#"{"aggregate":"provider_spend_period","login":"claude@default","period":"week"}"#,
            "provider_spend:claude@default:week",
        ),
        (
            period(SpendPeriod::Month),
            r#"{"aggregate":"provider_spend_period","login":"claude@default","period":"month"}"#,
            "provider_spend:claude@default:month",
        ),
        (
            AggregateKey::ProviderMana {
                login: login(),
                scope_id: None,
                duration_mins: Some(300),
            },
            r#"{"aggregate":"provider_mana","login":"claude@default","duration_mins":300}"#,
            "provider_mana:claude@default:300",
        ),
        (
            mana_field(WindowField::ResetsAt),
            r#"{"aggregate":"provider_mana_field","login":"claude@default","duration_mins":300,"field":"resets_at"}"#,
            "provider_mana:claude@default:300:resets_at",
        ),
        (
            mana_field(WindowField::Lifted),
            r#"{"aggregate":"provider_mana_field","login":"claude@default","duration_mins":300,"field":"lifted"}"#,
            "provider_mana:claude@default:300:lifted",
        ),
        (
            AggregateKey::ProviderManaField {
                login: login(),
                scope_id: Some("premium".to_owned()),
                duration_mins: None,
                field: WindowField::ResetsAt,
            },
            r#"{"aggregate":"provider_mana_field","login":"claude@default","scope_id":"premium","duration_mins":null,"field":"resets_at"}"#,
            "provider_mana:claude@default:scope:premium:resets_at",
        ),
    ];
    for (key, wire, identity) in rows {
        assert_eq!(serde_json::to_string(&key).unwrap(), wire);
        assert_eq!(serde_json::from_str::<AggregateKey>(wire).unwrap(), key);
        assert_eq!(key.identity(), identity);
    }

    for (field, name) in [
        (PanelField::Version, "version"),
        (PanelField::Plan, "plan"),
        (PanelField::Metered, "metered"),
        (PanelField::RemoteControl, "remote_control"),
        (PanelField::DayBudget, "day_budget"),
        (PanelField::ExtraCredits, "extra_credits"),
        (PanelField::ResetCredits, "reset_credits"),
        (PanelField::Balance, "balance"),
        (PanelField::RedeemForecast, "redeem_forecast"),
    ] {
        let key = AggregateKey::ProviderField {
            login: login(),
            field,
        };
        let wire = format!(
            r#"{{"aggregate":"provider_field","login":"claude@default","field":"{name}"}}"#
        );
        assert_eq!(serde_json::to_string(&key).unwrap(), wire);
        assert_eq!(serde_json::from_str::<AggregateKey>(&wire).unwrap(), key);
        assert_eq!(
            key.identity(),
            format!("provider_field:claude@default:{name}")
        );
    }

    for wire in [
        r#"{"aggregate":"provider_spend","login":"claude@default","period":"week"}"#,
        r#"{"aggregate":"provider_mana","login":"claude@default","duration_mins":300,"field":"lifted"}"#,
    ] {
        let key: AggregateKey = serde_json::from_str(wire).unwrap();
        let json = serde_json::to_value(&key).unwrap();
        assert!(
            json.get("period").is_none() && json.get("field").is_none(),
            "a field an older build would ignore never distinguishes a key; year and used-% variants carry no distinguishing member: {wire}"
        );
    }
}

#[test]
fn aggregate_backstep_round_trips_under_its_key_identity() {
    let wire = r#"{"detector":"aggregate_backstep","aggregate":{"aggregate":"provider_field","login":"claude@default","field":"version"},"from":"2.1.291","to":"2.1.289","pulled":null}"#;
    let anomaly = AnomalyKind::AggregateBackstep {
        aggregate: AggregateKey::ProviderField {
            login: "claude@default".parse().unwrap(),
            field: PanelField::Version,
        },
        from: "2.1.291".to_owned(),
        to: "2.1.289".to_owned(),
        pulled: None,
    };
    assert_eq!(serde_json::to_string(&anomaly).unwrap(), wire);
    assert_eq!(serde_json::from_str::<AnomalyKind>(wire).unwrap(), anomaly);
    assert_eq!(anomaly.key(), "aggregate_backstep");
    assert_eq!(
        anomaly.subject().as_deref(),
        Some("provider_field:claude@default:version")
    );
}

fn workspace_id() -> WorkspaceId {
    WorkspaceId::from_project_root(std::path::Path::new("/repo"))
}
fn pane(raw: &str) -> PaneId {
    PaneId::from_parts(MuxName::Zellij, raw)
}
fn sidebar(raw: &str) -> SidebarInstanceId {
    SidebarInstanceId::parse(raw).expect("valid sidebar instance id")
}
fn frame_rejected(frames_ref: Option<&str>) -> DiagEvent {
    DiagEvent::FrameRejected {
        reason: FrameRejectReason::Empty,
        prior_pane_count: 2,
        fresh_pane_count: 0,
        frames_ref: frames_ref.map(str::to_owned),
    }
}
fn health_alert(since_ms: u64, recovered_after_ms: Option<u64>) -> DiagEvent {
    DiagEvent::HealthAlert {
        reason: "snapshot failed".to_owned(),
        since_ms,
        recovered_after_ms,
    }
}
fn link_alert(
    tier: LinkTier,
    rtt_ms: Option<u32>,
    miss_pct: u16,
    since_ms: u64,
    recovered_after_ms: Option<u64>,
) -> DiagEvent {
    DiagEvent::LinkAlert {
        tier,
        rtt_ms,
        miss_pct,
        since_ms,
        recovered_after_ms,
    }
}

#[test]
fn link_alert_event_serializes_tier_as_snake_case() {
    let event = link_alert(LinkTier::Bad, Some(800), 40, 10, None);
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["tier"], "bad");
    assert_eq!(serde_json::from_value::<DiagEvent>(json).unwrap(), event);
}

fn hosted_carry(reason: HostedCarryDropReason) -> DiagEvent {
    DiagEvent::HostedCarryDropped {
        pane_id: pane("terminal_5"),
        agent_kind: AgentKind::new_unchecked("codex"),
        reason,
    }
}

fn local_bind_rejected(reason: LocalSessionBindRejectReason) -> DiagEvent {
    DiagEvent::LocalSessionBindRejected {
        agent_kind: AgentKind::new_unchecked("codex"),
        agent_session_id: AgentSessionId::from("sess-old"),
        pane_id: pane("terminal_5"),
        reason,
    }
}

fn ghost_bind() -> DiagEvent {
    DiagEvent::GhostSessionBind {
        agent_kind: AgentKind::new_unchecked("codex"),
        agent_session_id: AgentSessionId::from("sess-old"),
        pane_id: pane("terminal_5"),
    }
}

fn frame_stamp(produced_at_ms: u64) -> FrameStamp {
    FrameStamp {
        produced_at_ms: Some(produced_at_ms),
        rows: 2,
        agents: 2,
        processes: 0,
        pulled_rows: Some(2),
        pulled_panes_produced_at_ms: Some(produced_at_ms),
    }
}

fn tick_budget_breach(
    tick_loop: TickLoop,
    since_ms: u64,
    recovered_after_ms: Option<u64>,
) -> DiagEvent {
    DiagEvent::TickBudgetBreach {
        tick_loop,
        over_ticks: 5,
        last_wall_ms: 1_200,
        last_mux_wait_ms: 0,
        last_fold_bytes: 300_000,
        last_spawns: 2,
        wall_ms: 1_200,
        mux_wait_ms: 0,
        fold_bytes: 300_000,
        spawns: 2,
        budget_wall_ms: 1_000,
        budget_mux_wait_ms: 5_000,
        budget_fold_bytes: 262_144,
        budget_spawns: 32,
        since_ms,
        recovered_after_ms,
        spawns_by_step: BTreeMap::new(),
        wall_ms_by_step: BTreeMap::new(),
    }
}

#[test]
fn envelope_keeps_current_and_legacy_wire_contract() {
    let envelope = DiagEnvelope::new(
        workspace_id(),
        "rimz-test".to_owned(),
        Some(sidebar("sb_019e8c565bbd708097fce9514f79da04")),
        42,
        frame_rejected(None),
    );

    assert_eq!(envelope.v, "rimz.diag.v1");
    assert_eq!(envelope.build.as_deref(), crate::build_id::current());
    assert!(envelope.build.is_some());
    assert_eq!(envelope.severity, DiagSeverity::Warn);
    assert_eq!(envelope.suppressed_since_last, 0);
    assert!(envelope.is_current_version());

    let value = serde_json::to_value(&envelope).expect("encode");
    assert_eq!(value["severity"], "warn");
    assert!(value.get("suppressed_since_last").is_none());

    let mut suppressed_envelope = envelope.clone();
    suppressed_envelope.suppressed_since_last = 2;
    let suppressed = serde_json::to_value(suppressed_envelope).expect("encode");
    assert_eq!(suppressed["suppressed_since_last"], 2);

    let mut legacy = value;
    legacy.as_object_mut().expect("object").remove("build");
    let decoded: DiagEnvelope = serde_json::from_value(legacy).expect("decode");

    assert_eq!(decoded.build, None);
    assert!(decoded.is_current_version());
}

#[test]
fn tick_budget_breach_deserializes_legacy_records_without_last_sample() {
    let value = serde_json::json!({
        "kind": "tick_budget_breach",
        "tick_loop": "fetch",
        "over_ticks": 5,
        "wall_ms": 1_200,
        "fold_bytes": 300_000,
        "spawns": 2,
        "budget_wall_ms": 1_000,
        "budget_fold_bytes": 262_144,
        "budget_spawns": 32,
        "since_ms": 10
    });

    let decoded: DiagEvent = serde_json::from_value(value).expect("decode legacy breach");

    assert_eq!(
        decoded,
        DiagEvent::TickBudgetBreach {
            tick_loop: TickLoop::Fetch,
            over_ticks: 5,
            last_wall_ms: 0,
            last_mux_wait_ms: 0,
            last_fold_bytes: 0,
            last_spawns: 0,
            wall_ms: 1_200,
            mux_wait_ms: 0,
            fold_bytes: 300_000,
            spawns: 2,
            budget_wall_ms: 1_000,
            budget_mux_wait_ms: 0,
            budget_fold_bytes: 262_144,
            budget_spawns: 32,
            since_ms: 10,
            recovered_after_ms: None,
            spawns_by_step: BTreeMap::new(),
            wall_ms_by_step: BTreeMap::new(),
        }
    );
}

#[test]
fn tick_budget_breach_round_trips_both_step_maps_and_omits_an_empty_one() {
    let mut event = tick_budget_breach(TickLoop::CacheRefresh, 10, None);
    let bare = serde_json::to_value(&event).expect("encode");
    assert!(bare.get("spawns_by_step").is_none());
    assert!(bare.get("wall_ms_by_step").is_none());

    let DiagEvent::TickBudgetBreach { spawns_by_step, .. } = &mut event else {
        unreachable!("built as a breach");
    };
    *spawns_by_step = BTreeMap::from([("diff_stats".to_owned(), 40), ("other".to_owned(), 2)]);
    let spawns_only = serde_json::to_value(&event).expect("encode");
    assert_eq!(
        spawns_only["spawns_by_step"],
        serde_json::json!({"diff_stats": 40, "other": 2})
    );
    assert!(spawns_only.get("wall_ms_by_step").is_none());
    assert_eq!(
        serde_json::from_value::<DiagEvent>(spawns_only).expect("decode"),
        event
    );

    let DiagEvent::TickBudgetBreach {
        spawns_by_step,
        wall_ms_by_step,
        ..
    } = &mut event
    else {
        unreachable!("built as a breach");
    };
    spawns_by_step.clear();
    *wall_ms_by_step = BTreeMap::from([("accounts".to_owned(), 11_400), ("other".to_owned(), 600)]);
    let wall_only = serde_json::to_value(&event).expect("encode");
    assert!(wall_only.get("spawns_by_step").is_none());
    assert_eq!(
        wall_only["wall_ms_by_step"],
        serde_json::json!({"accounts": 11_400, "other": 600})
    );
    assert_eq!(
        serde_json::from_value::<DiagEvent>(wall_only).expect("decode"),
        event
    );

    let DiagEvent::TickBudgetBreach { spawns_by_step, .. } = &mut event else {
        unreachable!("built as a breach");
    };
    *spawns_by_step = BTreeMap::from([("diff_stats".to_owned(), 40), ("other".to_owned(), 2)]);
    let both = serde_json::to_value(&event).expect("encode");
    assert_eq!(
        both["spawns_by_step"],
        serde_json::json!({"diff_stats": 40, "other": 2})
    );
    assert_eq!(
        both["wall_ms_by_step"],
        serde_json::json!({"accounts": 11_400, "other": 600})
    );
    let decoded: DiagEvent = serde_json::from_value(both).expect("decode");
    assert_eq!(decoded, event);
}

#[test]
fn row_presence_gap_evidence_is_backward_compatible() {
    let legacy = serde_json::json!({
        "detector": "row_presence_flap",
        "row_id": "agent:a",
        "pane_id": "zellij:terminal_1",
        "gone_at_ms": 10,
        "back_at_ms": 20
    });
    let decoded: AnomalyKind = serde_json::from_value(legacy).expect("decode legacy row flap");
    assert!(matches!(
        decoded,
        AnomalyKind::RowPresenceFlap {
            gap_evidence: None,
            ..
        }
    ));

    let populated = AnomalyKind::RowPresenceFlap {
        row_id: "agent:a".to_owned(),
        pane_id: Some("zellij:terminal_1".to_owned()),
        gone_at_ms: 10,
        back_at_ms: 20,
        gap_evidence: Some(RowPresenceGapEvidence {
            frame: frame_stamp(7),
            pulled_row_present: true,
            pulled_pane_present: Some(true),
        }),
    };
    let value = serde_json::to_value(&populated).expect("encode populated row flap");
    let round_trip: AnomalyKind = serde_json::from_value(value).expect("decode populated row flap");

    assert_eq!(round_trip, populated);
}

#[test]
fn agent_card_without_process_has_stable_diagnostic_identity() {
    let anomaly = AnomalyKind::AgentCardWithoutProcess {
        row_id: "agent:a".to_owned(),
        pane_id: Some("tmux:%1".to_owned()),
        pid: 123,
        kind: "claude".to_owned(),
    };
    assert_eq!(anomaly.key(), "agent_card_without_process");
    assert_eq!(anomaly.subject().as_deref(), Some("agent:a"));

    let event = DiagEvent::FrameAnomaly {
        anomaly,
        window_ms: None,
        frame: frame_stamp(1),
        events_recent: EventsSig::default(),
        gate_reject_streak: 0,
        health_failure_streak: 0,
        dropped_msgs: 0,
    };
    assert_eq!(event.severity(), DiagSeverity::Warn);
    assert_eq!(
        event.summary(),
        "observed agent_card_without_process on agent:a"
    );

    let mut retained = serde_json::to_value(&event).expect("encode anomaly");
    assert!(retained.get("role").is_none());
    let decoded: DiagEvent = serde_json::from_value(retained.clone()).expect("decode anomaly");
    assert_eq!(decoded, event);
    retained["role"] = serde_json::json!("consumer");
    let decoded: DiagEvent = serde_json::from_value(retained).expect("decode retained anomaly");
    assert_eq!(decoded, event);
}

#[test]
fn severity_table_pins_conditional_and_regression_categories() {
    let strand = [
        ("failed", Some("dead_owner"), DiagSeverity::Warn),
        ("failed", Some("ghost_ttl"), DiagSeverity::Warn),
        ("completed", None, DiagSeverity::Info),
    ]
    .map(|(outcome, dropped_by, expected)| {
        let mut wire = serde_json::json!({
            "kind": "strand_verdict", "run_id": RunId::new(), "agent_kind": "codex",
            "agent_id": "session", "parked_at": "2026-01-01T00:00:00Z",
            "outcome": outcome, "card_in_snapshot": dropped_by.is_none()
        });
        if let Some(reason) = dropped_by {
            wire["dropped_by"] = reason.into();
        }
        let event: DiagEvent = serde_json::from_value(wire.clone()).unwrap();
        (
            outcome,
            event.severity() == expected,
            serde_json::to_value(event).unwrap() == wire,
        )
    });
    assert_eq!(
        strand,
        [
            ("failed", true, true),
            ("failed", true, true),
            ("completed", true, true),
        ]
    );
    for (repeated, expected) in [
        (Vec::<String>::new(), DiagSeverity::Info),
        (vec!["history.jsonl".into()], DiagSeverity::Warn),
    ] {
        let event = serde_json::from_value::<DiagEvent>(serde_json::json!({
            "kind": "account_links_maintained", "login": "claude@work",
            "account_home": "/accounts/work", "removed": [],
            "aside_dir": "/accounts/work/.rimz-aside/stamp",
            "set_aside": ["history.jsonl"], "repeated": repeated,
        }));
        assert!(event.is_ok(), "account-link upkeep must decode: {event:?}");
        assert_eq!(event.unwrap().severity(), expected);
    }
    let repairs = [
        ("scoped_bind_restored", DiagSeverity::Info),
        ("scoped_bind_restore_failed", DiagSeverity::Error),
    ]
    .map(|(kind, severity)| {
        let mut wire = serde_json::json!({
            "kind": kind, "agent_kind": "claude", "agent_name": "worker",
            "paths": ["/home/user/.gitconfig"],
        });
        if severity == DiagSeverity::Error {
            wire["error"] = "spawning scoped bind helper: missing".into();
        }
        let event = serde_json::from_value::<DiagEvent>(wire.clone());
        let decoded = event.as_ref().is_ok_and(|event| {
            event.severity() == severity && serde_json::to_value(event).unwrap() == wire
        });
        (kind, decoded)
    });
    assert_eq!(
        repairs,
        [
            ("scoped_bind_restored", true),
            ("scoped_bind_restore_failed", true)
        ]
    );
    let catalog_failed = |rung| DiagEvent::ModelCatalogRefreshFailed {
        agent_kind: AgentKind::new_unchecked("codex"),
        login: crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key(),
        alias: "sol".into(),
        rung,
        reason: "broker: offline".into(),
    };
    let info = [
        catalog_failed(ModelCatalogFallback::CachedCatalog),
        DiagEvent::SidebarWidthIntent {
            trigger: SidebarWidthIntentTrigger::Narrower,
            own_cols: 40,
            base_cols: 40,
            view_cols: 200,
            step_cols: Some(10),
            step_exact: false,
            target_cols: Some(30),
            verdict: SidebarWidthIntentVerdict::Accepted,
        },
        DiagEvent::SidebarWidthNudge {
            trigger: SidebarWidthControlTrigger::Retarget,
            view_cols: 200,
            from_cols: 40,
            target_cols: 30,
        },
        DiagEvent::SidebarWidthSettle {
            settled_cols: 30,
            learned_step: Some(10),
            outcome: SidebarWidthSettleOutcome::FeedbackLearned,
        },
        DiagEvent::WorkPaneBoundaryMoved {
            view_id: ViewId::new_unchecked("1"),
            view_cols: 213,
            moves: vec![WorkPaneBoundaryMove {
                pane: pane("terminal_2"),
                from_x: 55,
                from_cols: 79,
                to_x: 55,
                to_cols: 47,
            }],
        },
        health_alert(10, Some(20)),
        link_alert(LinkTier::Good, Some(42), 0, 10, Some(40_000)),
        tick_budget_breach(TickLoop::CacheRefresh, 20, Some(8_000)),
        hosted_carry(HostedCarryDropReason::ProbeReportsAbsent),
        hosted_carry(HostedCarryDropReason::CarryExpired),
        local_bind_rejected(LocalSessionBindRejectReason::NoEvidence),
        DiagEvent::RendererExit {
            cause: RendererExitCause::SelfCloseEmptyTab,
        },
        DiagEvent::ClientReaped {
            killed_pids: vec![42],
            pre_clients: Some(2),
            post_clients: Some(1),
            settled: true,
            timed_out: false,
            errors: Vec::new(),
        },
    ];
    let warn = [
        catalog_failed(ModelCatalogFallback::Baked),
        health_alert(10, None),
        link_alert(LinkTier::Degraded, Some(230), 4, 10, None),
        tick_budget_breach(TickLoop::Fetch, 10, None),
        hosted_carry(HostedCarryDropReason::StartRegressed),
        hosted_carry(HostedCarryDropReason::ForegroundKindMismatch),
        DiagEvent::RendererExit {
            cause: RendererExitCause::DegradedGaveUp,
        },
        DiagEvent::ClientReaped {
            killed_pids: vec![42],
            pre_clients: Some(2),
            post_clients: Some(2),
            settled: false,
            timed_out: true,
            errors: Vec::new(),
        },
        DiagEvent::SidebarOrphanReaped {
            pane_id: "zellij:terminal_5".to_owned(),
            pid: 42,
            first_confirmed_at_ms: 1_000,
            second_confirmed_at_ms: 1_500,
            sigkilled: false,
        },
        DiagEvent::PaneCacheDivergence {
            pane_id: "zellij:terminal_5".to_owned(),
            pid: 42,
            cache_observed_at_ms: Some(900),
            authoritative_observed_at_ms: 1_000,
        },
        DiagEvent::SidebarHostUnavailable {
            cause: SidebarHostUnavailableCause::Rejected,
            reason: "capacity".to_owned(),
            attached_ms: None,
            retry_ms: 1_000,
        },
        DiagEvent::SupervisorPaneGone {
            pane_id: "tmux:%11".to_owned(),
        },
    ];
    let error = [
        ghost_bind(),
        DiagEvent::RendererPanic {
            message: "boom".to_owned(),
            backtrace: None,
        },
    ];

    for (events, severity) in [
        (info.as_slice(), DiagSeverity::Info),
        (warn.as_slice(), DiagSeverity::Warn),
        (error.as_slice(), DiagSeverity::Error),
    ] {
        for event in events {
            assert_eq!(event.severity(), severity, "{event:?}");
        }
    }
}

#[test]
fn scoped_bind_records_partition_agent_and_paths_not_error_text() {
    for kind in ["scoped_bind_restored", "scoped_bind_restore_failed"] {
        let mut wire = serde_json::json!({
            "kind": kind, "agent_kind": "claude", "agent_name": "worker",
            "paths": ["/home/user/.gitconfig"],
        });
        if kind == "scoped_bind_restore_failed" {
            wire["error"] = "mount: permission denied".into();
        }
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(
            decoded.is_ok(),
            "repair diagnostics must decode: {decoded:?}"
        );
        let event = decoded.unwrap();
        assert!(event.summary().contains("worker"));
        assert!(event.summary().contains("/home/user/.gitconfig"));
        for (field, value) in [
            ("agent_kind", serde_json::json!("codex")),
            ("agent_name", serde_json::json!("other")),
            ("paths", serde_json::json!(["/home/user/.ssh"])),
        ] {
            let mut other = wire.clone();
            other[field] = value;
            let other = serde_json::from_value::<DiagEvent>(other).unwrap();
            assert_ne!(event.identity_key(), other.identity_key(), "{field}");
        }
        if kind == "scoped_bind_restore_failed" {
            assert!(event.summary().contains("permission denied"));
            wire["error"] = "helper timed out".into();
            let other = serde_json::from_value::<DiagEvent>(wire).unwrap();
            assert_eq!(event.identity_key(), other.identity_key());
        }
    }
}

#[test]
fn account_link_maintenance_keeps_wire_evidence_and_partitions_by_login() {
    let wire = serde_json::json!({
        "kind": "account_links_maintained", "login": "claude@work",
        "account_home": "/accounts/work", "removed": ["policy-limits.json", "state.tmp"],
        "aside_dir": "/accounts/work/.rimz-aside/stamp",
        "set_aside": ["history.jsonl", "other-state"], "repeated": ["history.jsonl"],
    });
    let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
    assert!(
        decoded.is_ok(),
        "account-link upkeep must decode: {decoded:?}"
    );
    let event = decoded.unwrap();
    assert_eq!(serde_json::to_value(&event).unwrap(), wire);
    assert_eq!(event.kind_name(), "account_links_maintained");
    assert_eq!(event.identity_key(), "account_links_maintained:claude@work");
    assert_eq!(event.family_key(), event.identity_key());
    assert!(event.evidence_refs().is_empty());
    let mut other = wire;
    other["login"] = "claude@personal".into();
    assert_ne!(
        event.identity_key(),
        serde_json::from_value::<DiagEvent>(other)
            .unwrap()
            .identity_key()
    );
    let summary = event.summary();
    for text in [
        "claude@work",
        "policy-limits.json",
        "state.tmp",
        "history.jsonl",
        "other-state",
        "/accounts/work/.rimz-aside/stamp",
        "repeated",
    ] {
        assert!(summary.contains(text), "{summary}");
    }
}

#[test]
fn model_catalog_failure_keeps_wire_evidence_and_partitions_by_login() {
    let failure = |login, alias: &str, rung| DiagEvent::ModelCatalogRefreshFailed {
        agent_kind: AgentKind::new_unchecked("codex"),
        login,
        alias: alias.into(),
        rung,
        reason: "broker: offline".into(),
    };
    let login = crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("codex")).key();
    let cached = failure(login.clone(), "sol", ModelCatalogFallback::CachedCatalog);
    let baked = failure(login.clone(), "astra", ModelCatalogFallback::Baked);
    assert_eq!(
        cached.identity_key(),
        "model_catalog_refresh_failed:codex:codex@default"
    );
    assert_eq!(cached.identity_key(), baked.identity_key());
    let mut other = login;
    other.name = "work".parse().unwrap();
    assert_ne!(
        cached.identity_key(),
        failure(other, "sol", ModelCatalogFallback::CachedCatalog).identity_key()
    );
    let wire = serde_json::to_value(&cached).unwrap();
    assert_eq!(wire["kind"], "model_catalog_refresh_failed");
    assert_eq!(wire["rung"], "cached_catalog");
    assert_eq!(wire["reason"], "broker: offline");
    assert_eq!(serde_json::from_value::<DiagEvent>(wire).unwrap(), cached);
    assert!(cached.summary().contains("sol"));
    assert!(cached.summary().contains("broker: offline"));
}

#[test]
fn sidebar_width_trace_round_trips() {
    let event = DiagEvent::SidebarWidthIntent {
        trigger: SidebarWidthIntentTrigger::Wider,
        own_cols: 30,
        base_cols: 40,
        view_cols: 200,
        step_cols: Some(10),
        step_exact: false,
        target_cols: Some(50),
        verdict: SidebarWidthIntentVerdict::Accepted,
    };

    let encoded = serde_json::to_value(&event).expect("encode width intent");
    assert_eq!(encoded["kind"], "sidebar_width_intent");
    assert_eq!(encoded["view_cols"], 200);
    assert_eq!(encoded["target_cols"], 50);
    assert_eq!(
        serde_json::from_value::<DiagEvent>(encoded).expect("decode width intent"),
        event
    );

    let structural = DiagEvent::SidebarWidthIntent {
        trigger: SidebarWidthIntentTrigger::MouseAdopt,
        own_cols: 83,
        base_cols: 50,
        view_cols: 200,
        step_cols: Some(10),
        step_exact: false,
        target_cols: Some(50),
        verdict: SidebarWidthIntentVerdict::RejectedStructural,
    };
    let encoded = serde_json::to_value(&structural).expect("encode structural rejection");
    assert_eq!(encoded["kind"], "sidebar_width_intent");
    assert_eq!(encoded["trigger"], "mouse-adopt");
    assert_eq!(encoded["verdict"], "rejected-structural");
    assert_eq!(
        structural.identity_key(),
        "sidebar_width_intent:mouse-adopt:50:Some(50):rejected-structural"
    );
    assert!(structural.summary().contains("rejected-structural"));
    assert_eq!(
        serde_json::from_value::<DiagEvent>(encoded).expect("decode structural rejection"),
        structural
    );
}

#[test]
fn work_pane_boundary_move_round_trips_and_keys_by_tab() {
    let event = DiagEvent::WorkPaneBoundaryMoved {
        view_id: ViewId::new_unchecked("tab_3"),
        view_cols: 213,
        moves: vec![WorkPaneBoundaryMove {
            pane: pane("terminal_2"),
            from_x: 55,
            from_cols: 79,
            to_x: 55,
            to_cols: 47,
        }],
    };

    let encoded = serde_json::to_value(&event).expect("encode boundary move");
    assert_eq!(encoded["kind"], "work_pane_boundary_moved");
    assert_eq!(encoded["moves"][0]["to_cols"], 47);
    assert_eq!(event.identity_key(), "work_pane_boundary_moved:tab_3");
    assert_eq!(
        serde_json::from_value::<DiagEvent>(encoded).expect("decode boundary move"),
        event,
    );
}

#[test]
fn orphan_reap_events_keep_their_evidence_on_the_wire() {
    let reaped = DiagEvent::SidebarOrphanReaped {
        pane_id: "zellij:terminal_5".to_owned(),
        pid: 42,
        first_confirmed_at_ms: 1_000,
        second_confirmed_at_ms: 1_500,
        sigkilled: true,
    };
    let divergence = DiagEvent::PaneCacheDivergence {
        pane_id: "zellij:terminal_5".to_owned(),
        pid: 42,
        cache_observed_at_ms: None,
        authoritative_observed_at_ms: 1_000,
    };
    let subagent = DiagEvent::SubagentOrphanReaped {
        agent_kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("child"),
        parent_agent_id: AgentSessionId::from("parent"),
        orphaned_at_ms: 900,
    };
    let subagent_failure = DiagEvent::SubagentOrphanRepairFailed {
        agent_kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("child"),
        parent_agent_id: AgentSessionId::from("parent"),
        orphaned_at_ms: 900,
        error: "pane close failed".to_owned(),
    };
    let digest = DiagEvent::SubagentDigestBackstopped {
        parent_agent_id: AgentSessionId::from("parent"),
        message_id: MessageId::new(),
    };

    let reaped_json = serde_json::to_value(&reaped).expect("encode orphan reap");
    assert_eq!(reaped_json["kind"], "sidebar_orphan_reaped");
    assert_eq!(reaped_json["sigkilled"], true);
    assert_eq!(
        serde_json::from_value::<DiagEvent>(reaped_json).expect("decode orphan reap"),
        reaped
    );
    let subagent_json = serde_json::to_value(&subagent).expect("encode subagent orphan reap");
    assert_eq!(subagent_json["kind"], "subagent_orphan_reaped");
    assert_eq!(subagent.severity(), DiagSeverity::Warn);
    assert_eq!(
        serde_json::from_value::<DiagEvent>(subagent_json).expect("decode subagent orphan reap"),
        subagent
    );
    let digest_json = serde_json::to_value(&digest).expect("encode digest backstop");
    assert_eq!(digest_json["kind"], "subagent_digest_backstopped");
    assert_eq!(digest.severity(), DiagSeverity::Info);
    assert_eq!(
        serde_json::from_value::<DiagEvent>(digest_json).expect("decode digest backstop"),
        digest
    );
    let failure_json =
        serde_json::to_value(&subagent_failure).expect("encode subagent orphan repair failure");
    assert_eq!(failure_json["kind"], "subagent_orphan_repair_failed");
    assert_eq!(subagent_failure.severity(), DiagSeverity::Warn);
    assert_eq!(
        serde_json::from_value::<DiagEvent>(failure_json)
            .expect("decode subagent orphan repair failure"),
        subagent_failure
    );

    let divergence_json = serde_json::to_value(&divergence).expect("encode divergence");
    assert_eq!(divergence_json["kind"], "pane_cache_divergence");
    assert!(divergence_json.get("cache_observed_at_ms").is_none());
    assert_eq!(
        serde_json::from_value::<DiagEvent>(divergence_json).expect("decode divergence"),
        divergence
    );

    let withheld_tokens = DiagEvent::SoftCompactReminderWithheld {
        agent_kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("sess-1"),
        agent_name: Some("scout".to_owned()),
        compaction_count: 2,
        low_water_tokens: Some(150_000),
        low_water_pct: None,
        threshold: "100000 tokens".to_owned(),
    };
    let withheld_json = serde_json::to_value(&withheld_tokens).expect("encode withheld");
    assert_eq!(withheld_json["kind"], "soft_compact_reminder_withheld");
    assert_eq!(withheld_tokens.severity(), DiagSeverity::Info);
    assert!(withheld_json.get("low_water_pct").is_none());
    assert_eq!(
        serde_json::from_value::<DiagEvent>(withheld_json).expect("decode withheld"),
        withheld_tokens
    );
    assert!(withheld_tokens.summary().contains("@scout"));
    assert!(withheld_tokens.summary().contains("#2"));
    assert!(withheld_tokens.summary().contains("150000 tokens"));
    assert!(withheld_tokens.summary().contains("100000 tokens"));

    let withheld_none = DiagEvent::SoftCompactReminderWithheld {
        agent_kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("sess-2"),
        agent_name: None,
        compaction_count: 1,
        low_water_tokens: None,
        low_water_pct: None,
        threshold: "70%".to_owned(),
    };
    let none_json = serde_json::to_value(&withheld_none).expect("encode withheld none");
    assert!(none_json.get("agent_name").is_none());
    assert!(none_json.get("low_water_tokens").is_none());
    assert!(none_json.get("low_water_pct").is_none());
    assert_eq!(
        serde_json::from_value::<DiagEvent>(none_json).expect("decode withheld none"),
        withheld_none
    );
    assert!(withheld_none.summary().contains("codex:sess-2"));
    assert!(withheld_none.summary().contains("low-water none"));
    assert_ne!(withheld_tokens.identity_key(), withheld_none.identity_key());
}

#[test]
fn identity_keys_partition_episodes_and_subjects() {
    let key = |event: DiagEvent| event.identity_key();
    let health_active = key(health_alert(10, None));
    let health_recovered = key(health_alert(10, Some(500)));
    assert_ne!(health_active, health_recovered);
    assert_ne!(health_active, key(health_alert(20, None)));
    assert_eq!(
        health_recovered,
        key(health_alert(10, Some(900))),
        "recovery duration is payload, not episode identity"
    );
    assert_eq!(
        key(link_alert(LinkTier::Bad, Some(800), 40, 10, None)),
        key(link_alert(LinkTier::Bad, Some(200), 4, 10, None)),
        "link measurements do not split one tier episode"
    );
    assert_ne!(
        key(link_alert(LinkTier::Bad, Some(800), 40, 10, None)),
        key(link_alert(LinkTier::Good, Some(42), 0, 10, Some(500)))
    );
    assert_ne!(
        key(tick_budget_breach(TickLoop::Fetch, 10, None)),
        key(tick_budget_breach(TickLoop::Fetch, 10, Some(500)))
    );
    assert_ne!(
        key(tick_budget_breach(TickLoop::Fetch, 10, None)),
        key(tick_budget_breach(TickLoop::CacheRefresh, 10, None))
    );
    assert_ne!(
        key(DiagEvent::DuplicatePaneId {
            pane_id: pane("terminal_1")
        }),
        key(DiagEvent::DuplicatePaneId {
            pane_id: pane("terminal_2")
        })
    );
    let conflict = |session, conflicting_pane| {
        key(DiagEvent::RowConflict {
            agent_kind: AgentKind::new_unchecked("claude"),
            agent_session_id: AgentSessionId::from(session),
            bound_pane: pane("terminal_1"),
            conflicting_pane: pane(conflicting_pane),
        })
    };
    assert_ne!(
        conflict("sess-1", "terminal_2"),
        conflict("sess-2", "terminal_2")
    );
    assert_ne!(
        conflict("sess-1", "terminal_2"),
        conflict("sess-1", "terminal_3")
    );
    assert_ne!(
        key(hosted_carry(HostedCarryDropReason::ProbeReportsAbsent)),
        key(hosted_carry(HostedCarryDropReason::ForegroundKindMismatch))
    );
    assert_ne!(
        key(local_bind_rejected(
            LocalSessionBindRejectReason::NoEvidence
        )),
        key(local_bind_rejected(
            LocalSessionBindRejectReason::StaleLaunchClock
        ))
    );
    assert_ne!(
        key(local_bind_rejected(
            LocalSessionBindRejectReason::PaneReserved
        )),
        key(ghost_bind())
    );
    let host_unavailable = |cause, reason: &str, retry_ms| {
        key(DiagEvent::SidebarHostUnavailable {
            cause,
            reason: reason.to_owned(),
            attached_ms: None,
            retry_ms,
        })
    };
    assert_eq!(
        host_unavailable(SidebarHostUnavailableCause::Rejected, "capacity", 1_000),
        host_unavailable(SidebarHostUnavailableCause::Rejected, "capacity", 2_000),
        "retry timing does not split one host-unavailable identity"
    );
    assert_ne!(
        host_unavailable(SidebarHostUnavailableCause::Rejected, "capacity", 1_000),
        host_unavailable(SidebarHostUnavailableCause::Lost, "", 1_000)
    );
    assert_ne!(
        key(DiagEvent::SupervisorPaneGone {
            pane_id: "tmux:%11".to_owned(),
        }),
        key(DiagEvent::SupervisorPaneGone {
            pane_id: "tmux:%12".to_owned(),
        })
    );
    assert_ne!(
        key(DiagEvent::RendererExit {
            cause: RendererExitCause::SelfCloseEmptyTab
        }),
        key(DiagEvent::RendererExit {
            cause: RendererExitCause::DegradedGaveUp
        })
    );
}

#[test]
fn representative_events_keep_json_wire_shape() {
    for cause in [
        "no_room_clamp",
        "hold_expired",
        "banner_toggled",
        "selection_changed",
        "height_above_changed",
    ] {
        let wire = serde_json::json!({
            "kind": "frame_anomaly",
            "anomaly": {"detector": "clicked_row_displaced", "row_id": "a", "from_y": -1, "to_y": null, "dt_ms": 120, "cause": cause},
            "window_ms": 5000,
            "frame": frame_stamp(13_000),
            "events_recent": {"pane_closed": [], "pane_opened": []},
            "gate_reject_streak": 0, "health_failure_streak": 0, "dropped_msgs": 0
        });
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone());
        assert!(
            decoded.is_ok(),
            "clicked-row diagnostic must decode: {decoded:?}"
        );
        let decoded = decoded.unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
        let DiagEvent::FrameAnomaly { anomaly, .. } = &decoded else {
            unreachable!()
        };
        assert_eq!(anomaly.key(), "clicked_row_displaced");
        assert_eq!(
            anomaly.subject().as_deref(),
            Some(format!("a:{cause}").as_str())
        );
        assert!(decoded.summary().contains(&format!("a:{cause}")));
    }
    let rows = [
        (
            r#"{"kind":"frame_rejected","reason":{"reason":"empty"},"prior_pane_count":2,"fresh_pane_count":0,"frames_ref":"frame.1.0.frame_rejected.json"}"#,
            frame_rejected(Some("frame.1.0.frame_rejected.json")),
        ),
        (
            r#"{"kind":"hosted_carry_dropped","pane_id":"zellij:terminal_5","agent_kind":"codex","reason":"foreground_kind_mismatch"}"#,
            hosted_carry(HostedCarryDropReason::ForegroundKindMismatch),
        ),
        (
            r#"{"kind":"local_session_bind_rejected","agent_kind":"codex","agent_session_id":"sess-old","pane_id":"zellij:terminal_5","reason":"stale_launch_clock"}"#,
            local_bind_rejected(LocalSessionBindRejectReason::StaleLaunchClock),
        ),
        (
            r#"{"kind":"ghost_session_bind","agent_kind":"codex","agent_session_id":"sess-old","pane_id":"zellij:terminal_5"}"#,
            ghost_bind(),
        ),
        (
            r#"{"kind":"renderer_exit","cause":"self_close_empty_tab"}"#,
            DiagEvent::RendererExit {
                cause: RendererExitCause::SelfCloseEmptyTab,
            },
        ),
        (
            r#"{"kind":"frame_anomaly","anomaly":{"detector":"aggregate_oscillation","aggregate":{"aggregate":"provider_spend","login":"claude@default"},"from":"1234","via":"0","back":"1234","span_ms":7000,"pulled_via":"0"},"frame":{"produced_at_ms":13000,"rows":2,"agents":2,"processes":0,"pulled_rows":2,"pulled_panes_produced_at_ms":13000},"events_recent":{"pane_closed":[],"pane_opened":[]},"gate_reject_streak":0,"health_failure_streak":0,"dropped_msgs":0}"#,
            DiagEvent::FrameAnomaly {
                anomaly: AnomalyKind::AggregateOscillation {
                    aggregate: AggregateKey::ProviderSpend {
                        login: "claude@default".parse().unwrap(),
                    },
                    from: "1234".to_owned(),
                    via: "0".to_owned(),
                    back: "1234".to_owned(),
                    span_ms: 7_000,
                    pulled_via: Some("0".to_owned()),
                },
                window_ms: None,
                frame: frame_stamp(13_000),
                events_recent: EventsSig::default(),
                gate_reject_streak: 0,
                health_failure_streak: 0,
                dropped_msgs: 0,
            },
        ),
        (
            r#"{"kind":"frame_anomaly","anomaly":{"detector":"value_oscillation","row_id":"a","field":"status","from":"running","via":"waiting","span_ms":1000},"frame":{"produced_at_ms":13000,"rows":2,"agents":2,"processes":0,"pulled_rows":2,"pulled_panes_produced_at_ms":13000},"events_recent":{"pane_closed":[],"pane_opened":[]},"gate_reject_streak":0,"health_failure_streak":0,"dropped_msgs":0}"#,
            DiagEvent::FrameAnomaly {
                anomaly: AnomalyKind::ValueOscillation {
                    row_id: "a".to_owned(),
                    field: WatchedField::Status,
                    from: "running".to_owned(),
                    via: "waiting".to_owned(),
                    span_ms: 1_000,
                },
                window_ms: None,
                frame: frame_stamp(13_000),
                events_recent: EventsSig::default(),
                gate_reject_streak: 0,
                health_failure_streak: 0,
                dropped_msgs: 0,
            },
        ),
        (
            r#"{"kind":"sidebar_view_repair_failed","view":"@12","step":"cleanup_kill","pane":"tmux:%88","error":"kill-pane failed"}"#,
            DiagEvent::SidebarViewRepairFailed {
                view: "@12".to_owned(),
                step: SidebarRepairStep::CleanupKill,
                pane: Some(PaneId::from_parts(MuxName::Tmux, "%88")),
                error: "kill-pane failed".to_owned(),
            },
        ),
    ];

    for (wire, expected) in rows {
        let value: serde_json::Value = serde_json::from_str(wire).expect("valid fixture");
        let decoded: DiagEvent = serde_json::from_value(value.clone()).expect("decode");

        assert_eq!(decoded, expected);
        assert_eq!(serde_json::to_value(&decoded).expect("encode"), value);
    }
}

#[test]
fn provider_mana_identity_prefers_scope_and_keeps_legacy_duration_wire() {
    let build = AggregateKey::ProviderMana {
        login: "plugin@default".parse().unwrap(),
        scope_id: Some("build_minutes".to_owned()),
        duration_mins: None,
    };
    let deployment = AggregateKey::ProviderMana {
        login: "plugin@default".parse().unwrap(),
        scope_id: Some("deployments".to_owned()),
        duration_mins: None,
    };
    assert_ne!(build.identity(), deployment.identity());
    assert_eq!(
        build.identity(),
        "provider_mana:plugin@default:scope:build_minutes"
    );

    let legacy: AggregateKey = serde_json::from_value(serde_json::json!({
        "aggregate": "provider_mana",
        "login": "codex@default",
        "duration_mins": 300
    }))
    .unwrap();
    assert_eq!(legacy.identity(), "provider_mana:codex@default:300");
}

#[test]
fn pane_drop_evidence_defaults_for_legacy_records() {
    let drop: DiagEvent = serde_json::from_value(serde_json::json!({
        "kind": "pane_count_drop",
        "prior": 3,
        "new": 1,
        "removed": ["zellij:terminal_1", "zellij:terminal_2"],
        "added": []
    }))
    .unwrap();
    assert!(matches!(
        drop,
        DiagEvent::PaneCountDrop { evidence: None, .. }
    ));
}

#[test]
fn summary_includes_frame_ref_and_tick_work() {
    let rejected = DiagEvent::FrameRejected {
        reason: FrameRejectReason::MissingOwnPane,
        prior_pane_count: 3,
        fresh_pane_count: 2,
        frames_ref: Some("frame.42.0.frame_rejected.json".to_owned()),
    }
    .summary();
    assert!(rejected.contains("frame.42.0.frame_rejected.json"));

    let tick = DiagEvent::TickBudgetBreach {
        tick_loop: TickLoop::Fetch,
        over_ticks: 5,
        last_wall_ms: 900,
        last_mux_wait_ms: 250,
        last_fold_bytes: 1_024,
        last_spawns: 1,
        wall_ms: 1_500,
        mux_wait_ms: 900,
        fold_bytes: 300_000,
        spawns: 40,
        budget_wall_ms: 1_000,
        budget_mux_wait_ms: 5_000,
        budget_fold_bytes: 262_144,
        budget_spawns: 32,
        since_ms: 10,
        recovered_after_ms: None,
        spawns_by_step: BTreeMap::new(),
        wall_ms_by_step: BTreeMap::new(),
    }
    .summary();
    assert!(tick.contains("last 900ms (250ms mux)/1024B/1 spawns"));
    assert!(tick.contains("worst 1500ms (900ms mux)/300000B/40 spawns"));
}

#[test]
fn summary_describes_renderer_exit_without_cleanly_label() {
    assert_eq!(
        DiagEvent::RendererExit {
            cause: RendererExitCause::SelfCloseEmptyTab,
        }
        .summary(),
        "renderer exited: self_close_empty_tab"
    );
    assert_eq!(
        serde_json::from_str::<DiagEvent>(
            r#"{"kind":"renderer_exit","cause":"degraded_gave_up"}"#,
        )
        .unwrap()
        .summary(),
        "renderer exited: degraded_gave_up"
    );
}

#[test]
fn summary_attributes_row_presence_gap_at_missing_edge() {
    let row_flap = |gap_evidence| DiagEvent::FrameAnomaly {
        anomaly: AnomalyKind::RowPresenceFlap {
            row_id: "agent:a".to_owned(),
            pane_id: Some("zellij:terminal_1".to_owned()),
            gone_at_ms: 10,
            back_at_ms: 25,
            gap_evidence,
        },
        window_ms: Some(10_000),
        frame: FrameStamp {
            produced_at_ms: Some(8),
            rows: 2,
            agents: 2,
            processes: 0,
            pulled_rows: Some(2),
            pulled_panes_produced_at_ms: Some(8),
        },
        events_recent: EventsSig::default(),
        gate_reject_streak: 0,
        health_failure_streak: 0,
        dropped_msgs: 0,
    };

    assert_eq!(
        row_flap(None).summary(),
        "observed row_presence_flap on agent:a"
    );
    assert_eq!(
        row_flap(Some(RowPresenceGapEvidence {
            frame: FrameStamp {
                produced_at_ms: Some(7),
                rows: 1,
                agents: 1,
                processes: 0,
                pulled_rows: Some(2),
                pulled_panes_produced_at_ms: Some(7),
            },
            pulled_row_present: true,
            pulled_pane_present: Some(true),
        }))
        .summary(),
        "observed row_presence_flap on agent:a; gap 15ms; pulled row present=true; pulled pane present=true"
    );
}

#[test]
fn lost_terminal_input_is_its_own_host_unavailable_cause_on_the_wire() {
    let event = DiagEvent::SidebarHostUnavailable {
        cause: SidebarHostUnavailableCause::InputLost,
        reason: String::new(),
        attached_ms: Some(1_500),
        retry_ms: 1_000,
    };
    let wire = serde_json::to_value(&event).unwrap();
    assert_eq!(wire["cause"], "input_lost");
    let decoded = serde_json::from_value::<DiagEvent>(wire).unwrap();
    assert_eq!(decoded.identity_key(), event.identity_key());
    assert_ne!(
        event.identity_key(),
        DiagEvent::SidebarHostUnavailable {
            cause: SidebarHostUnavailableCause::Lost,
            reason: String::new(),
            attached_ms: Some(1_500),
            retry_ms: 1_000,
        }
        .identity_key()
    );
}

#[test]
fn sidebar_key_failures_round_trip_with_action_target_and_chip_summary() {
    for (action_wire, action, target, expected_summary) in [
        (
            "reopen",
            SidebarKeyAction::Reopen,
            Some("@coder"),
            "sidebar key failed: reopen @coder: parent ended",
        ),
        (
            "new_agent",
            SidebarKeyAction::NewAgent,
            None,
            "sidebar key failed: new agent: no client attached",
        ),
        (
            "focus",
            SidebarKeyAction::Focus,
            Some("zsh"),
            "sidebar key failed: focus zsh: target disappeared",
        ),
    ] {
        let error = expected_summary.rsplit_once(": ").unwrap().1;
        let mut wire = serde_json::json!({
            "kind": "sidebar_key_failed",
            "action": action_wire,
            "error": error,
        });
        if let Some(target) = target {
            wire["target"] = target.into();
        }
        let decoded = serde_json::from_value::<DiagEvent>(wire.clone()).expect("decode key fail");
        assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
        assert_eq!(decoded.severity(), DiagSeverity::Warn);
        assert_eq!(decoded.kind_name(), "sidebar_key_failed");
        assert_eq!(decoded.family(), "sidebar_key_failed");
        assert_eq!(decoded.summary(), expected_summary);
        assert!(matches!(
            &decoded,
            DiagEvent::SidebarKeyFailed { action: got, .. } if *got == action
        ));
        let mut other_error = wire.clone();
        other_error["error"] = "different error".into();
        let other = serde_json::from_value::<DiagEvent>(other_error).unwrap();
        assert_ne!(decoded.identity_key(), other.identity_key());
        let mut other_target = wire;
        other_target["target"] = "@other".into();
        let other = serde_json::from_value::<DiagEvent>(other_target).unwrap();
        assert_ne!(decoded.identity_key(), other.identity_key());
    }
}

#[test]
fn upload_failures_round_trip_as_warnings_with_upload_failed_summary() {
    let wire = serde_json::json!({
        "kind": "upload_failed",
        "reason": "5 B is over the 4 B upload limit (paste_max)",
    });
    let decoded = serde_json::from_value::<DiagEvent>(wire.clone()).expect("decode upload fail");
    assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
    assert_eq!(decoded.severity(), DiagSeverity::Warn);
    assert_eq!(decoded.kind_name(), "upload_failed");
    assert_eq!(decoded.family(), "upload_failed");
    assert_eq!(
        decoded.summary(),
        "upload failed: 5 B is over the 4 B upload limit (paste_max)"
    );
    let other = DiagEvent::UploadFailed {
        reason: "disk full".into(),
    };
    assert_ne!(decoded.identity_key(), other.identity_key());
}

#[test]
fn legacy_agent_override_discarded_round_trips_as_info_and_keys_per_agent() {
    let wire = serde_json::json!({
        "kind": "legacy_agent_override_discarded",
        "agent_kind": "claude",
        "agent_id": "sess-1",
        "agent_name": "bright-otter",
        "discarded": "reviewer",
    });
    let decoded = serde_json::from_value::<DiagEvent>(wire.clone()).expect("decode discard event");
    assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
    assert_eq!(decoded.severity(), DiagSeverity::Info);
    assert_eq!(decoded.kind_name(), "legacy_agent_override_discarded");
    assert_eq!(decoded.family(), "legacy_agent_override_discarded");
    assert!(decoded.summary().contains("bright-otter"));
    assert!(decoded.summary().contains("reviewer"));

    let other_agent = DiagEvent::LegacyAgentOverrideDiscarded {
        agent_kind: AgentKind::new_unchecked("claude"),
        agent_id: Some("sess-2".into()),
        agent_name: Some("quiet-fox".into()),
        discarded: "reviewer".into(),
    };
    assert_ne!(
        decoded.identity_key(),
        other_agent.identity_key(),
        "distinct legacy agents discarding the same profile name must not suppress one another"
    );
}

#[test]
fn loop_project_tasks_failed_round_trips_as_warning_for_refused_rows_and_load_errors() {
    let refused_wire = serde_json::json!({
        "kind": "loop_project_tasks_failed",
        "project_root": "/repo",
        "refused_rows": {
            "bad-row": "task `bad-row` must repeat"
        },
    });
    let refused =
        serde_json::from_value::<DiagEvent>(refused_wire.clone()).expect("decode refused rows");
    assert_eq!(serde_json::to_value(&refused).unwrap(), refused_wire);
    assert_eq!(refused.severity(), DiagSeverity::Warn);
    assert_eq!(refused.kind_name(), "loop_project_tasks_failed");
    assert_eq!(refused.family(), "loop_project_tasks_failed");
    assert!(refused.summary().contains("/repo"), "{}", refused.summary());
    assert!(
        refused.summary().contains("bad-row") && refused.summary().contains("must repeat"),
        "{}",
        refused.summary()
    );

    let load_wire = serde_json::json!({
        "kind": "loop_project_tasks_failed",
        "project_root": "/repo",
        "load_error": "invalid TOML",
    });
    let load = serde_json::from_value::<DiagEvent>(load_wire.clone()).expect("decode load error");
    assert_eq!(serde_json::to_value(&load).unwrap(), load_wire);
    assert_eq!(load.severity(), DiagSeverity::Warn);
    assert_eq!(load.kind_name(), "loop_project_tasks_failed");
    assert_eq!(load.family(), "loop_project_tasks_failed");
    assert!(
        load.summary().contains("/repo") && load.summary().contains("invalid TOML"),
        "{}",
        load.summary()
    );
    assert_ne!(refused.identity_key(), load.identity_key());

    let other_root = DiagEvent::LoopProjectTasksFailed {
        project_root: PathBuf::from("/other"),
        load_error: Some("invalid TOML".into()),
        refused_rows: BTreeMap::new(),
    };
    assert_ne!(load.identity_key(), other_root.identity_key());
}

#[test]
fn loop_project_tasks_failed_summary_escapes_control_chars_and_newlines() {
    let event = DiagEvent::LoopProjectTasksFailed {
        project_root: PathBuf::from("/repo"),
        load_error: Some("bad\u{1b}[31m\nFORGED".into()),
        refused_rows: BTreeMap::from([("x\u{1b}[2J\nFAKE".into(), "reason\u{1b}[2J\nLINE".into())]),
    };
    let summary = event.summary();
    assert!(!summary.contains('\u{1b}'), "raw ESC leaked: {summary:?}");
    assert!(!summary.contains('\n'), "raw newline leaked: {summary:?}");
    assert!(
        summary.contains(r"refused `x\u{1b}[2J\nFAKE`: reason\u{1b}[2J\nLINE"),
        "{summary}"
    );
    assert!(
        summary.contains(r"load failed: bad\u{1b}[31m\nFORGED"),
        "{summary}"
    );
}

#[test]
fn each_occurrence_kinds_skip_the_identity_limit() {
    for wire in [
        r#"{"kind":"client_reaped","killed_pids":[],"settled":true,"timed_out":false}"#,
        r#"{"kind":"client_reattached","attempt":1,"exit_code":1,"elapsed_ms":1,"zellij_version":"0.43.0"}"#,
        r#"{"kind":"fetch_cycle_stats","interval_ms":1,"cycles":1,"content_reductions":1,"unchanged_reductions":1,"fold_ms":1,"backstop_cycles":1,"deadline_cycles":1,"normal_request_cycles":1,"fresh_panes_request_cycles":1,"hard_refresh_request_cycles":1,"unwatched_cycles":1}"#,
        r#"{"kind":"health_alert","reason":"stale","since_ms":1}"#,
        r#"{"kind":"hidden_views_fitted","trigger":"sweep","target_cols":1,"target_rows":1,"fitted":1,"failed":0}"#,
        r#"{"kind":"renderer_exit","cause":"self_close_empty_tab"}"#,
        r#"{"kind":"renderer_panic","message":"boom"}"#,
        r#"{"kind":"sidebar_width_intent","trigger":"wider","own_cols":1,"base_cols":1,"step_exact":true,"verdict":"accepted"}"#,
        r#"{"kind":"sidebar_width_nudge","trigger":"retarget","from_cols":1,"target_cols":2}"#,
        r#"{"kind":"sidebar_width_settle","settled_cols":1,"outcome":"reached-tolerance"}"#,
        r#"{"kind":"topology_write_rejected","plugin_id":1,"loaded_at_ms":1,"accepted_plugin_id":2,"accepted_loaded_at_ms":2,"rejected_count":1}"#,
    ] {
        let event: DiagEvent = serde_json::from_str(wire).unwrap();
        assert!(event.skips_identity_limit(), "{wire}");
    }
}
