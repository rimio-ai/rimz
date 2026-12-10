use std::collections::BTreeSet;

use serde_json::json;

use super::*;
use crate::agents::registry::BUILTINS;
use crate::agents::samples;

fn is_valid_snake_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.starts_with('_') || slug.ends_with('_') || slug.contains("__") {
        return false;
    }
    let words: Vec<&str> = slug.split('_').collect();
    words.len() <= 4
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn validate_except_list(kinds: &[&str]) -> Result<(), String> {
    if kinds.is_empty() {
        return Err("except list must not be empty".to_owned());
    }
    let builtins: BTreeSet<&str> = BUILTINS.iter().map(|def| def.spec().kind).collect();
    let mut seen = BTreeSet::new();
    for kind in kinds {
        if !builtins.contains(kind) {
            return Err(format!("unknown built-in kind `{kind}` in except list"));
        }
        if !seen.insert(*kind) {
            return Err(format!("duplicate kind `{kind}` in except list"));
        }
    }
    Ok(())
}

fn validate_element_classification(
    obs: &ObservationElement,
    registered_scenarios: &BTreeSet<&str>,
) -> Result<(), String> {
    let id = obs.id;
    if obs.check.is_some() && obs.not_replay_provable.is_some() {
        return Err(format!(
            "observation `{id}` cannot carry both `check` and `not_replay_provable`"
        ));
    }
    if obs.check.is_none() && obs.not_replay_provable.is_none() {
        return Err(format!(
            "observation `{id}` must carry a check or `not_replay_provable`"
        ));
    }
    if let Some(check) = obs.check {
        if !is_valid_snake_slug(check.scenario) {
            return Err(format!(
                "check scenario `{}` on `{id}` must be snake_case (<= 4 words)",
                check.scenario
            ));
        }
        if !registered_scenarios.contains(check.scenario) {
            return Err(format!(
                "check scenario `{}` on `{id}` is missing from samples::SCENARIOS",
                check.scenario
            ));
        }
        if !matches!(obs.area, Area::Asks | Area::Subagents | Area::Control)
            && check.witnesses.is_empty()
        {
            return Err(format!(
                "{:?} observation `{id}` cannot use empty witnesses",
                obs.area
            ));
        }
        for witness in check.witnesses {
            if let CheckWitness::StatusIn(statuses) = witness {
                if statuses.is_empty() {
                    return Err(format!("observation `{id}` has empty `StatusIn` witness"));
                }
                for (idx, status) in statuses.iter().enumerate() {
                    if statuses[..idx].contains(status) {
                        return Err(format!(
                            "observation `{id}` has duplicate status {status:?} in `StatusIn`"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn catalog_integrity_holds() {
    let all = elements();
    let mut seen_ids = BTreeSet::new();
    let mut seen_rows = BTreeSet::new();
    let mut used_scenarios = BTreeSet::new();
    let mut used_unsupported_reasons = BTreeSet::new();
    let mut used_not_replay_reasons = BTreeSet::new();

    let area_ids: BTreeSet<&str> = Area::ALL.into_iter().map(Area::id).collect();
    let family_ids: BTreeSet<&str> = ActionFamily::ALL
        .into_iter()
        .map(ActionFamily::id)
        .collect();
    assert!(
        area_ids.is_disjoint(&family_ids),
        "area ids and action family ids must stay disjoint"
    );

    let mut registered_scenarios = BTreeSet::new();
    for spec in samples::SCENARIOS {
        assert!(
            is_valid_snake_slug(spec.slug),
            "scenario slug `{}` must be snake_case (<= 4 words)",
            spec.slug
        );
        assert!(
            registered_scenarios.insert(spec.slug),
            "duplicate scenario slug `{}` in samples::SCENARIOS",
            spec.slug
        );
        assert!(
            !spec.provider_action.trim().is_empty(),
            "scenario `{}` must describe a provider action",
            spec.slug
        );
        assert!(
            !spec.expected_native_events.trim().is_empty(),
            "scenario `{}` must describe expected native events",
            spec.slug
        );
    }

    let corpus_scenarios: BTreeSet<String> = samples::corpus()
        .expect("checked-in sample corpus loads")
        .into_iter()
        .map(|entry| entry.sample.scenario)
        .collect();
    for scenario in &corpus_scenarios {
        assert!(
            registered_scenarios.contains(scenario.as_str()),
            "checked-in corpus scenario `{scenario}` is missing from samples::SCENARIOS"
        );
    }

    let mut last_area_rank = 0usize;
    for element in &all {
        let id = element.id();
        assert!(seen_ids.insert(id), "duplicate catalog element id `{id}`");
        match *element {
            CatalogElement::Observation(obs) => {
                let area_rank = Area::ALL
                    .iter()
                    .position(|area| *area == obs.area)
                    .expect("observation area exists in Area::ALL");
                assert!(
                    area_rank >= last_area_rank,
                    "observation `{id}` area {:?} appears out of Area::ALL order",
                    obs.area
                );
                last_area_rank = area_rank;
                let prefix = format!("{}.", obs.area.id());
                let slug = id
                    .strip_prefix(&prefix)
                    .unwrap_or_else(|| panic!("observation id `{id}` must start with `{prefix}`"));
                assert!(
                    is_valid_snake_slug(slug),
                    "observation id `{id}` slug `{slug}` must be snake_case (<= 4 words)"
                );
                assert!(
                    !obs.row.trim().is_empty(),
                    "observation `{id}` must carry a worksheet row id"
                );
                assert!(
                    seen_rows.insert(obs.row),
                    "duplicate worksheet row id `{}` on `{id}`",
                    obs.row
                );
                assert!(
                    !obs.predicate.trim().is_empty(),
                    "observation `{id}` must describe a predicate"
                );
                match obs.applicability {
                    Applicability::Always => {}
                    Applicability::Except(kinds) => {
                        validate_except_list(kinds)
                            .unwrap_or_else(|err| panic!("observation `{id}`: {err}"));
                    }
                    Applicability::UnlessNoRequestPath => {
                        panic!(
                            "observation `{id}` must not use `unless_no_request_path` applicability"
                        );
                    }
                }
                validate_element_classification(&obs, &registered_scenarios)
                    .unwrap_or_else(|err| panic!("{err}"));
                if let Some(reason) = obs.unsupported_if {
                    used_unsupported_reasons.insert(reason);
                }
                if let Some(reason) = obs.not_replay_provable {
                    used_not_replay_reasons.insert(reason);
                }
                if let Some(check) = obs.check {
                    used_scenarios.insert(check.scenario);
                }
            }
            CatalogElement::Action(action) => {
                let prefix = format!("{}.", action.variant.family().id());
                assert!(
                    id.starts_with(&prefix),
                    "action id `{id}` must start with `{prefix}`"
                );
                assert_eq!(action.applicability, Applicability::UnlessNoRequestPath);
            }
        }
    }

    for scenario in &registered_scenarios {
        assert!(
            used_scenarios.contains(scenario),
            "scenario `{scenario}` in samples::SCENARIOS is unused by OBSERVATION_ELEMENTS"
        );
    }

    let mut seen_reason_ids = BTreeSet::new();
    for reason in ObservationUnsupportedReason::ALL {
        let reason_id = reason.id();
        assert!(
            is_valid_snake_slug(reason_id),
            "unsupported reason id `{reason_id}` must be snake_case (<= 4 words)"
        );
        assert!(
            seen_reason_ids.insert(reason_id),
            "duplicate unsupported reason id `{reason_id}`"
        );
        assert!(
            used_unsupported_reasons.contains(&reason),
            "unsupported reason `{reason_id}` is unused in OBSERVATION_ELEMENTS"
        );
    }

    let mut seen_not_replay_ids = BTreeSet::new();
    for reason in NotReplayProvableReason::ALL {
        let reason_id = reason.id();
        assert!(
            is_valid_snake_slug(reason_id),
            "not-replay-provable reason id `{reason_id}` must be snake_case (<= 4 words)"
        );
        assert!(
            seen_not_replay_ids.insert(reason_id),
            "duplicate not-replay-provable reason id `{reason_id}`"
        );
        assert!(
            used_not_replay_reasons.contains(&reason),
            "not-replay-provable reason `{reason_id}` is unused in OBSERVATION_ELEMENTS"
        );
    }

    let mut usable_seen = BTreeSet::new();
    let mut usable_checked_observations = 0;
    let mut usable_actions = 0;
    for usable_id in USABLE {
        assert!(
            usable_seen.insert(usable_id),
            "duplicate USABLE id `{usable_id}`"
        );
        let element = all
            .iter()
            .find(|element| element.id() == usable_id)
            .unwrap_or_else(|| panic!("USABLE id `{usable_id}` missing from catalog"));
        match element {
            CatalogElement::Observation(obs) => {
                assert!(
                    obs.check.is_some_and(|check| !check.witnesses.is_empty()),
                    "USABLE observation `{usable_id}` must carry a check with witnesses"
                );
                usable_checked_observations += 1;
            }
            CatalogElement::Action(_) => {
                usable_actions += 1;
            }
        }
    }
    assert_eq!(USABLE.len(), 8);
    assert_eq!(usable_checked_observations, 5);
    assert_eq!(usable_actions, 3);
    assert_eq!(
        usable_check_scenarios(),
        vec![
            "turn_starts",
            "turn_ends",
            "permission_waiting",
            "question_waiting",
            "context_fill",
        ]
    );
}

#[test]
fn with_scenario_is_allowed_only_outside_state_and_never_paired_with_not_replay_provable() {
    let registered: BTreeSet<&str> = samples::SCENARIOS.iter().map(|spec| spec.slug).collect();

    let unclassified_non_state = ObservationElement::new(
        "live_figures.unclassified",
        "T0",
        Area::LiveFigures,
        "Non-state element missing both check and not_replay_provable.",
    );
    assert!(
        validate_element_classification(&unclassified_non_state, &registered)
            .unwrap_err()
            .contains("must carry a check or `not_replay_provable`")
    );

    for (id, area, scenario) in [
        ("asks.pending_witness", Area::Asks, "permission_waiting"),
        (
            "subagents.pending_witness",
            Area::Subagents,
            "native_subagent",
        ),
        (
            "control.pending_witness",
            Area::Control,
            "denial_vs_interrupt",
        ),
    ] {
        let allowed = ObservationElement::new(
            id,
            "T1",
            area,
            "Remaining area element awaiting later witness kinds.",
        )
        .with_scenario(scenario);
        assert!(
            validate_element_classification(&allowed, &registered).is_ok(),
            "empty witnesses must stay allowed in {area:?}"
        );
        assert_eq!(allowed.check.unwrap().witnesses, &[]);
    }

    for (id, area, scenario) in [
        ("state.pending_witness", Area::State, "turn_starts"),
        (
            "live_figures.pending_witness",
            Area::LiveFigures,
            "context_fill",
        ),
        ("history.pending_witness", Area::History, "context_fill"),
        ("account.pending_witness", Area::Account, "account_status"),
    ] {
        let disallowed = ObservationElement::new(
            id,
            "T2",
            area,
            "Wired area element must not omit witnesses.",
        )
        .with_scenario(scenario);
        assert!(
            validate_element_classification(&disallowed, &registered)
                .unwrap_err()
                .contains("cannot use empty witnesses"),
            "empty witnesses must be rejected in {area:?}"
        );
    }

    let both = ObservationElement::new(
        "asks.both",
        "T3",
        Area::Asks,
        "Cannot carry both scenario and not_replay_provable.",
    )
    .with_scenario("permission_waiting")
    .not_replay_provable(NotReplayProvableReason::NeedsLiveLaunch);
    assert!(
        validate_element_classification(&both, &registered)
            .unwrap_err()
            .contains("cannot carry both")
    );
}

#[test]
fn catalog_serialization_matches_report_contract() {
    let areas: Vec<serde_json::Value> = Area::ALL
        .into_iter()
        .map(|area| serde_json::to_value(area).unwrap())
        .collect();
    assert_eq!(
        areas,
        vec![
            json!("state"),
            json!("live_figures"),
            json!("history"),
            json!("account"),
            json!("asks"),
            json!("subagents"),
            json!("control"),
            json!("launch"),
        ]
    );

    let turn_starts = *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == "state.turn_starts")
        .expect("state.turn_starts present");
    let checked_status = CatalogElement::Observation(turn_starts);
    assert_eq!(
        serde_json::to_value(checked_status).unwrap(),
        json!({
            "id": "state.turn_starts",
            "row": "S7",
            "area": "state",
            "applicability": "always",
            "kind": "observation",
            "predicate": turn_starts.predicate,
            "check": {
                "scenario": "turn_starts",
                "witnesses": [{"status": "running"}]
            },
            "not_replay_provable": null
        })
    );

    let hand_started = *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == "state.hand_started_session")
        .expect("state.hand_started_session present");
    assert_eq!(
        serde_json::to_value(CatalogElement::Observation(hand_started)).unwrap(),
        json!({
            "id": "state.hand_started_session",
            "row": "S3",
            "area": "state",
            "applicability": "always",
            "kind": "observation",
            "predicate": hand_started.predicate,
            "check": null,
            "not_replay_provable": "needs_live_launch"
        })
    );

    let context_fill = *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == "live_figures.context_fill")
        .expect("live_figures.context_fill present");
    let checked_fill = CatalogElement::Observation(context_fill);
    assert_eq!(
        serde_json::to_value(checked_fill).unwrap(),
        json!({
            "id": "live_figures.context_fill",
            "row": "F1",
            "area": "live_figures",
            "applicability": "always",
            "kind": "observation",
            "predicate": context_fill.predicate,
            "check": {
                "scenario": "context_fill",
                "witnesses": [{"context_fill_pct": true}]
            },
            "not_replay_provable": null
        })
    );

    let auto_review = *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == "asks.auto_review_settles")
        .expect("asks.auto_review_settles present");
    let scenario_except = CatalogElement::Observation(auto_review);
    assert_eq!(
        serde_json::to_value(scenario_except).unwrap(),
        json!({
            "id": "asks.auto_review_settles",
            "row": "A11",
            "area": "asks",
            "applicability": {"except": ["claude", "antigravity"]},
            "kind": "observation",
            "predicate": auto_review.predicate,
            "check": {
                "scenario": "auto_review_permission",
                "witnesses": []
            },
            "not_replay_provable": null
        })
    );

    let folder_trust = *OBSERVATION_ELEMENTS
        .iter()
        .find(|element| element.id == "asks.untrusted_folder_guidance")
        .expect("asks.untrusted_folder_guidance present");
    assert_eq!(
        serde_json::to_value(CatalogElement::Observation(folder_trust)).unwrap(),
        json!({
            "id": "asks.untrusted_folder_guidance",
            "row": "A65",
            "area": "asks",
            "applicability": "always",
            "kind": "observation",
            "predicate": folder_trust.predicate,
            "check": {
                "scenario": "untrusted_folder",
                "witnesses": []
            },
            "not_replay_provable": null
        })
    );
    validate_except_list(&["claude", "antigravity"]).expect("valid built-in kinds pass");
    assert!(validate_except_list(&[]).is_err());
    assert!(validate_except_list(&["agy"]).is_err());
    assert!(validate_except_list(&["claude", "claude"]).is_err());

    let action = CatalogElement::Action(ActionElement::from_variant(ActionVariant::DeliverSendNow));
    assert_eq!(
        serde_json::to_value(action).unwrap(),
        json!({
            "id": "deliver.send_now",
            "area": "control",
            "applicability": "unless_no_request_path",
            "kind": "action"
        })
    );
}

#[test]
fn check_witness_matches_only_asserted_checkpoint_fields() {
    let empty = Checkpoint::default();
    let populated = Checkpoint {
        offset_ms: Some(1000),
        status: Some(AgentStatus::Running),
        context_fill_pct: Some(10),
        card_present: Some(true),
        agent_row_count: Some(1),
        row_id: Some("sess-1".to_owned()),
        pane_id: Some("tmux:%1".to_owned()),
        first_prompt: Some("First".to_owned()),
        prompt: Some("Latest".to_owned()),
        activity_description: Some("Session title".to_owned()),
        turn_error_label: Some("Overloaded".to_owned()),
        phase: Some(TurnPhase::Acting),
        tool_calls: Some(std::collections::BTreeMap::from([("Read".to_owned(), 1)])),
        tool_repeat: Some(samples::CheckpointToolRepeat {
            tool: "Read".to_owned(),
            count: 2,
        }),
        compacting: Some(true),
        compaction_count: Some(1),
        model: Some("claude-sonnet-4-6".to_owned()),
        effort: Some("high".to_owned()),
        thinking_enabled: Some(true),
        fast: Some(true),
        last_activity_offset_ms: Some(1000),
        registered_at_offset_ms: Some(0),
        reported_context_window: Some(samples::CheckpointReportedContextWindow {
            size: 200_000,
            capacity: 200_000,
        }),
        compaction_scale: Some(samples::CheckpointCompactionScale {
            compact_at: 189_473,
            percent: 10,
            precise_percent_bps: Some(1056),
            window_percent: 10,
            window_precise_percent_bps: Some(1000),
        }),
        post_compaction_estimate: Some(samples::CheckpointPostCompactionEstimate {
            compacted_unmeasured: true,
            total_tokens: 14_786,
            estimated_percent_bps: 739,
        }),
        latest_fresh_input_tokens: Some(9_000),
        latest_output_tokens: Some(1_200),
        latest_cache_read_tokens: Some(2_000),
        latest_cache_write_tokens: Some(5_000),
        session_usage: Some(samples::CheckpointSessionUsage {
            input_tokens: Some(15_000),
            output_tokens: Some(1_000),
            cache_creation_input_tokens: Some(0),
            cache_read_input_tokens: Some(5_000),
            thinking_tokens: None,
        }),
        session_cache_hit_pct: Some(25),
        session_elapsed: Some(samples::CheckpointSessionElapsed {
            total_duration_ms: 4_200,
            total_api_duration_ms: 1_800,
        }),
        session_lines_changed: Some(samples::CheckpointSessionLinesChanged {
            total_lines_added: 12,
            total_lines_removed: 3,
        }),
        cost_usd_micros: Some(42_500),
        default_context_window: Some(200_000),
        account_id: Some("acct-sample-1".to_owned()),
        account_plan: Some(samples::CheckpointAccountPlan {
            tier: "plus".to_owned(),
            name: None,
            label: "ChatGPT Plus".to_owned(),
        }),
        account_windows: Some(vec![
            samples::CheckpointAccountWindow {
                duration_mins: Some(300),
                scope: None,
                used_percentage: Some(22),
                resets_at_offset_ms: Some(10_800_000),
            },
            samples::CheckpointAccountWindow {
                duration_mins: Some(10_080),
                scope: None,
                used_percentage: Some(41),
                resets_at_offset_ms: Some(432_000_000),
            },
        ]),
        account_capacity: Some(samples::CheckpointAccountCapacity {
            key: "plus".to_owned(),
            units: 100,
            unit: "chatgpt_plus_week_percent".to_owned(),
        }),
        ..Checkpoint::default()
    };
    let matching_witnesses = [
        CheckWitness::Status(AgentStatus::Running),
        CheckWitness::StatusIn(&[AgentStatus::Running, AgentStatus::Paused]),
        CheckWitness::ContextFillPct,
        CheckWitness::CardPresent(true),
        CheckWitness::AgentRowCount(1),
        CheckWitness::RowId,
        CheckWitness::PaneId,
        CheckWitness::FirstPrompt,
        CheckWitness::Prompt,
        CheckWitness::ActivityDescription,
        CheckWitness::TurnErrorLabel,
        CheckWitness::Phase(TurnPhase::Acting),
        CheckWitness::ToolCalls,
        CheckWitness::ToolRepeat,
        CheckWitness::Compacting(true),
        CheckWitness::CompactionCount,
        CheckWitness::Model,
        CheckWitness::Effort,
        CheckWitness::ThinkingEnabled(true),
        CheckWitness::Fast(true),
        CheckWitness::LastActivityOffsetMs,
        CheckWitness::RegisteredAtOffsetMs,
        CheckWitness::ReportedContextWindow,
        CheckWitness::CompactionScale,
        CheckWitness::PostCompactionEstimate,
        CheckWitness::LatestFreshInputTokens,
        CheckWitness::LatestOutputTokens,
        CheckWitness::LatestCacheReadTokens,
        CheckWitness::LatestCacheWriteTokens,
        CheckWitness::SessionUsage,
        CheckWitness::SessionCacheHitPct,
        CheckWitness::SessionElapsed,
        CheckWitness::SessionLinesChanged,
        CheckWitness::RunningSessionCost,
        CheckWitness::DefaultWindowFill,
        CheckWitness::AccountId,
        CheckWitness::AccountPlan,
        CheckWitness::AccountFiveHourWindow,
        CheckWitness::AccountWeeklyWindow,
        CheckWitness::AccountCapacity,
    ];
    for witness in matching_witnesses {
        assert!(
            !witness.matches(&empty, Some(0)),
            "empty checkpoint must not match {witness:?}"
        );
        assert!(
            witness.matches(&populated, Some(0)),
            "populated checkpoint must match {witness:?}"
        );
    }
    let mismatched_witnesses = [
        CheckWitness::Status(AgentStatus::Success),
        CheckWitness::StatusIn(&[AgentStatus::Failed, AgentStatus::Paused]),
        CheckWitness::CardPresent(false),
        CheckWitness::AgentRowCount(0),
        CheckWitness::AgentRowCount(2),
        CheckWitness::Phase(TurnPhase::Reasoning),
        CheckWitness::Compacting(false),
        CheckWitness::ThinkingEnabled(false),
        CheckWitness::Fast(false),
    ];
    for witness in mismatched_witnesses {
        assert!(
            !witness.matches(&populated, Some(0)),
            "mismatched value must not match {witness:?}"
        );
    }

    let constrained_negatives: [(CheckWitness, Checkpoint, Option<u32>); 48] = [
        (
            CheckWitness::AgentRowCount(1),
            Checkpoint {
                agent_row_count: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AgentRowCount(1),
            Checkpoint {
                agent_row_count: Some(2),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::ToolCalls,
            Checkpoint {
                tool_calls: Some(std::collections::BTreeMap::new()),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::ToolCalls,
            Checkpoint {
                tool_calls: Some(std::collections::BTreeMap::from([("Read".to_owned(), 0)])),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::CompactionCount,
            Checkpoint {
                compaction_count: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::ToolRepeat,
            Checkpoint {
                tool_repeat: Some(samples::CheckpointToolRepeat {
                    tool: "Read".to_owned(),
                    count: 1,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::LastActivityOffsetMs,
            Checkpoint {
                last_activity_offset_ms: Some(1000),
                ..Checkpoint::default()
            },
            None,
        ),
        (
            CheckWitness::LastActivityOffsetMs,
            Checkpoint {
                last_activity_offset_ms: Some(1000),
                ..Checkpoint::default()
            },
            Some(1000),
        ),
        (
            CheckWitness::LastActivityOffsetMs,
            Checkpoint {
                last_activity_offset_ms: Some(500),
                ..Checkpoint::default()
            },
            Some(1000),
        ),
        (
            CheckWitness::ReportedContextWindow,
            Checkpoint {
                reported_context_window: Some(samples::CheckpointReportedContextWindow {
                    size: 0,
                    capacity: 200_000,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::ReportedContextWindow,
            Checkpoint {
                reported_context_window: Some(samples::CheckpointReportedContextWindow {
                    size: 200_000,
                    capacity: 0,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::CompactionScale,
            Checkpoint {
                compaction_scale: Some(samples::CheckpointCompactionScale {
                    compact_at: 0,
                    percent: 20,
                    precise_percent_bps: Some(2000),
                    window_percent: 10,
                    window_precise_percent_bps: Some(1000),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::CompactionScale,
            Checkpoint {
                compaction_scale: Some(samples::CheckpointCompactionScale {
                    compact_at: 189_473,
                    percent: 100,
                    precise_percent_bps: Some(10_000),
                    window_percent: 100,
                    window_precise_percent_bps: Some(10_000),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::CompactionScale,
            Checkpoint {
                compaction_scale: Some(samples::CheckpointCompactionScale {
                    compact_at: 189_473,
                    percent: 0,
                    precise_percent_bps: Some(0),
                    window_percent: 0,
                    window_precise_percent_bps: Some(0),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::PostCompactionEstimate,
            Checkpoint {
                post_compaction_estimate: Some(samples::CheckpointPostCompactionEstimate {
                    compacted_unmeasured: false,
                    total_tokens: 14_786,
                    estimated_percent_bps: 739,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::PostCompactionEstimate,
            Checkpoint {
                post_compaction_estimate: Some(samples::CheckpointPostCompactionEstimate {
                    compacted_unmeasured: true,
                    total_tokens: 0,
                    estimated_percent_bps: 739,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::PostCompactionEstimate,
            Checkpoint {
                post_compaction_estimate: Some(samples::CheckpointPostCompactionEstimate {
                    compacted_unmeasured: true,
                    total_tokens: 14_786,
                    estimated_percent_bps: 0,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::LatestFreshInputTokens,
            Checkpoint {
                latest_fresh_input_tokens: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::LatestOutputTokens,
            Checkpoint {
                latest_output_tokens: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::LatestCacheReadTokens,
            Checkpoint {
                latest_cache_read_tokens: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::LatestCacheWriteTokens,
            Checkpoint {
                latest_cache_write_tokens: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::SessionUsage,
            Checkpoint {
                session_usage: Some(samples::CheckpointSessionUsage {
                    input_tokens: Some(0),
                    output_tokens: Some(0),
                    cache_creation_input_tokens: Some(0),
                    cache_read_input_tokens: Some(0),
                    thinking_tokens: None,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::SessionCacheHitPct,
            Checkpoint {
                session_cache_hit_pct: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::SessionElapsed,
            Checkpoint {
                session_elapsed: Some(samples::CheckpointSessionElapsed {
                    total_duration_ms: 4_200,
                    total_api_duration_ms: 0,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::SessionLinesChanged,
            Checkpoint {
                session_lines_changed: Some(samples::CheckpointSessionLinesChanged {
                    total_lines_added: 0,
                    total_lines_removed: 0,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::RunningSessionCost,
            Checkpoint {
                status: Some(AgentStatus::Success),
                cost_usd_micros: Some(42_500),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::RunningSessionCost,
            Checkpoint {
                status: Some(AgentStatus::Running),
                cost_usd_micros: Some(0),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::DefaultWindowFill,
            Checkpoint {
                default_context_window: Some(200_000),
                context_fill_pct: None,
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::DefaultWindowFill,
            Checkpoint {
                default_context_window: Some(0),
                context_fill_pct: Some(50),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountId,
            Checkpoint {
                account_id: Some(String::new()),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountId,
            Checkpoint {
                account_id: Some("   ".to_owned()),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountPlan,
            Checkpoint {
                account_plan: Some(samples::CheckpointAccountPlan {
                    tier: "  ".to_owned(),
                    name: None,
                    label: "ChatGPT Plus".to_owned(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountPlan,
            Checkpoint {
                account_plan: Some(samples::CheckpointAccountPlan {
                    tier: "plus".to_owned(),
                    name: None,
                    label: String::new(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(Vec::new()),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(41),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "model:opus".to_owned(),
                        label: "Opus".to_owned(),
                    }),
                    used_percentage: Some(22),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: None,
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(22),
                    resets_at_offset_ms: None,
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountFiveHourWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(101),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(Vec::new()),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(22),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "model:sonnet".to_owned(),
                        label: "Sonnet".to_owned(),
                    }),
                    used_percentage: Some(41),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: None,
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(41),
                    resets_at_offset_ms: None,
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(101),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountCapacity,
            Checkpoint {
                account_capacity: Some(samples::CheckpointAccountCapacity {
                    key: String::new(),
                    units: 100,
                    unit: "chatgpt_plus_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountCapacity,
            Checkpoint {
                account_capacity: Some(samples::CheckpointAccountCapacity {
                    key: "plus".to_owned(),
                    units: 0,
                    unit: "chatgpt_plus_week_percent".to_owned(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        (
            CheckWitness::AccountCapacity,
            Checkpoint {
                account_capacity: Some(samples::CheckpointAccountCapacity {
                    key: "plus".to_owned(),
                    units: 100,
                    unit: "  ".to_owned(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
    ];
    for (witness, checkpoint, prior_input_offset_ms) in constrained_negatives {
        assert!(
            !witness.matches(&checkpoint, prior_input_offset_ms),
            "non-proving checkpoint {checkpoint:?} with prior {prior_input_offset_ms:?} must not match {witness:?}"
        );
    }
    assert!(
        CheckWitness::SessionLinesChanged.matches(
            &Checkpoint {
                session_lines_changed: Some(samples::CheckpointSessionLinesChanged {
                    total_lines_added: 5,
                    total_lines_removed: 0,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        "addition-only edit must satisfy SessionLinesChanged"
    );
    assert!(
        CheckWitness::CompactionScale.matches(
            &Checkpoint {
                compaction_scale: Some(samples::CheckpointCompactionScale {
                    compact_at: 180_000,
                    percent: 55,
                    precise_percent_bps: None,
                    window_percent: 50,
                    window_precise_percent_bps: None,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        "percentage-only compaction scaling must satisfy CompactionScale"
    );
    for (witness, expected_json) in [
        (
            CheckWitness::AgentRowCount(1),
            json!({ "agent_row_count": 1 }),
        ),
        (
            CheckWitness::ReportedContextWindow,
            json!({ "reported_context_window": true }),
        ),
        (
            CheckWitness::CompactionScale,
            json!({ "compaction_scale": true }),
        ),
        (
            CheckWitness::PostCompactionEstimate,
            json!({ "post_compaction_estimate": true }),
        ),
        (
            CheckWitness::LatestFreshInputTokens,
            json!({ "latest_fresh_input_tokens": true }),
        ),
        (
            CheckWitness::LatestOutputTokens,
            json!({ "latest_output_tokens": true }),
        ),
        (
            CheckWitness::LatestCacheReadTokens,
            json!({ "latest_cache_read_tokens": true }),
        ),
        (
            CheckWitness::LatestCacheWriteTokens,
            json!({ "latest_cache_write_tokens": true }),
        ),
        (CheckWitness::SessionUsage, json!({ "session_usage": true })),
        (
            CheckWitness::SessionCacheHitPct,
            json!({ "session_cache_hit_pct": true }),
        ),
        (
            CheckWitness::SessionElapsed,
            json!({ "session_elapsed": true }),
        ),
        (
            CheckWitness::SessionLinesChanged,
            json!({ "session_lines_changed": true }),
        ),
        (
            CheckWitness::RunningSessionCost,
            json!({ "running_session_cost": true }),
        ),
        (
            CheckWitness::DefaultWindowFill,
            json!({ "default_window_fill": true }),
        ),
        (CheckWitness::AccountId, json!({ "account_id": true })),
        (CheckWitness::AccountPlan, json!({ "account_plan": true })),
        (
            CheckWitness::AccountFiveHourWindow,
            json!({ "account_five_hour_window": true }),
        ),
        (
            CheckWitness::AccountWeeklyWindow,
            json!({ "account_weekly_window": true }),
        ),
        (
            CheckWitness::AccountCapacity,
            json!({ "account_capacity": true }),
        ),
    ] {
        assert_eq!(serde_json::to_value(witness).unwrap(), expected_json);
    }
}

#[test]
fn history_witnesses_match_and_serialize() {
    use crate::agents::transcript::TranscriptRole;
    use std::collections::BTreeMap;

    let full_spend = samples::CheckpointHistorySpend {
        sessions: 2,
        input: 3_000,
        output: 400,
        cache_write: 1_000,
        cache_read: 3_000,
        cache_hit_pct: Some(50),
        usd_micros: 16_650,
        cache_write_usd_micros: 3_750,
        tool_calls: 2,
        tools: BTreeMap::from([("Edit".to_owned(), 1), ("Read".to_owned(), 1)]),
    };
    let workspace_spend = samples::CheckpointHistorySpend {
        sessions: 1,
        input: 1_000,
        output: 200,
        cache_write: 0,
        cache_read: 0,
        cache_hit_pct: Some(0),
        usd_micros: 6_000,
        cache_write_usd_micros: 0,
        tool_calls: 0,
        tools: BTreeMap::new(),
    };
    let full_effort = samples::CheckpointHistoryEffort {
        input: 2_000,
        output: 400,
        cache_write: 1_000,
        cache_read: 3_000,
        display_total: 6_400,
        cost_usd_micros: Some(16_650),
        cache_write_usd_micros: 3_750,
    };
    let full_models = BTreeMap::from([(
        "claude-sonnet-4-6".to_owned(),
        samples::CheckpointHistoryModel {
            tokens: 6_400,
            usd_micros: 16_650,
            tokens_per_sec: Some(200),
            tool_calls: 2,
            tools: BTreeMap::from([("Edit".to_owned(), 1), ("Read".to_owned(), 1)]),
        },
    )]);
    let full_providers = BTreeMap::from([(
        "claude".to_owned(),
        samples::CheckpointHistoryProvider {
            sessions: 2,
            tokens: 6_400,
            usd_micros: 16_650,
            tokens_per_sec: Some(200),
            tool_calls: 2,
            tools: BTreeMap::from([("Edit".to_owned(), 1), ("Read".to_owned(), 1)]),
        },
    )]);

    let positives = [
        (
            CheckWitness::HistoryEffortTokens,
            Checkpoint {
                history_effort: Some(full_effort),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryTranscriptPath,
            Checkpoint {
                history_transcript_path: Some("projects/sample/session.jsonl".to_owned()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryReadableMessages,
            Checkpoint {
                history_messages: Some(vec![
                    samples::CheckpointHistoryMessage {
                        role: TranscriptRole::User,
                        text: "Inspect file.".to_owned(),
                    },
                    samples::CheckpointHistoryMessage {
                        role: TranscriptRole::Assistant,
                        text: "Done.".to_owned(),
                    },
                ]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryOutsideRimzSpend,
            Checkpoint {
                history_outside_rimz: Some(true),
                history_stats: Some(workspace_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryWorkspaceSpend,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                history_workspace_stats: Some(workspace_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryInputOutput,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryCacheReads,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryCacheWrites,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                history_effort: Some(full_effort),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelSpendDollars,
            Checkpoint {
                history_models: Some(full_models.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryFastModePricing,
            Checkpoint {
                history_fast_pricing: Some(samples::CheckpointHistoryFastPricing {
                    fast_entries: 1,
                    standard_entries: 1,
                    fast_usd_micros: 60_000,
                    fast_as_standard_usd_micros: 10_000,
                    standard_usd_micros: 10_000,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistorySpendDedup,
            Checkpoint {
                history_spend_dedup: Some(samples::CheckpointHistorySpendDedup {
                    raw_entries: 3,
                    counted_entries: 2,
                    raw_tokens: 3_600,
                    counted_tokens: 2_400,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistorySubagentSpend,
            Checkpoint {
                history_subagent_spend: Some(samples::CheckpointHistorySubagentSpend {
                    stats_entries: 1,
                    stats_tokens: 600,
                    stats_usd_micros: 3_000,
                    effort_subagents: 1,
                    effort_tokens: 600,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryStatsToolCounts,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                history_models: Some(full_models.clone()),
                history_providers: Some(full_providers.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelTokensPerSec,
            Checkpoint {
                history_models: Some(full_models.clone()),
                history_providers: Some(full_providers.clone()),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in positives {
        assert!(
            witness.matches(&checkpoint, Some(0)),
            "proving checkpoint {checkpoint:?} must match {witness:?}"
        );
        assert!(
            !witness.matches(&Checkpoint::default(), Some(0)),
            "empty checkpoint must not match {witness:?}"
        );
    }

    let negatives = [
        (
            CheckWitness::HistoryEffortTokens,
            Checkpoint {
                history_effort: Some(samples::CheckpointHistoryEffort {
                    input: 0,
                    output: 0,
                    cache_write: 0,
                    cache_read: 0,
                    display_total: 0,
                    cost_usd_micros: None,
                    cache_write_usd_micros: 0,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryTranscriptPath,
            Checkpoint {
                history_transcript_path: Some("   ".to_owned()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryReadableMessages,
            Checkpoint {
                history_messages: Some(vec![samples::CheckpointHistoryMessage {
                    role: TranscriptRole::User,
                    text: "Only user turn.".to_owned(),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryReadableMessages,
            Checkpoint {
                history_messages: Some(vec![
                    samples::CheckpointHistoryMessage {
                        role: TranscriptRole::User,
                        text: "Ask.".to_owned(),
                    },
                    samples::CheckpointHistoryMessage {
                        role: TranscriptRole::Assistant,
                        text: "   ".to_owned(),
                    },
                ]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryOutsideRimzSpend,
            Checkpoint {
                history_outside_rimz: Some(false),
                history_stats: Some(workspace_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryOutsideRimzSpend,
            Checkpoint {
                history_outside_rimz: Some(true),
                history_stats: Some(samples::CheckpointHistorySpend::default()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryWorkspaceSpend,
            Checkpoint {
                history_stats: Some(workspace_spend.clone()),
                history_workspace_stats: Some(workspace_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryWorkspaceSpend,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                history_workspace_stats: Some(samples::CheckpointHistorySpend::default()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryInputOutput,
            Checkpoint {
                history_stats: Some(samples::CheckpointHistorySpend {
                    sessions: 1,
                    input: 1_000,
                    output: 200,
                    cache_write: 1_000,
                    ..samples::CheckpointHistorySpend::default()
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryCacheReads,
            Checkpoint {
                history_stats: Some(samples::CheckpointHistorySpend {
                    sessions: 1,
                    input: 1_000,
                    output: 200,
                    cache_read: 0,
                    cache_hit_pct: Some(0),
                    ..samples::CheckpointHistorySpend::default()
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryCacheWrites,
            Checkpoint {
                history_stats: Some(samples::CheckpointHistorySpend {
                    cache_write_usd_micros: 0,
                    ..full_spend.clone()
                }),
                history_effort: Some(samples::CheckpointHistoryEffort {
                    cache_write_usd_micros: 0,
                    ..full_effort
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryCacheWrites,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelSpendDollars,
            Checkpoint {
                history_models: Some(BTreeMap::from([(
                    "gemini-4-neon".to_owned(),
                    samples::CheckpointHistoryModel {
                        tokens: 4_222,
                        usd_micros: 0,
                        ..samples::CheckpointHistoryModel::default()
                    },
                )])),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelSpendDollars,
            Checkpoint {
                history_models: Some(BTreeMap::from([(
                    String::new(),
                    samples::CheckpointHistoryModel {
                        tokens: 4_222,
                        usd_micros: 1_000,
                        ..samples::CheckpointHistoryModel::default()
                    },
                )])),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryFastModePricing,
            Checkpoint {
                history_fast_pricing: Some(samples::CheckpointHistoryFastPricing {
                    fast_entries: 1,
                    standard_entries: 1,
                    fast_usd_micros: 10_000,
                    fast_as_standard_usd_micros: 10_000,
                    standard_usd_micros: 10_000,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryFastModePricing,
            Checkpoint {
                history_fast_pricing: Some(samples::CheckpointHistoryFastPricing {
                    fast_entries: 1,
                    standard_entries: 0,
                    fast_usd_micros: 60_000,
                    fast_as_standard_usd_micros: 10_000,
                    standard_usd_micros: 0,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistorySpendDedup,
            Checkpoint {
                history_spend_dedup: Some(samples::CheckpointHistorySpendDedup {
                    raw_entries: 2,
                    counted_entries: 2,
                    raw_tokens: 2_400,
                    counted_tokens: 2_400,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistorySubagentSpend,
            Checkpoint {
                history_subagent_spend: Some(samples::CheckpointHistorySubagentSpend {
                    stats_entries: 1,
                    stats_tokens: 600,
                    stats_usd_micros: 3_000,
                    effort_subagents: 0,
                    effort_tokens: 0,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryStatsToolCounts,
            Checkpoint {
                history_stats: Some(workspace_spend),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryStatsToolCounts,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryStatsToolCounts,
            Checkpoint {
                history_stats: Some(full_spend.clone()),
                history_models: Some(full_models.clone()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelTokensPerSec,
            Checkpoint {
                history_models: Some(full_models),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HistoryModelTokensPerSec,
            Checkpoint {
                history_models: Some(BTreeMap::from([(
                    "claude-sonnet-4-6".to_owned(),
                    samples::CheckpointHistoryModel {
                        tokens: 6_400,
                        usd_micros: 16_650,
                        tokens_per_sec: Some(0),
                        ..samples::CheckpointHistoryModel::default()
                    },
                )])),
                history_providers: Some(full_providers),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in negatives {
        assert!(
            !witness.matches(&checkpoint, Some(0)),
            "non-proving checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    for (witness, expected_json) in [
        (
            CheckWitness::HistoryEffortTokens,
            json!({ "history_effort_tokens": true }),
        ),
        (
            CheckWitness::HistoryTranscriptPath,
            json!({ "history_transcript_path": true }),
        ),
        (
            CheckWitness::HistoryReadableMessages,
            json!({ "history_readable_messages": true }),
        ),
        (
            CheckWitness::HistoryOutsideRimzSpend,
            json!({ "history_outside_rimz_spend": true }),
        ),
        (
            CheckWitness::HistoryWorkspaceSpend,
            json!({ "history_workspace_spend": true }),
        ),
        (
            CheckWitness::HistoryInputOutput,
            json!({ "history_input_output": true }),
        ),
        (
            CheckWitness::HistoryCacheReads,
            json!({ "history_cache_reads": true }),
        ),
        (
            CheckWitness::HistoryCacheWrites,
            json!({ "history_cache_writes": true }),
        ),
        (
            CheckWitness::HistoryModelSpendDollars,
            json!({ "history_model_spend_dollars": true }),
        ),
        (
            CheckWitness::HistoryFastModePricing,
            json!({ "history_fast_mode_pricing": true }),
        ),
        (
            CheckWitness::HistorySpendDedup,
            json!({ "history_spend_dedup": true }),
        ),
        (
            CheckWitness::HistorySubagentSpend,
            json!({ "history_subagent_spend": true }),
        ),
        (
            CheckWitness::HistoryStatsToolCounts,
            json!({ "history_stats_tool_counts": true }),
        ),
        (
            CheckWitness::HistoryModelTokensPerSec,
            json!({ "history_model_tokens_per_sec": true }),
        ),
    ] {
        assert_eq!(serde_json::to_value(witness).unwrap(), expected_json);
    }
}

#[test]
fn remaining_account_and_cache_clock_witnesses_match_and_serialize() {
    let model_window = samples::CheckpointAccountWindow {
        duration_mins: Some(10_080),
        scope: Some(samples::CheckpointAccountWindowScope {
            id: "model:sonnet".to_owned(),
            label: "Sonnet".to_owned(),
        }),
        used_percentage: Some(38),
        resets_at_offset_ms: Some(432_000_000),
    };
    let spend_window = samples::CheckpointAccountWindow {
        duration_mins: None,
        scope: Some(samples::CheckpointAccountWindowScope {
            id: "spend".to_owned(),
            label: "$".to_owned(),
        }),
        used_percentage: Some(64),
        resets_at_offset_ms: None,
    };
    let daily_window = samples::CheckpointAccountWindow {
        duration_mins: Some(1_440),
        scope: None,
        used_percentage: Some(18),
        resets_at_offset_ms: Some(86_400_000),
    };

    let positives: [(CheckWitness, Checkpoint); 9] = [
        (
            CheckWitness::PromptCacheClock,
            Checkpoint {
                prompt_cache_clock: Some(samples::CheckpointPromptCacheClock {
                    ceiling_secs: 3_600,
                    last_request_offset_ms: Some(1_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountMetered(false),
            Checkpoint {
                account_metered: Some(false),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountMetered(true),
            Checkpoint {
                account_metered: Some(true),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            Checkpoint {
                account_windows: Some(vec![daily_window.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountModelSubLimit,
            Checkpoint {
                account_windows: Some(vec![model_window.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountExtraCredits,
            Checkpoint {
                account_extra_credits: Some(samples::CheckpointAccountExtraCredits::Known {
                    used_usd_micros: Some(12_500_000),
                    remaining_usd_micros: None,
                    limit_usd_micros: Some(50_000_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountExtraCredits,
            Checkpoint {
                account_extra_credits: Some(samples::CheckpointAccountExtraCredits::Unlimited),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountGatewaySpendLimit,
            Checkpoint {
                account_windows: Some(vec![spend_window.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountLapsedSubscription,
            Checkpoint {
                account_entitlement: Some(samples::CheckpointAccountEntitlement::Lapsed),
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in positives {
        assert!(
            witness.matches(&checkpoint, Some(0)),
            "proving checkpoint {checkpoint:?} must match {witness:?}"
        );
        assert!(
            !witness.matches(&Checkpoint::default(), Some(0)),
            "empty checkpoint must not match {witness:?}"
        );
    }

    let negatives: [(CheckWitness, Checkpoint); 22] = [
        (
            CheckWitness::PromptCacheClock,
            Checkpoint {
                prompt_cache_clock: Some(samples::CheckpointPromptCacheClock {
                    ceiling_secs: 3_600,
                    last_request_offset_ms: None,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::PromptCacheClock,
            Checkpoint {
                prompt_cache_clock: Some(samples::CheckpointPromptCacheClock {
                    ceiling_secs: 0,
                    last_request_offset_ms: Some(1_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::PromptCacheClock,
            Checkpoint {
                prompt_cache_clock: Some(samples::CheckpointPromptCacheClock {
                    ceiling_secs: u32::MAX,
                    last_request_offset_ms: Some(1_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountMetered(false),
            Checkpoint {
                account_metered: Some(true),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountSignedOut,
            Checkpoint {
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountSignedOut,
            Checkpoint {
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedOut,
                    panel_present: false,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountSignedOut,
            Checkpoint {
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::Unavailable,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountSignedOut,
            Checkpoint {
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(20),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: None,
                    used_percentage: Some(20),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(0),
                    scope: None,
                    used_percentage: Some(20),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            Checkpoint {
                account_windows: Some(vec![spend_window.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountModelSubLimit,
            Checkpoint {
                account_windows: Some(vec![spend_window]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountModelSubLimit,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "premium".to_owned(),
                        label: "Prm".to_owned(),
                    }),
                    used_percentage: Some(25),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountModelSubLimit,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(10_080),
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "model:sonnet".to_owned(),
                        label: " ".to_owned(),
                    }),
                    used_percentage: Some(38),
                    resets_at_offset_ms: Some(432_000_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountExtraCredits,
            Checkpoint {
                account_extra_credits: Some(samples::CheckpointAccountExtraCredits::Disabled),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountExtraCredits,
            Checkpoint {
                account_extra_credits: Some(samples::CheckpointAccountExtraCredits::Known {
                    used_usd_micros: None,
                    remaining_usd_micros: None,
                    limit_usd_micros: Some(50_000_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountGatewaySpendLimit,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "spend".to_owned(),
                        label: "$".to_owned(),
                    }),
                    used_percentage: Some(64),
                    resets_at_offset_ms: Some(10_800_000),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountGatewaySpendLimit,
            Checkpoint {
                account_windows: Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: None,
                    scope: Some(samples::CheckpointAccountWindowScope {
                        id: "quota".to_owned(),
                        label: "Q".to_owned(),
                    }),
                    used_percentage: Some(64),
                    resets_at_offset_ms: None,
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountLapsedSubscription,
            Checkpoint {
                account_entitlement: Some(samples::CheckpointAccountEntitlement::Ok),
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedIn,
                    panel_present: true,
                    panel_logged_in: true,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountLapsedSubscription,
            Checkpoint {
                account_entitlement: Some(samples::CheckpointAccountEntitlement::Lapsed),
                account_login: Some(samples::CheckpointAccountLogin {
                    status: samples::CheckpointAccountStatus::LoggedOut,
                    panel_present: true,
                    panel_logged_in: false,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AccountCredentialSwitch,
            Checkpoint {
                account_key_ordinal: Some(2),
                account_windows: Some(vec![daily_window]),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in negatives {
        assert!(
            !witness.matches(&checkpoint, Some(0)),
            "non-proving checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    // Multi-checkpoint ordered transition tests for `AccountSignedOut`.
    let login_ckpt = |status, panel_present, panel_logged_in| {
        samples::Step::Checkpoint(Box::new(Checkpoint {
            account_login: Some(samples::CheckpointAccountLogin {
                status,
                panel_present,
                panel_logged_in,
            }),
            ..Checkpoint::default()
        }))
    };
    let logged_in_step = || login_ckpt(samples::CheckpointAccountStatus::LoggedIn, true, true);
    let logged_out_step = || login_ckpt(samples::CheckpointAccountStatus::LoggedOut, true, false);
    assert!(
        CheckWitness::AccountSignedOut.matches_steps(&[logged_in_step(), logged_out_step()]),
        "signed-in checkpoint followed by explicit logged-out checkpoint must match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[logged_out_step()]),
        "single logged-out checkpoint without prior signed-in checkpoint must not match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[logged_out_step(), logged_in_step()]),
        "reversed logged-out then signed-in order must not match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[
            logged_in_step(),
            login_ckpt(samples::CheckpointAccountStatus::Unavailable, true, false),
        ]),
        "signed-in followed by unavailable must not match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[
            logged_in_step(),
            login_ckpt(samples::CheckpointAccountStatus::LoggedOut, false, false),
        ]),
        "logged-out checkpoint without a panel must not match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[
            logged_in_step(),
            login_ckpt(samples::CheckpointAccountStatus::LoggedOut, true, true),
        ]),
        "logged-out checkpoint whose panel still reports logged_in=true must not match"
    );
    assert!(
        !CheckWitness::AccountSignedOut.matches_steps(&[
            login_ckpt(samples::CheckpointAccountStatus::LoggedIn, false, true),
            logged_out_step(),
        ]),
        "prior signed-in checkpoint without a panel must not satisfy the transition"
    );

    // Multi-checkpoint ordered transition tests for `AccountCredentialSwitch`.
    let win_a = samples::CheckpointAccountWindow {
        duration_mins: Some(300),
        scope: None,
        used_percentage: Some(80),
        resets_at_offset_ms: Some(10_800_000),
    };
    let win_b = samples::CheckpointAccountWindow {
        duration_mins: Some(300),
        scope: None,
        used_percentage: Some(15),
        resets_at_offset_ms: Some(14_400_000),
    };
    let ckpt = |offset_ms, key_ordinal, windows| {
        samples::Step::Checkpoint(Box::new(Checkpoint {
            offset_ms: Some(offset_ms),
            account_key_ordinal: key_ordinal,
            account_windows: windows,
            ..Checkpoint::default()
        }))
    };

    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(2), Some(vec![win_b.clone()])),
        ]),
        "overwrite-only switch with every earlier slot refilled must not match"
    );
    assert!(
        CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(2), Some(Vec::new())),
        ]),
        "distinct key with cleared windows after unexpired prior readings must match"
    );
    assert!(
        CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(20_000, Some(2), Some(Vec::new())),
            ckpt(30_000, Some(2), Some(vec![win_b.clone()])),
        ]),
        "cleared slot followed by a fresh reading under the new key must match"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(20_000, Some(2), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(2), Some(vec![win_b.clone()])),
        ]),
        "carried reading in an intermediate checkpoint must fail even if a later probe replaces it"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(20_000, Some(2), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(2), Some(Vec::new())),
        ]),
        "carried reading in an intermediate checkpoint must fail even if a later checkpoint clears the slot"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[ckpt(
            10_000,
            Some(1),
            Some(vec![win_a.clone()])
        )]),
        "single checkpoint cannot prove a credential switch"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(1), Some(vec![win_b.clone()])),
        ]),
        "unchanged account_key_ordinal must not match"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(vec![win_a.clone()])),
            ckpt(30_000, Some(2), Some(vec![win_a.clone()])),
        ]),
        "carried-over prior window must not match"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(
                10_000,
                Some(1),
                Some(vec![win_a.clone(), model_window.clone()])
            ),
            ckpt(30_000, Some(2), Some(vec![win_b.clone(), model_window])),
        ]),
        "partially carried-over prior window must not match"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(10_000, Some(1), Some(Vec::new())),
            ckpt(30_000, Some(2), Some(vec![win_b.clone()])),
        ]),
        "earlier checkpoint with no carryable readings must not match"
    );
    assert!(
        !CheckWitness::AccountCredentialSwitch.matches_steps(&[
            ckpt(
                10_000,
                Some(1),
                Some(vec![samples::CheckpointAccountWindow {
                    duration_mins: Some(300),
                    scope: None,
                    used_percentage: Some(80),
                    resets_at_offset_ms: Some(20_000),
                }]),
            ),
            ckpt(30_000, Some(2), Some(vec![win_b])),
        ]),
        "prior window already expired before later checkpoint must not prove isolation"
    );

    for (witness, expected_json) in [
        (
            CheckWitness::PromptCacheClock,
            json!({ "prompt_cache_clock": true }),
        ),
        (
            CheckWitness::AccountMetered(false),
            json!({ "account_metered": false }),
        ),
        (
            CheckWitness::AccountMetered(true),
            json!({ "account_metered": true }),
        ),
        (
            CheckWitness::AccountSignedOut,
            json!({ "account_signed_out": true }),
        ),
        (
            CheckWitness::AccountOtherDurationWindow,
            json!({ "account_other_duration_window": true }),
        ),
        (
            CheckWitness::AccountModelSubLimit,
            json!({ "account_model_sub_limit": true }),
        ),
        (
            CheckWitness::AccountExtraCredits,
            json!({ "account_extra_credits": true }),
        ),
        (
            CheckWitness::AccountGatewaySpendLimit,
            json!({ "account_gateway_spend_limit": true }),
        ),
        (
            CheckWitness::AccountLapsedSubscription,
            json!({ "account_lapsed_subscription": true }),
        ),
        (
            CheckWitness::AccountCredentialSwitch,
            json!({ "account_credential_switch": true }),
        ),
    ] {
        assert_eq!(serde_json::to_value(witness).unwrap(), expected_json);
    }
}
