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
        if check.witnesses.is_empty() {
            return Err(format!(
                "{:?} observation `{id}` cannot use empty witnesses",
                obs.area
            ));
        }
        for witness in check.witnesses {
            let status_slice = match witness {
                CheckWitness::StatusIn(statuses) => Some(("StatusIn", *statuses)),
                CheckWitness::AskRetiredByErrorWithStatusIn(statuses) => {
                    Some(("AskRetiredByErrorWithStatusIn", *statuses))
                }
                _ => None,
            };
            if let Some((variant, statuses)) = status_slice {
                if statuses.is_empty() {
                    return Err(format!("observation `{id}` has empty `{variant}` witness"));
                }
                for (idx, status) in statuses.iter().enumerate() {
                    if statuses[..idx].contains(status) {
                        return Err(format!(
                            "observation `{id}` has duplicate status {status:?} in `{variant}`"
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
                if !obs.no_surface.is_empty() {
                    validate_except_list(obs.no_surface)
                        .unwrap_or_else(|err| panic!("observation `{id}` no_surface: {err}"));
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
fn typed_unsupported_reasons_pin_every_builtin_and_card_predicate() {
    use crate::agents::definition::{CardValue, ProviderPanelValue, SubAgentValue, ValueClass};
    use crate::agents::registry::{BUILTINS, overlay_standard_test_plugins, spec_by_kind};

    let expected_reasons: &[(ObservationUnsupportedReason, &str, &[&str], &[&str])] = &[
        (
            ObservationUnsupportedReason::NoPreToolActivity,
            "no_pre_tool_activity",
            &["amp", "droid"],
            &["state.pre_tool_activity"],
        ),
        (
            ObservationUnsupportedReason::NoCurrentTool,
            "no_current_tool",
            &[
                "amp",
                "copilot",
                "opencode",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "grok",
                "hermes",
                "qoder",
                "omp",
            ],
            &["state.current_tool"],
        ),
        (
            ObservationUnsupportedReason::NoPermissionTool,
            "no_permission_tool",
            &[
                "amp",
                "pi",
                "antigravity",
                "droid",
                "kiro",
                "grok",
                "hermes",
            ],
            &["asks.permission_tool"],
        ),
        (
            ObservationUnsupportedReason::NoPlanBody,
            "no_plan_body",
            &[
                "amp",
                "copilot",
                "kimi",
                "pi",
                "opencode",
                "antigravity",
                "droid",
                "kiro",
                "grok",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["asks.plan_body"],
        ),
        (
            ObservationUnsupportedReason::NoPlanApprovalAsk,
            "no_plan_approval_ask",
            &[
                "amp",
                "copilot",
                "pi",
                "antigravity",
                "droid",
                "kiro",
                "hermes",
                "omp",
                "muse",
                "minimax",
            ],
            &["asks.plan_approval_waiting"],
        ),
        (
            ObservationUnsupportedReason::NoQuestionAsk,
            "no_question_ask",
            &["amp", "muse", "minimax"],
            &[
                "asks.question_waiting",
                "asks.question_context_shown",
                "asks.question_options_shown",
                "asks.multi_select_marked",
                "asks.extra_questions_count",
                "asks.detail_free_question_waits",
            ],
        ),
        (
            ObservationUnsupportedReason::NoQueuedQuestions,
            "no_queued_questions",
            &[
                "claude",
                "amp",
                "copilot",
                "kimi",
                "pi",
                "opencode",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "grok",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["asks.queued_questions_listed"],
        ),
        (
            ObservationUnsupportedReason::NoLivePermissionMode,
            "no_live_permission_mode",
            &[
                "codex", "amp", "copilot", "kimi", "pi", "opencode", "droid", "kiro", "qwen",
                "hermes", "qoder", "omp", "muse", "minimax", "deepseek",
            ],
            &["state.live_permission_mode"],
        ),
        (
            ObservationUnsupportedReason::NoSessionEndReason,
            "no_session_end_reason",
            &[
                "codex",
                "amp",
                "copilot",
                "kimi",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["state.session_end_reason"],
        ),
        (
            ObservationUnsupportedReason::NoRequestRetry,
            "no_request_retry",
            &[
                "claude",
                "codex",
                "amp",
                "copilot",
                "kimi",
                "pi",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "grok",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["state.request_retry"],
        ),
        (
            ObservationUnsupportedReason::NoNativeChildLifecycle,
            "no_native_child_lifecycle",
            &["amp", "droid", "kiro", "omp", "muse", "minimax"],
            &[
                "asks.child_permission_attributed",
                "asks.child_question_ask_id",
                "subagents.child_appears_at_start",
                "subagents.child_settles_on_stop",
                "subagents.interrupted_child_stops",
                "subagents.child_name_or_type",
                "subagents.child_task_description",
                "subagents.child_model",
                "subagents.child_effort",
                "subagents.child_own_tokens",
                "subagents.child_lifecycle_states",
                "subagents.child_stop_outcome",
                "subagents.child_tool_credit",
                "subagents.child_compacting_isolated",
                "subagents.child_compaction_count",
                "subagents.child_clears_parent_wait",
            ],
        ),
        (
            ObservationUnsupportedReason::NoNativeChildCost,
            "no_native_child_cost",
            &[
                "codex",
                "amp",
                "copilot",
                "kimi",
                "pi",
                "opencode",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "grok",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["subagents.child_dollar_cost"],
        ),
        (
            ObservationUnsupportedReason::NoNativeChildOutcome,
            "no_native_child_outcome",
            &[
                "claude", "amp", "copilot", "droid", "kiro", "qwen", "qoder", "omp", "muse",
                "minimax",
            ],
            &["subagents.child_reported_outcome"],
        ),
        (
            ObservationUnsupportedReason::NoBackgroundShells,
            "no_background_shells",
            &[
                "codex", "amp", "copilot", "kimi", "pi", "opencode", "droid", "kiro", "qwen",
                "hermes", "qoder", "omp", "muse", "minimax", "deepseek",
            ],
            &[
                "subagents.background_shells_listed",
                "subagents.background_shell_removed",
            ],
        ),
        (
            ObservationUnsupportedReason::NoBackgroundScripts,
            "no_background_scripts",
            &[
                "codex",
                "amp",
                "copilot",
                "kimi",
                "pi",
                "opencode",
                "antigravity",
                "droid",
                "kiro",
                "qwen",
                "grok",
                "hermes",
                "qoder",
                "omp",
                "muse",
                "minimax",
                "deepseek",
            ],
            &["subagents.background_script_shown"],
        ),
        (
            ObservationUnsupportedReason::NoLiveContext,
            "no_live_context",
            &["amp", "qoder", "muse", "minimax"],
            &[
                "live_figures.context_fill",
                "live_figures.latest_fresh_input",
                "live_figures.latest_output_tokens",
                "live_figures.latest_cache_read",
                "live_figures.latest_cache_write",
                "live_figures.session_token_totals",
            ],
        ),
        (
            ObservationUnsupportedReason::NoAccountLoginSurface,
            "no_account_login_surface",
            &["droid", "kiro", "hermes", "qoder", "muse", "minimax"],
            &["account.subscription_plan", "account.signed_out_status"],
        ),
        (
            ObservationUnsupportedReason::NoCompactionObservation,
            "no_compaction_observation",
            &["amp", "kiro", "hermes", "muse"],
            &["state.manual_compact_starts", "state.compaction_finishes"],
        ),
        (
            ObservationUnsupportedReason::NoRealtimeCost,
            "no_realtime_cost",
            &["amp", "kiro", "hermes", "qoder", "muse", "minimax"],
            &["live_figures.live_session_cost"],
        ),
    ];

    for &(reason, expected_id, expected_negatives, expected_elements) in expected_reasons {
        assert!(
            ObservationUnsupportedReason::ALL.contains(&reason),
            "{expected_id} missing from ALL"
        );
        assert_eq!(reason.id(), expected_id);
        for version in [None, Some("99.0.0"), Some("unparseable")] {
            let negatives: Vec<&str> = BUILTINS
                .iter()
                .filter(|def| reason.applies(def.spec(), version))
                .map(|def| def.spec().kind)
                .collect();
            assert_eq!(
                negatives, expected_negatives,
                "{expected_id} at version {version:?}"
            );
        }
        let attached: Vec<&str> = OBSERVATION_ELEMENTS
            .iter()
            .filter(|element| element.unsupported_if == Some(reason))
            .map(|element| element.id)
            .collect();
        assert_eq!(attached, expected_elements, "{expected_id} attached rows");
    }

    let _plugins = overlay_standard_test_plugins();
    for spec in BUILTINS.iter().map(|def| def.spec()) {
        assert_eq!(
            ObservationUnsupportedReason::NoLiveContext.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::ContextGauge)),
            "{} NoLiveContext vs ContextGauge",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoLiveContext.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::ContextTokens)),
            "{} NoLiveContext vs ContextTokens",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoAccountLoginSurface.applies(spec, None),
            !spec.may_supply(ValueClass::Panel(ProviderPanelValue::Plan)),
            "{} NoAccountLoginSurface vs Plan",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoQueuedQuestions.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::QueuedQuestion)),
            "{} NoQueuedQuestions vs QueuedQuestion",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoCurrentTool.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::CurrentTool)),
            "{} NoCurrentTool vs CurrentTool",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoPermissionTool.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::PermissionTool)),
            "{} NoPermissionTool vs PermissionTool",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoPlanBody.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::PlanBody)),
            "{} NoPlanBody vs PlanBody",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoLivePermissionMode.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::LivePermissionMode)),
            "{} NoLivePermissionMode vs LivePermissionMode",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoSessionEndReason.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::SessionEndReason)),
            "{} NoSessionEndReason vs SessionEndReason",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoRequestRetry.applies(spec, None),
            !spec.may_supply(ValueClass::Card(CardValue::RequestRetry)),
            "{} NoRequestRetry vs RequestRetry",
            spec.kind
        );
        assert_eq!(
            ObservationUnsupportedReason::NoNativeChildOutcome.applies(spec, None),
            !spec.may_supply(ValueClass::SubAgent(SubAgentValue::Outcome)),
            "{} NoNativeChildOutcome vs Outcome",
            spec.kind
        );
    }
    for (plugin_kind, manifest_supported) in [("testbot", true), ("minimalbot", false)] {
        let spec = spec_by_kind(plugin_kind).unwrap();
        for reason in [
            ObservationUnsupportedReason::NoPreToolActivity,
            ObservationUnsupportedReason::NoCurrentTool,
            ObservationUnsupportedReason::NoPermissionTool,
            ObservationUnsupportedReason::NoPlanBody,
            ObservationUnsupportedReason::NoPlanApprovalAsk,
            ObservationUnsupportedReason::NoQueuedQuestions,
            ObservationUnsupportedReason::NoNativeChildCost,
            ObservationUnsupportedReason::NoNativeChildOutcome,
            ObservationUnsupportedReason::NoBackgroundShells,
            ObservationUnsupportedReason::NoBackgroundScripts,
            ObservationUnsupportedReason::NoLiveContext,
            ObservationUnsupportedReason::NoAccountLoginSurface,
        ] {
            assert!(
                !reason.applies(spec, None),
                "plugin `{plugin_kind}` must default to may-produce for `{}`",
                reason.id()
            );
        }
        for reason in [
            ObservationUnsupportedReason::NoQuestionAsk,
            ObservationUnsupportedReason::NoNativeChildLifecycle,
            ObservationUnsupportedReason::NoCompactionObservation,
            ObservationUnsupportedReason::NoRealtimeCost,
        ] {
            assert_eq!(
                reason.applies(spec, None),
                !manifest_supported,
                "plugin `{plugin_kind}` manifest fact for `{}`",
                reason.id()
            );
        }
        assert!(
            ObservationUnsupportedReason::NoLivePermissionMode.applies(spec, None),
            "plugin `{plugin_kind}` must read unsupported for `no_live_permission_mode`"
        );
        assert!(
            ObservationUnsupportedReason::NoSessionEndReason.applies(spec, None),
            "plugin `{plugin_kind}` must read unsupported for `no_session_end_reason`"
        );
        assert!(
            ObservationUnsupportedReason::NoRequestRetry.applies(spec, None),
            "plugin `{plugin_kind}` must read unsupported for `no_request_retry`"
        );
    }
}

#[test]
fn every_scenario_bound_element_requires_non_empty_witnesses_and_excludes_not_replay_provable() {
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

    for element in OBSERVATION_ELEMENTS {
        if let Some(check) = element.check {
            assert!(
                !check.witnesses.is_empty(),
                "scenario-bound observation `{}` must carry non-empty witnesses",
                element.id
            );
        }
        assert!(
            validate_element_classification(element, &registered).is_ok(),
            "observation `{}` must pass classification validation",
            element.id
        );
    }

    for (id, row, area, scenario) in [
        ("state.pending_witness", "T1", Area::State, "turn_starts"),
        (
            "live_figures.pending_witness",
            "T2",
            Area::LiveFigures,
            "context_fill",
        ),
        (
            "history.pending_witness",
            "T3",
            Area::History,
            "context_fill",
        ),
        (
            "account.pending_witness",
            "T4",
            Area::Account,
            "account_status",
        ),
        (
            "asks.pending_witness",
            "T5",
            Area::Asks,
            "permission_waiting",
        ),
        (
            "subagents.pending_witness",
            "T6",
            Area::Subagents,
            "native_subagent",
        ),
        (
            "control.pending_witness",
            "T7",
            Area::Control,
            "denial_vs_interrupt",
        ),
    ] {
        let disallowed = ObservationElement::new(
            id,
            row,
            area,
            "Scenario-bound element must carry witnesses.",
        )
        .with_check(scenario, &[]);
        assert!(
            validate_element_classification(&disallowed, &registered)
                .unwrap_err()
                .contains("cannot use empty witnesses"),
            "{area:?} `{id}` must reject empty witnesses"
        );
    }

    let both = ObservationElement::new(
        "subagents.both",
        "T8",
        Area::Subagents,
        "Cannot carry both check and not_replay_provable.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildCost])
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
                "witnesses": [{"auto_review_permission_settled": true}]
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
                "witnesses": [{"untrusted_folder_guidance": true}]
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
        current_tool: Some(samples::CheckpointTool::Present {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        }),
        permission_tool: Some(samples::CheckpointTool::Present {
            name: "Bash".to_owned(),
            target: Some("cargo test".to_owned()),
        }),
        plan_body: Some(samples::CheckpointPlanBody::Present {
            excerpt: "# Plan: ship fix".to_owned(),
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
        CheckWitness::CurrentTool,
        CheckWitness::PermissionTool,
        CheckWitness::PlanBody,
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
    check_current_tool_witnesses(&empty);
    check_permission_tool_witnesses(&empty);
    check_plan_body_witnesses(&empty);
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

    let waiting_open = Checkpoint {
        status: Some(AgentStatus::Waiting),
        open_ask: Some(samples::CheckpointOpenAsk::Present {
            kind: AskKind::Permission,
            ordinal: 1,
        }),
        open_ask_event: Some(samples::CheckpointOpenAskEvent::KeptUnrelatedTool),
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Parent,
            ordinal: 1,
            kind: AskKind::Permission,
            delivery: samples::CheckpointAskDelivery::Blocking,
            detail: Some("Bash: echo ok".to_owned()),
            context: None,
            questions: None,
        }]),
        ..Checkpoint::default()
    };
    for witness in [
        CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission),
        CheckWitness::WaitingAskKeptAfterUnrelatedTool,
    ] {
        assert!(!witness.matches(&empty, Some(0)), "{witness:?} on empty");
        assert!(witness.matches(&waiting_open, Some(0)), "{witness:?}");
    }
    let waiting_kept_parked = Checkpoint {
        open_ask_event: Some(samples::CheckpointOpenAskEvent::KeptParkedTurnEnd),
        ..waiting_open.clone()
    };
    assert!(CheckWitness::WaitingAskKeptAfterParkedTurnEnd.matches(&waiting_kept_parked, Some(0)));
    assert!(
        !CheckWitness::WaitingAskKeptAfterUnrelatedTool.matches(&waiting_kept_parked, Some(0)),
        "parked turn end must not satisfy WaitingAskKeptAfterUnrelatedTool"
    );
    assert!(
        !CheckWitness::WaitingAskKeptAfterParkedTurnEnd.matches(&waiting_open, Some(0)),
        "unrelated tool must not satisfy WaitingAskKeptAfterParkedTurnEnd"
    );
    let waiting_open_no_detail = Checkpoint {
        status: Some(AgentStatus::Waiting),
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Parent,
            ordinal: 1,
            kind: AskKind::Permission,
            delivery: samples::CheckpointAskDelivery::Blocking,
            detail: None,
            context: None,
            questions: None,
        }]),
        ..Checkpoint::default()
    };
    assert!(
        CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission)
            .matches(&waiting_open_no_detail, Some(0)),
        "listed blocking permission without detail must match"
    );
    assert!(
        !CheckWitness::WaitingWithListedBlockingAsk(AskKind::PlanApproval)
            .matches(&waiting_open, Some(0))
    );

    let cleared_idle = Checkpoint {
        status: Some(AgentStatus::Idle),
        open_ask: Some(samples::CheckpointOpenAsk::Absent),
        open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredResume),
        retired_ask_ordinal: Some(1),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::AskRetiredByResume.matches(&cleared_idle, Some(0)));
    assert!(CheckWitness::WaitingAskCleared.matches_steps(&[
        samples::Step::Checkpoint(Box::new(waiting_open.clone())),
        samples::Step::Checkpoint(Box::new(cleared_idle.clone())),
    ]));
    assert!(!CheckWitness::WaitingAskCleared.matches_steps(&[
        samples::Step::Checkpoint(Box::new(cleared_idle.clone())),
        samples::Step::Checkpoint(Box::new(waiting_open.clone())),
    ]));
    assert!(!CheckWitness::WaitingAskCleared.matches_steps(&[
        samples::Step::Checkpoint(Box::new(waiting_open.clone())),
        samples::Step::Checkpoint(Box::new(Checkpoint {
            retired_ask_ordinal: Some(2),
            ..cleared_idle.clone()
        })),
    ]));
    assert!(!CheckWitness::WaitingAskCleared.matches_steps(&[
        samples::Step::Checkpoint(Box::new(waiting_open.clone())),
        samples::Step::Checkpoint(Box::new(Checkpoint {
            retired_ask_ordinal: None,
            ..cleared_idle.clone()
        })),
    ]));
    assert!(
        !CheckWitness::AskRetiredByErrorWithStatusIn(&[AgentStatus::Failed, AgentStatus::Paused])
            .matches(&cleared_idle, Some(0))
    );
    assert!(!CheckWitness::SuccessWithoutOpenAsk.matches(&cleared_idle, Some(0)));

    let cleared_failed = Checkpoint {
        status: Some(AgentStatus::Failed),
        open_ask: Some(samples::CheckpointOpenAsk::Absent),
        open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredErrorTurnEnd),
        ..Checkpoint::default()
    };
    assert!(
        CheckWitness::AskRetiredByErrorWithStatusIn(&[AgentStatus::Failed, AgentStatus::Paused])
            .matches(&cleared_failed, Some(0))
    );
    assert!(!CheckWitness::AskRetiredByResume.matches(&cleared_failed, Some(0)));

    let plain_success = Checkpoint {
        status: Some(AgentStatus::Success),
        open_ask: Some(samples::CheckpointOpenAsk::Absent),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::SuccessWithoutOpenAsk.matches(&plain_success, Some(0)));
    assert!(!CheckWitness::WaitingAskCleared.matches_steps(&[
        samples::Step::Checkpoint(Box::new(waiting_open.clone())),
        samples::Step::Checkpoint(Box::new(plain_success.clone())),
    ]));

    let multi_q = Checkpoint {
        status: Some(AgentStatus::Waiting),
        open_ask: Some(samples::CheckpointOpenAsk::Present {
            kind: AskKind::Question,
            ordinal: 1,
        }),
        extra_questions: Some(1),
        ask_detail_present: Some(false),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::QuestionExtraCount.matches(&multi_q, Some(0)));
    assert!(CheckWitness::WaitingDetailFreeQuestion.matches(&multi_q, Some(0)));

    let queued_running = Checkpoint {
        status: Some(AgentStatus::Running),
        queued_asks: Some(vec![samples::CheckpointQueuedAsk {
            ordinal: 1,
            detail: "Pick?".to_owned(),
        }]),
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Parent,
            ordinal: 1,
            kind: AskKind::Question,
            delivery: samples::CheckpointAskDelivery::Async,
            detail: Some("Pick?".to_owned()),
            context: None,
            questions: None,
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::RunningWithQueuedAsks.matches(&queued_running, Some(0)));

    let ask_negatives: [(CheckWitness, Checkpoint); 15] = [
        (
            CheckWitness::WaitingAskCleared,
            Checkpoint {
                status: Some(AgentStatus::Running),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredOther),
                retired_ask_ordinal: Some(1),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission),
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                listed_asks: Some(vec![]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission),
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Permission,
                    delivery: samples::CheckpointAskDelivery::Async,
                    detail: None,
                    context: None,
                    questions: None,
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission),
            Checkpoint {
                status: Some(AgentStatus::Running),
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Permission,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Bash: echo ok".to_owned()),
                    context: None,
                    questions: None,
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::QuestionExtraCount,
            Checkpoint {
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                extra_questions: Some(0),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::RunningWithQueuedAsks,
            Checkpoint {
                status: Some(AgentStatus::Running),
                queued_asks: Some(Vec::new()),
                listed_asks: Some(Vec::new()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::RunningWithQueuedAsks,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                queued_asks: queued_running.queued_asks.clone(),
                listed_asks: queued_running.listed_asks.clone(),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SuccessWithoutOpenAsk,
            Checkpoint {
                status: Some(AgentStatus::Success),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingAskKeptAfterUnrelatedTool,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::None),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingAskKeptAfterUnrelatedTool,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::KeptOther),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingAskKeptAfterParkedTurnEnd,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::KeptUnrelatedTool),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AskRetiredByErrorWithStatusIn(&[
                AgentStatus::Failed,
                AgentStatus::Paused,
            ]),
            Checkpoint {
                status: Some(AgentStatus::Failed),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredOther),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AskRetiredByResume,
            Checkpoint {
                status: Some(AgentStatus::Idle),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::None),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AskRetiredByResume,
            Checkpoint {
                status: Some(AgentStatus::Idle),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredOther),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::WaitingDetailFreeQuestion,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                ask_detail_present: Some(true),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in ask_negatives {
        assert!(
            !witness.matches(&checkpoint, Some(0)),
            "negative ask checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    for (witness, expected_json) in [
        (
            CheckWitness::WaitingAskCleared,
            json!({ "waiting_ask_cleared": true }),
        ),
        (
            CheckWitness::WaitingWithListedBlockingAsk(AskKind::Permission),
            json!({ "waiting_with_listed_blocking_ask": "permission" }),
        ),
        (
            CheckWitness::WaitingWithListedBlockingAsk(AskKind::PlanApproval),
            json!({ "waiting_with_listed_blocking_ask": "plan_approval" }),
        ),
        (
            CheckWitness::QuestionExtraCount,
            json!({ "question_extra_count": true }),
        ),
        (
            CheckWitness::RunningWithQueuedAsks,
            json!({ "running_with_queued_asks": true }),
        ),
        (
            CheckWitness::SuccessWithoutOpenAsk,
            json!({ "success_without_open_ask": true }),
        ),
        (
            CheckWitness::WaitingAskKeptAfterUnrelatedTool,
            json!({ "waiting_ask_kept_after_unrelated_tool": true }),
        ),
        (
            CheckWitness::AskRetiredByErrorWithStatusIn(&[
                AgentStatus::Failed,
                AgentStatus::Paused,
            ]),
            json!({ "ask_retired_by_error_with_status_in": ["failed", "paused"] }),
        ),
        (
            CheckWitness::AskRetiredByResume,
            json!({ "ask_retired_by_resume": true }),
        ),
        (
            CheckWitness::WaitingAskKeptAfterParkedTurnEnd,
            json!({ "waiting_ask_kept_after_parked_turn_end": true }),
        ),
        (
            CheckWitness::WaitingDetailFreeQuestion,
            json!({ "waiting_detail_free_question": true }),
        ),
        (
            CheckWitness::ListedQuestionWithContext,
            json!({ "listed_question_with_context": true }),
        ),
        (
            CheckWitness::ListedQuestionWithDescribedOption,
            json!({ "listed_question_with_described_option": true }),
        ),
        (
            CheckWitness::ListedQuestionMultiSelect,
            json!({ "listed_question_multi_select": true }),
        ),
        (
            CheckWitness::RecordedAskAnswer,
            json!({ "recorded_ask_answer": true }),
        ),
        (
            CheckWitness::AutoReviewPermissionSettled,
            json!({ "auto_review_permission_settled": true }),
        ),
        (
            CheckWitness::UntrustedFolderGuidance,
            json!({ "untrusted_folder_guidance": true }),
        ),
        (
            CheckWitness::HooksUntrustedWithRemedy,
            json!({ "hooks_untrusted_with_remedy": true }),
        ),
        (
            CheckWitness::NativeChildSettled,
            json!({ "native_child_settled": true }),
        ),
        (
            CheckWitness::NativeChildNamed,
            json!({ "native_child_named": true }),
        ),
        (
            CheckWitness::NativeChildModel,
            json!({ "native_child_model": true }),
        ),
        (
            CheckWitness::NativeChildEffort,
            json!({ "native_child_effort": true }),
        ),
        (
            CheckWitness::NativeChildTokens,
            json!({ "native_child_tokens": true }),
        ),
        (
            CheckWitness::NativeChildWorking,
            json!({ "native_child_working": true }),
        ),
        (
            CheckWitness::NativeChildCompacting,
            json!({ "native_child_compacting": true }),
        ),
        (
            CheckWitness::NativeChildParked,
            json!({ "native_child_parked": true }),
        ),
        (
            CheckWitness::NativeChildStatus(AgentStatus::Failed),
            json!({ "native_child_status": "failed" }),
        ),
        (
            CheckWitness::NativeChildOutcome(crate::agents::SubagentOutcome::Cancelled),
            json!({ "native_child_outcome": "cancelled" }),
        ),
        (
            CheckWitness::NativeChildToolActivity,
            json!({ "native_child_tool_activity": true }),
        ),
        (
            CheckWitness::NativeChildCompactingIsolated,
            json!({ "native_child_compacting_isolated": true }),
        ),
        (
            CheckWitness::NativeChildCompactionCount,
            json!({ "native_child_compaction_count": true }),
        ),
        (
            CheckWitness::ParentParkedRunning,
            json!({ "parent_parked_running": true }),
        ),
        (
            CheckWitness::ParentLeftParked,
            json!({ "parent_left_parked": true }),
        ),
        (
            CheckWitness::BackgroundShellListed,
            json!({ "background_shell_listed": true }),
        ),
        (
            CheckWitness::BackgroundShellRemoved,
            json!({ "background_shell_removed": true }),
        ),
        (
            CheckWitness::BackgroundScriptShown,
            json!({ "background_script_shown": true }),
        ),
        (
            CheckWitness::BackgroundScriptYieldsToOpenAsk,
            json!({ "background_script_yields_to_open_ask": true }),
        ),
        (
            CheckWitness::ChildWaitingDelegated,
            json!({ "child_waiting_delegated": true }),
        ),
        (
            CheckWitness::ChildQuestionListed,
            json!({ "child_question_listed": true }),
        ),
        (
            CheckWitness::ParentWaitClearedByChild,
            json!({ "parent_wait_cleared_by_child": true }),
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            json!({ "interrupted_native_child_stopped": true }),
        ),
        (
            CheckWitness::NativeChildDescription,
            json!({ "native_child_description": true }),
        ),
    ] {
        assert_eq!(serde_json::to_value(witness).unwrap(), expected_json);
    }

    let detailed_question = Checkpoint {
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Parent,
            ordinal: 1,
            kind: AskKind::Question,
            delivery: samples::CheckpointAskDelivery::Blocking,
            detail: Some("Which targets?".to_owned()),
            context: Some("I checked both modules.".to_owned()),
            questions: Some(vec![samples::CheckpointAskQuestion {
                question: "Which targets?".to_owned(),
                options: vec![samples::CheckpointAskOption {
                    label: "Linux".to_owned(),
                    description: Some("Run Linux CI".to_owned()),
                }],
                multi_select: true,
            }]),
        }]),
        recorded_answers: Some(vec![samples::CheckpointRecordedAnswer {
            ask_ordinal: 1,
            answers: vec![samples::CheckpointAskAnswer {
                question: Some("Which targets?".to_owned()),
                chosen: vec!["Linux".to_owned()],
                note: None,
            }],
        }]),
        status: Some(AgentStatus::Running),
        permission_settled: Some(true),
        folder_trust: Some(samples::CheckpointFolderTrust::Undecided {
            answer_location: "/workspace/sample".to_owned(),
        }),
        hook_trust: Some(samples::CheckpointHookTrust::HooksUntrusted {
            hooks: "Stop".to_owned(),
            fix: "run /hooks inside codex and trust the RimZ hooks".to_owned(),
            choice: Some("choose \"Trust all and continue\"".to_owned()),
        }),
        ..Checkpoint::default()
    };
    for witness in [
        CheckWitness::ListedQuestionWithContext,
        CheckWitness::ListedQuestionWithDescribedOption,
        CheckWitness::ListedQuestionMultiSelect,
        CheckWitness::RecordedAskAnswer,
        CheckWitness::AutoReviewPermissionSettled,
        CheckWitness::UntrustedFolderGuidance,
        CheckWitness::HooksUntrustedWithRemedy,
    ] {
        assert!(!witness.matches(&empty, Some(0)), "{witness:?} on empty");
        assert!(witness.matches(&detailed_question, Some(0)), "{witness:?}");
    }
    assert!(CheckWitness::UntrustedFolderGuidance.matches(
        &Checkpoint {
            folder_trust: Some(samples::CheckpointFolderTrust::Restricted {
                answer_location: "/workspace/sample".to_owned(),
            }),
            ..Checkpoint::default()
        },
        Some(0),
    ));

    let task_b_negatives: [(CheckWitness, Checkpoint); 10] = [
        (
            CheckWitness::ListedQuestionWithContext,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Question,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Pick?".to_owned()),
                    context: None,
                    questions: Some(vec![samples::CheckpointAskQuestion {
                        question: "Pick?".to_owned(),
                        options: Vec::new(),
                        multi_select: false,
                    }]),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::ListedQuestionWithDescribedOption,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Question,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Pick?".to_owned()),
                    context: None,
                    questions: Some(vec![samples::CheckpointAskQuestion {
                        question: "Pick?".to_owned(),
                        options: vec![samples::CheckpointAskOption {
                            label: "Yes".to_owned(),
                            description: None,
                        }],
                        multi_select: false,
                    }]),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::ListedQuestionWithDescribedOption,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Permission,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Bash: ls".to_owned()),
                    context: None,
                    questions: Some(vec![samples::CheckpointAskQuestion {
                        question: "Bash: ls".to_owned(),
                        options: vec![samples::CheckpointAskOption {
                            label: "Allow".to_owned(),
                            description: Some("Static permission option".to_owned()),
                        }],
                        multi_select: false,
                    }]),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::ListedQuestionMultiSelect,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Question,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Pick?".to_owned()),
                    context: None,
                    questions: Some(vec![samples::CheckpointAskQuestion {
                        question: "Pick?".to_owned(),
                        options: Vec::new(),
                        multi_select: false,
                    }]),
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::RecordedAskAnswer,
            Checkpoint {
                recorded_answers: Some(Vec::new()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AutoReviewPermissionSettled,
            Checkpoint {
                status: Some(AgentStatus::Running),
                permission_settled: Some(false),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::AutoReviewPermissionSettled,
            Checkpoint {
                status: Some(AgentStatus::Success),
                permission_settled: Some(true),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::UntrustedFolderGuidance,
            Checkpoint {
                folder_trust: Some(samples::CheckpointFolderTrust::Decided),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HooksUntrustedWithRemedy,
            Checkpoint {
                hook_trust: Some(samples::CheckpointHookTrust::HooksMissing),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::HooksUntrustedWithRemedy,
            Checkpoint {
                hook_trust: Some(samples::CheckpointHookTrust::HooksUntrusted {
                    hooks: "Stop".to_owned(),
                    fix: "run /hooks".to_owned(),
                    choice: None,
                }),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in task_b_negatives {
        assert!(
            !witness.matches(&checkpoint, Some(0)),
            "negative Task B checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    check_task_d_and_c14_witnesses(empty);
}

#[inline(never)]
fn check_current_tool_witnesses(empty: &Checkpoint) {
    assert!(!CheckWitness::CurrentTool.matches(empty, Some(0)));
    assert!(
        CheckWitness::CurrentTool.matches(
            &Checkpoint {
                current_tool: Some(samples::CheckpointTool::Present {
                    name: "Bash".to_owned(),
                    target: None,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        "name-only current_tool must satisfy CurrentTool"
    );
    assert_eq!(
        serde_json::to_value(CheckWitness::CurrentTool).unwrap(),
        json!({ "current_tool": true })
    );
    let absent = Checkpoint {
        current_tool: Some(samples::CheckpointTool::Absent),
        ..Checkpoint::default()
    };
    assert!(
        !CheckWitness::CurrentTool.matches(&absent, Some(0)),
        "absent current_tool checkpoint must not match CurrentTool"
    );
}

#[inline(never)]
fn check_permission_tool_witnesses(empty: &Checkpoint) {
    assert!(!CheckWitness::PermissionTool.matches(empty, Some(0)));
    assert!(
        CheckWitness::PermissionTool.matches(
            &Checkpoint {
                permission_tool: Some(samples::CheckpointTool::Present {
                    name: "bash".to_owned(),
                    target: None,
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        "name-only permission_tool must satisfy PermissionTool"
    );
    assert_eq!(
        serde_json::to_value(CheckWitness::PermissionTool).unwrap(),
        json!({ "permission_tool": true })
    );
    let absent = Checkpoint {
        permission_tool: Some(samples::CheckpointTool::Absent),
        ..Checkpoint::default()
    };
    assert!(
        !CheckWitness::PermissionTool.matches(&absent, Some(0)),
        "absent permission_tool checkpoint must not match PermissionTool"
    );
}

#[inline(never)]
fn check_plan_body_witnesses(empty: &Checkpoint) {
    assert!(!CheckWitness::PlanBody.matches(empty, Some(0)));
    assert!(
        CheckWitness::PlanBody.matches(
            &Checkpoint {
                plan_body: Some(samples::CheckpointPlanBody::Present {
                    excerpt: "# Plan: append delta".to_owned(),
                }),
                ..Checkpoint::default()
            },
            Some(0),
        ),
        "non-empty plan_body must satisfy PlanBody"
    );
    assert_eq!(
        serde_json::to_value(CheckWitness::PlanBody).unwrap(),
        json!({ "plan_body": true })
    );
    let absent = Checkpoint {
        plan_body: Some(samples::CheckpointPlanBody::Absent),
        ..Checkpoint::default()
    };
    assert!(
        !CheckWitness::PlanBody.matches(&absent, Some(0)),
        "absent plan_body checkpoint must not match PlanBody"
    );
}

#[inline(never)]
fn check_task_d_and_c14_witnesses(empty: Checkpoint) {
    let working_child = samples::CheckpointSubAgent {
        id: "child-1".to_owned(),
        provider_native: true,
        name: "Explore".to_owned(),
        description: Some("Inspect modules".to_owned()),
        model: Some("claude-haiku-4-5".to_owned()),
        effort: Some("medium".to_owned()),
        tokens: Some(samples::CheckpointSubAgentTokens::Window(2400)),
        status: AgentStatus::Running,
        outcome: None,
        phase: TurnPhase::Reasoning,
        compacting: false,
        compaction_count: 1,
        cost_micro_usd: Some(4200),
        last_activity_offset_ms: Some(1000),
    };
    let working_checkpoint = Checkpoint {
        tool_calls: Some(std::collections::BTreeMap::new()),
        child_tool_calls: Some(std::collections::BTreeMap::from([("Grep".to_owned(), 1)])),
        sub_agents: Some(vec![working_child.clone()]),
        ..Checkpoint::default()
    };
    for witness in [
        CheckWitness::NativeChildStatus(AgentStatus::Running),
        CheckWitness::NativeChildNamed,
        CheckWitness::NativeChildModel,
        CheckWitness::NativeChildEffort,
        CheckWitness::NativeChildTokens,
        CheckWitness::NativeChildWorking,
        CheckWitness::NativeChildToolActivity,
        CheckWitness::NativeChildCompactionCount,
    ] {
        assert!(!witness.matches(&empty, Some(500)), "{witness:?} on empty");
        assert!(
            witness.matches(&working_checkpoint, Some(500)),
            "{witness:?}"
        );
    }

    let settled_child = samples::CheckpointSubAgent {
        status: AgentStatus::Success,
        phase: TurnPhase::Idle,
        ..working_child.clone()
    };
    let failed_child = samples::CheckpointSubAgent {
        id: "child-2".to_owned(),
        status: AgentStatus::Failed,
        phase: TurnPhase::Idle,
        ..working_child.clone()
    };
    let settled_checkpoint = Checkpoint {
        sub_agents: Some(vec![settled_child, failed_child]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::NativeChildSettled.matches(&settled_checkpoint, Some(500)));
    assert!(
        CheckWitness::NativeChildStatus(AgentStatus::Success)
            .matches(&settled_checkpoint, Some(500))
    );
    assert!(
        CheckWitness::NativeChildStatus(AgentStatus::Failed)
            .matches(&settled_checkpoint, Some(500))
    );

    let waiting_child_cp = Checkpoint {
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            status: AgentStatus::Waiting,
            phase: TurnPhase::Idle,
            ..working_child.clone()
        }]),
        delegated_wait: Some(samples::CheckpointDelegatedWait::Present {
            child_id: "child-1".to_owned(),
            handle: "Explore".to_owned(),
            detail: Some("Bash: ls".to_owned()),
        }),
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Child {
                child_id: "child-1".to_owned(),
            },
            ordinal: 1,
            kind: AskKind::Question,
            delivery: samples::CheckpointAskDelivery::Blocking,
            detail: Some("Pick target?".to_owned()),
            context: None,
            questions: None,
        }]),
        ..Checkpoint::default()
    };
    assert!(
        CheckWitness::NativeChildStatus(AgentStatus::Waiting).matches(&waiting_child_cp, Some(500))
    );
    assert!(!CheckWitness::ChildWaitingDelegated.matches(&waiting_child_cp, Some(500)));
    assert!(CheckWitness::ChildQuestionListed.matches(&waiting_child_cp, Some(500)));

    let waiting_child_permission_cp = Checkpoint {
        listed_asks: Some(vec![samples::CheckpointListedAsk {
            owner: samples::CheckpointAskOwner::Child {
                child_id: "child-1".to_owned(),
            },
            ordinal: 1,
            kind: AskKind::Permission,
            delivery: samples::CheckpointAskDelivery::Blocking,
            detail: Some("Bash: ls".to_owned()),
            context: None,
            questions: None,
        }]),
        ..waiting_child_cp.clone()
    };
    assert!(CheckWitness::ChildWaitingDelegated.matches(&waiting_child_permission_cp, Some(500)));
    assert!(!CheckWitness::ChildQuestionListed.matches(&waiting_child_permission_cp, Some(500)));

    let compacting_child_cp = Checkpoint {
        compacting: Some(false),
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            compacting: true,
            ..working_child.clone()
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::NativeChildCompacting.matches(&compacting_child_cp, Some(500)));
    assert!(CheckWitness::NativeChildCompactingIsolated.matches(&compacting_child_cp, Some(500)));
    assert!(!CheckWitness::NativeChildWorking.matches(&compacting_child_cp, Some(500)));

    let parked_child_cp = Checkpoint {
        status: Some(AgentStatus::Running),
        phase: Some(TurnPhase::Parked),
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            phase: TurnPhase::Parked,
            ..working_child.clone()
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::NativeChildParked.matches(&parked_child_cp, Some(500)));
    assert!(!CheckWitness::NativeChildWorking.matches(&parked_child_cp, Some(500)));
    assert!(CheckWitness::ParentParkedRunning.matches(&parked_child_cp, Some(500)));

    let parent_left_parked = Checkpoint {
        phase: Some(TurnPhase::Idle),
        parent_left_parked: Some(true),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::ParentLeftParked.matches(&parent_left_parked, Some(500)));

    let shells_listed = Checkpoint {
        background_shells: Some(vec![samples::CheckpointBackgroundShell {
            label: Some("cargo check".to_owned()),
            started_at_offset_ms: 500,
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::BackgroundShellListed.matches(&shells_listed, Some(500)));

    let shells_removed = Checkpoint {
        background_shells: Some(Vec::new()),
        background_shell_removed_by_report: Some(true),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::BackgroundShellRemoved.matches(&shells_removed, Some(500)));

    let script_shown = Checkpoint {
        shown_scripts: Some(vec![samples::CheckpointShownScript {
            label: "long script".to_owned(),
            started_at_offset_ms: 500,
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::BackgroundScriptShown.matches(&script_shown, Some(500)));

    let script_yields = Checkpoint {
        status: Some(AgentStatus::Waiting),
        open_ask: Some(samples::CheckpointOpenAsk::Present {
            kind: AskKind::Question,
            ordinal: 1,
        }),
        shown_scripts: Some(Vec::new()),
        yielding_scripts: Some(1),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::BackgroundScriptYieldsToOpenAsk.matches(&script_yields, Some(500)));

    let task_c_negatives: [(CheckWitness, Checkpoint, Option<u32>); 15] = [
        (
            CheckWitness::NativeChildStatus(AgentStatus::Running),
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    provider_native: false,
                    ..working_child.clone()
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::NativeChildNamed,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    id: "abcdef12-3456".to_owned(),
                    name: degraded_subagent_label("abcdef12-3456"),
                    ..working_child.clone()
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::NativeChildToolActivity,
            Checkpoint {
                tool_calls: Some(std::collections::BTreeMap::from([("Grep".to_owned(), 1)])),
                child_tool_calls: Some(std::collections::BTreeMap::from([("Grep".to_owned(), 1)])),
                sub_agents: Some(vec![working_child.clone()]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::NativeChildToolActivity,
            Checkpoint {
                tool_calls: Some(std::collections::BTreeMap::new()),
                child_tool_calls: Some(std::collections::BTreeMap::from([("Grep".to_owned(), 1)])),
                sub_agents: Some(vec![working_child.clone()]),
                ..Checkpoint::default()
            },
            Some(1000),
        ),
        (
            CheckWitness::NativeChildCompactingIsolated,
            Checkpoint {
                compacting: Some(true),
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    compacting: true,
                    ..working_child.clone()
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::NativeChildCompactionCount,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    status: AgentStatus::Success,
                    compaction_count: 1,
                    ..working_child.clone()
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::ParentParkedRunning,
            Checkpoint {
                status: Some(AgentStatus::Idle),
                phase: Some(TurnPhase::Parked),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::ParentLeftParked,
            Checkpoint {
                phase: Some(TurnPhase::Idle),
                parent_left_parked: Some(false),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::BackgroundShellListed,
            Checkpoint {
                background_shells: Some(vec![samples::CheckpointBackgroundShell {
                    label: None,
                    started_at_offset_ms: 500,
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::BackgroundShellRemoved,
            Checkpoint {
                background_shells: Some(Vec::new()),
                background_shell_removed_by_report: Some(false),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::BackgroundScriptShown,
            Checkpoint {
                shown_scripts: Some(Vec::new()),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::BackgroundScriptYieldsToOpenAsk,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Present {
                    kind: AskKind::Question,
                    ordinal: 1,
                }),
                shown_scripts: Some(Vec::new()),
                yielding_scripts: Some(0),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::ChildWaitingDelegated,
            Checkpoint {
                sub_agents: Some(vec![working_child]),
                delegated_wait: Some(samples::CheckpointDelegatedWait::Present {
                    child_id: "child-1".to_owned(),
                    handle: "Explore".to_owned(),
                    detail: None,
                }),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::ChildQuestionListed,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Parent,
                    ordinal: 1,
                    kind: AskKind::Question,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Parent Q?".to_owned()),
                    context: None,
                    questions: None,
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
        (
            CheckWitness::ChildQuestionListed,
            Checkpoint {
                listed_asks: Some(vec![samples::CheckpointListedAsk {
                    owner: samples::CheckpointAskOwner::Child {
                        child_id: "child-1".to_owned(),
                    },
                    ordinal: 1,
                    kind: AskKind::Permission,
                    delivery: samples::CheckpointAskDelivery::Blocking,
                    detail: Some("Bash: ls".to_owned()),
                    context: None,
                    questions: None,
                }]),
                ..Checkpoint::default()
            },
            Some(500),
        ),
    ];
    for (witness, checkpoint, prior) in task_c_negatives {
        assert!(
            !witness.matches(&checkpoint, prior),
            "negative Task C checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    let child_with_desc = samples::CheckpointSubAgent {
        id: "child-d".to_owned(),
        provider_native: true,
        name: "Explore".to_owned(),
        description: Some("Inspect lifecycle transitions".to_owned()),
        model: None,
        effort: None,
        tokens: None,
        status: AgentStatus::Running,
        outcome: None,
        phase: TurnPhase::Reasoning,
        compacting: false,
        compaction_count: 0,
        cost_micro_usd: None,
        last_activity_offset_ms: Some(1000),
    };
    let cleared_parent_wait = Checkpoint {
        status: Some(AgentStatus::Running),
        open_ask: Some(samples::CheckpointOpenAsk::Absent),
        open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredSubagentAskAnswered),
        sub_agents: Some(vec![child_with_desc.clone()]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::ParentWaitClearedByChild.matches(&cleared_parent_wait, Some(500)));
    assert!(CheckWitness::NativeChildDescription.matches(&cleared_parent_wait, Some(500)));

    let stopped_without_hook = Checkpoint {
        interrupted_native_children: Some(vec![child_with_desc.id.clone()]),
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            status: AgentStatus::Success,
            phase: TurnPhase::Idle,
            ..child_with_desc.clone()
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::InterruptedNativeChildStopped.matches(&stopped_without_hook, Some(500)));
    let stopped_idle = Checkpoint {
        interrupted_native_children: Some(vec![child_with_desc.id.clone()]),
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            status: AgentStatus::Idle,
            phase: TurnPhase::Idle,
            ..child_with_desc.clone()
        }]),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::InterruptedNativeChildStopped.matches(&stopped_idle, Some(500)));

    let task_d_negatives = [
        (
            CheckWitness::ParentWaitClearedByChild,
            Checkpoint {
                status: Some(AgentStatus::Waiting),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredSubagentAskAnswered),
                sub_agents: Some(vec![child_with_desc.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::ParentWaitClearedByChild,
            Checkpoint {
                status: Some(AgentStatus::Running),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredOther),
                sub_agents: Some(vec![child_with_desc.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::ParentWaitClearedByChild,
            Checkpoint {
                status: Some(AgentStatus::Running),
                open_ask: Some(samples::CheckpointOpenAsk::Absent),
                open_ask_event: Some(samples::CheckpointOpenAskEvent::RetiredSubagentAskAnswered),
                sub_agents: Some(Vec::new()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            Checkpoint {
                interrupted_native_children: Some(vec![child_with_desc.id.clone()]),
                sub_agents: Some(vec![child_with_desc.clone()]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            Checkpoint {
                interrupted_native_children: Some(vec![child_with_desc.id.clone()]),
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    status: AgentStatus::Waiting,
                    phase: TurnPhase::Idle,
                    ..child_with_desc.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            Checkpoint {
                interrupted_native_children: Some(Vec::new()),
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    status: AgentStatus::Success,
                    phase: TurnPhase::Idle,
                    ..child_with_desc.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            Checkpoint {
                interrupted_native_children: Some(vec![child_with_desc.id.clone()]),
                sub_agents: Some(Vec::new()),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::InterruptedNativeChildStopped,
            Checkpoint {
                interrupted_native_children: Some(vec!["other-child".to_owned()]),
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    status: AgentStatus::Success,
                    phase: TurnPhase::Idle,
                    ..child_with_desc.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::NativeChildDescription,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    description: None,
                    ..child_with_desc.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::NativeChildDescription,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    description: Some("   ".to_owned()),
                    ..child_with_desc
                }]),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in task_d_negatives {
        assert!(!witness.matches(&empty, Some(500)), "{witness:?} on empty");
        assert!(
            !witness.matches(&checkpoint, Some(500)),
            "negative subagent checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    let c14_positive = Checkpoint {
        status: Some(AgentStatus::Idle),
        turn_interrupted: Some(true),
        ..Checkpoint::default()
    };
    assert!(CheckWitness::IdleAfterTurnInterrupted.matches(&c14_positive, Some(500)));
    assert_eq!(
        serde_json::to_value(CheckWitness::IdleAfterTurnInterrupted).unwrap(),
        serde_json::json!({ "idle_after_turn_interrupted": true })
    );
    for negative in [
        empty,
        Checkpoint {
            status: Some(AgentStatus::Idle),
            turn_interrupted: Some(false),
            ..Checkpoint::default()
        },
        Checkpoint {
            status: Some(AgentStatus::Idle),
            turn_interrupted: None,
            ..Checkpoint::default()
        },
        Checkpoint {
            status: Some(AgentStatus::Running),
            turn_interrupted: Some(true),
            ..Checkpoint::default()
        },
        Checkpoint {
            status: Some(AgentStatus::Success),
            turn_interrupted: Some(true),
            ..Checkpoint::default()
        },
    ] {
        assert!(
            !CheckWitness::IdleAfterTurnInterrupted.matches(&negative, Some(500)),
            "negative C14 checkpoint {negative:?} must not match IdleAfterTurnInterrupted"
        );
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

#[test]
fn subagent_cost_and_dedup_witnesses_match_and_serialize() {
    let empty = Checkpoint::default();
    let priced_child = samples::CheckpointSubAgent {
        id: "child-cost".to_owned(),
        provider_native: true,
        name: "Explore".to_owned(),
        description: Some("Audit spend".to_owned()),
        model: Some("claude-sonnet-4-6".to_owned()),
        effort: Some("medium".to_owned()),
        tokens: Some(samples::CheckpointSubAgentTokens::Window(1_000)),
        status: AgentStatus::Running,
        outcome: None,
        phase: TurnPhase::Reasoning,
        compacting: false,
        compaction_count: 0,
        cost_micro_usd: Some(6_000),
        last_activity_offset_ms: Some(1_000),
    };
    let positive = Checkpoint {
        sub_agents: Some(vec![priced_child.clone()]),
        subagent_heading: Some(samples::CheckpointSubAgentHeading {
            count: 1,
            cost_micro_usd: Some(6_000),
        }),
        subagent_turn_dedup: Some(samples::CheckpointSubagentTurnDedup {
            raw_tokens: 3_000,
            raw_usd_micros: 15_000,
            raw_child_tokens: 1_800,
            raw_child_usd_micros: 9_000,
            stats_tokens: 1_800,
            stats_usd_micros: 9_000,
            stats_child_tokens: 600,
            stats_child_usd_micros: 3_000,
            effort_tokens: 1_800,
            effort_usd_micros: 9_000,
            effort_subagent_tokens: 600,
            effort_subagent_usd_micros: 3_000,
        }),
        ..Checkpoint::default()
    };

    assert!(CheckWitness::NativeChildCost.matches(&positive, Some(500)));
    assert!(CheckWitness::SubagentHeadingCountAndCost.matches(&positive, Some(500)));
    assert!(CheckWitness::SubagentTurnDedup.matches(&positive, Some(500)));

    let negatives = [
        (
            CheckWitness::NativeChildCost,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    cost_micro_usd: None,
                    ..priced_child.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::NativeChildCost,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    cost_micro_usd: Some(0),
                    ..priced_child.clone()
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::NativeChildCost,
            Checkpoint {
                sub_agents: Some(vec![samples::CheckpointSubAgent {
                    provider_native: false,
                    ..priced_child
                }]),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentHeadingCountAndCost,
            Checkpoint {
                subagent_heading: Some(samples::CheckpointSubAgentHeading {
                    count: 0,
                    cost_micro_usd: Some(6_000),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentHeadingCountAndCost,
            Checkpoint {
                subagent_heading: Some(samples::CheckpointSubAgentHeading {
                    count: 1,
                    cost_micro_usd: None,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentHeadingCountAndCost,
            Checkpoint {
                subagent_heading: Some(samples::CheckpointSubAgentHeading {
                    count: 1,
                    cost_micro_usd: Some(0),
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentTurnDedup,
            Checkpoint {
                subagent_turn_dedup: Some(samples::CheckpointSubagentTurnDedup {
                    raw_tokens: 3_000,
                    raw_usd_micros: 15_000,
                    raw_child_tokens: 1_800,
                    raw_child_usd_micros: 9_000,
                    stats_tokens: 3_000,
                    stats_usd_micros: 15_000,
                    stats_child_tokens: 1_800,
                    stats_child_usd_micros: 9_000,
                    effort_tokens: 3_000,
                    effort_usd_micros: 15_000,
                    effort_subagent_tokens: 1_800,
                    effort_subagent_usd_micros: 9_000,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentTurnDedup,
            Checkpoint {
                subagent_turn_dedup: Some(samples::CheckpointSubagentTurnDedup {
                    raw_tokens: 3_000,
                    raw_usd_micros: 0,
                    raw_child_tokens: 1_800,
                    raw_child_usd_micros: 0,
                    stats_tokens: 1_800,
                    stats_usd_micros: 0,
                    stats_child_tokens: 600,
                    stats_child_usd_micros: 0,
                    effort_tokens: 1_800,
                    effort_usd_micros: 0,
                    effort_subagent_tokens: 600,
                    effort_subagent_usd_micros: 0,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentTurnDedup,
            Checkpoint {
                subagent_turn_dedup: Some(samples::CheckpointSubagentTurnDedup {
                    raw_tokens: 3_000,
                    raw_usd_micros: 15_000,
                    raw_child_tokens: 1_800,
                    raw_child_usd_micros: 9_000,
                    stats_tokens: 1_800,
                    stats_usd_micros: 9_000,
                    stats_child_tokens: 1_800,
                    stats_child_usd_micros: 9_000,
                    effort_tokens: 1_800,
                    effort_usd_micros: 9_000,
                    effort_subagent_tokens: 1_800,
                    effort_subagent_usd_micros: 9_000,
                }),
                ..Checkpoint::default()
            },
        ),
        (
            CheckWitness::SubagentTurnDedup,
            Checkpoint {
                subagent_turn_dedup: Some(samples::CheckpointSubagentTurnDedup {
                    raw_tokens: 3_000,
                    raw_usd_micros: 15_000,
                    raw_child_tokens: 1_800,
                    raw_child_usd_micros: 9_000,
                    stats_tokens: 1_800,
                    stats_usd_micros: 9_000,
                    stats_child_tokens: 600,
                    stats_child_usd_micros: 3_000,
                    effort_tokens: 1_200,
                    effort_usd_micros: 6_000,
                    effort_subagent_tokens: 0,
                    effort_subagent_usd_micros: 0,
                }),
                ..Checkpoint::default()
            },
        ),
    ];
    for (witness, checkpoint) in negatives {
        assert!(!witness.matches(&empty, Some(500)), "{witness:?} on empty");
        assert!(
            !witness.matches(&checkpoint, Some(500)),
            "negative subagent checkpoint {checkpoint:?} must not match {witness:?}"
        );
    }

    for (witness, expected_json) in [
        (
            CheckWitness::SubagentTurnDedup,
            json!({ "subagent_turn_dedup": true }),
        ),
        (
            CheckWitness::NativeChildCost,
            json!({ "native_child_cost": true }),
        ),
        (
            CheckWitness::SubagentHeadingCountAndCost,
            json!({ "subagent_heading_count_and_cost": true }),
        ),
    ] {
        assert_eq!(serde_json::to_value(witness).unwrap(), expected_json);
    }
}

mod reference_docs {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::Path;
    use std::sync::OnceLock;

    use pulldown_cmark::{Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};
    use serde::Deserialize;

    use super::{BUILTINS, OBSERVATION_ELEMENTS, ObservationElement, samples};

    const UNTESTED_CATEGORIES: &[&str] = &[
        "login ruling",
        "no working credential",
        "no trigger",
        "reader gap",
        "not captured",
    ];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ScenarioCell<'a> {
        Empty,
        Slug(&'a str),
        Untested(&'a str),
    }

    #[derive(Deserialize)]
    struct ReportSnapshot {
        adapters: Vec<ReportAdapter>,
    }

    #[derive(Deserialize)]
    struct ReportAdapter {
        kind: String,
        tested_version: Option<String>,
        versions: Vec<ReportVersion>,
    }

    #[derive(Deserialize)]
    struct ReportVersion {
        version: String,
        elements: BTreeMap<String, ReportElementState>,
    }

    #[derive(Deserialize)]
    struct ReportElementState {
        state: String,
    }

    #[derive(Debug)]
    enum CellPart {
        Text(String),
        Code(String),
        Link {
            link_type: LinkType,
            dest_url: String,
            label: String,
        },
    }

    #[derive(Default)]
    struct ParsedTable {
        headers: Vec<Vec<CellPart>>,
        rows: Vec<Vec<Vec<CellPart>>>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum UpstreamSurface {
        Anchored,
        NoUpstreamSurface,
    }

    fn corpus_scenarios_by_adapter() -> &'static BTreeMap<String, BTreeSet<String>> {
        static BY_ADAPTER: OnceLock<BTreeMap<String, BTreeSet<String>>> = OnceLock::new();
        BY_ADAPTER.get_or_init(|| {
            let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for entry in samples::corpus().expect("checked-in sample corpus loads") {
                map.entry(entry.sample.adapter)
                    .or_default()
                    .insert(entry.sample.scenario);
            }
            map
        })
    }

    fn observed_elements_from_snapshot(
        snapshot: &ReportSnapshot,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for adapter in &snapshot.adapters {
            let entry = map.entry(adapter.kind.clone()).or_default();
            let Some(tested_version) = adapter.tested_version.as_deref() else {
                continue;
            };
            let Some(version) = adapter
                .versions
                .iter()
                .find(|entry| entry.version == tested_version)
            else {
                continue;
            };
            for (element_id, status) in &version.elements {
                if status.state == "observed" {
                    entry.insert(element_id.clone());
                }
            }
        }
        map
    }

    fn observed_elements_by_adapter() -> &'static BTreeMap<String, BTreeSet<String>> {
        static BY_ADAPTER: OnceLock<BTreeMap<String, BTreeSet<String>>> = OnceLock::new();
        BY_ADAPTER.get_or_init(|| {
            let path =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agents/support_report/report.json");
            let raw = fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            let snapshot: ReportSnapshot = serde_json::from_str(&raw)
                .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()));
            observed_elements_from_snapshot(&snapshot)
        })
    }

    fn push_cell_text(cell: &mut Vec<CellPart>, text: &str) {
        if let Some(CellPart::Text(prev)) = cell.last_mut() {
            prev.push_str(text);
        } else {
            cell.push(CellPart::Text(text.to_owned()));
        }
    }

    fn extract_element_sources_tables(markdown: &str) -> (usize, Vec<ParsedTable>) {
        let mut section_count = 0usize;
        let mut in_section = false;
        let mut in_heading: Option<(HeadingLevel, String)> = None;
        let mut tables = Vec::new();
        let mut current_table: Option<ParsedTable> = None;
        let mut in_head = false;
        let mut current_row: Vec<Vec<CellPart>> = Vec::new();
        let mut current_cell: Option<Vec<CellPart>> = None;
        let mut active_link: Option<(LinkType, String, String)> = None;

        for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
            match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    if in_section && matches!(level, HeadingLevel::H1 | HeadingLevel::H2) {
                        in_section = false;
                    }
                    in_heading = Some((level, String::new()));
                    continue;
                }
                Event::End(TagEnd::Heading(level)) => {
                    if let Some((start_level, text)) = in_heading.take()
                        && start_level == HeadingLevel::H2
                        && level == HeadingLevel::H2
                        && text.trim() == "Element sources"
                    {
                        section_count += 1;
                        in_section = true;
                    }
                    continue;
                }
                other if in_heading.is_some() => {
                    if let Some((_, heading_text)) = in_heading.as_mut() {
                        match other {
                            Event::Text(text) | Event::Code(text) => heading_text.push_str(&text),
                            Event::SoftBreak | Event::HardBreak => heading_text.push(' '),
                            _ => {}
                        }
                    }
                    continue;
                }
                _ if !in_section => continue,
                Event::Start(Tag::Table(_)) => {
                    current_table = Some(ParsedTable::default());
                }
                Event::End(TagEnd::Table) => {
                    if let Some(table) = current_table.take() {
                        tables.push(table);
                    }
                }
                Event::Start(Tag::TableHead) => {
                    in_head = true;
                    current_row.clear();
                }
                Event::End(TagEnd::TableHead) => {
                    if let Some(table) = current_table.as_mut() {
                        table.headers = std::mem::take(&mut current_row);
                    }
                    in_head = false;
                }
                Event::Start(Tag::TableRow) => {
                    current_row.clear();
                }
                Event::End(TagEnd::TableRow) => {
                    if let Some(table) = current_table.as_mut() {
                        if in_head {
                            table.headers = std::mem::take(&mut current_row);
                        } else {
                            table.rows.push(std::mem::take(&mut current_row));
                        }
                    }
                }
                Event::Start(Tag::TableCell) => {
                    current_cell = Some(Vec::new());
                    active_link = None;
                }
                Event::End(TagEnd::TableCell) => {
                    if let Some(cell) = current_cell.take() {
                        current_row.push(cell);
                    }
                    active_link = None;
                }
                other => {
                    let Some(cell) = current_cell.as_mut() else {
                        continue;
                    };
                    match other {
                        Event::Start(Tag::Link {
                            link_type,
                            dest_url,
                            ..
                        }) => {
                            active_link = Some((link_type, dest_url.into_string(), String::new()));
                        }
                        Event::End(TagEnd::Link) => {
                            if let Some((link_type, dest_url, label)) = active_link.take() {
                                cell.push(CellPart::Link {
                                    link_type,
                                    dest_url,
                                    label,
                                });
                            }
                        }
                        Event::Text(text) => {
                            if let Some((_, _, label)) = active_link.as_mut() {
                                label.push_str(&text);
                            } else {
                                push_cell_text(cell, &text);
                            }
                        }
                        Event::Code(code) => {
                            if let Some((_, _, label)) = active_link.as_mut() {
                                label.push_str(&code);
                            } else {
                                cell.push(CellPart::Code(code.into_string()));
                            }
                        }
                        Event::SoftBreak | Event::HardBreak => {
                            if let Some((_, _, label)) = active_link.as_mut() {
                                label.push(' ');
                            } else {
                                push_cell_text(cell, " ");
                            }
                        }
                        Event::Html(html) | Event::InlineHtml(html) => {
                            if let Some((_, _, label)) = active_link.as_mut() {
                                label.push_str(&html);
                            } else {
                                push_cell_text(cell, &html);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        (section_count, tables)
    }

    fn cell_plain_text(parts: &[CellPart]) -> String {
        let mut out = String::new();
        for part in parts {
            match part {
                CellPart::Text(text) | CellPart::Code(text) => out.push_str(text),
                CellPart::Link { label, .. } => out.push_str(label),
            }
        }
        out.trim().to_owned()
    }

    fn parse_single_backtick_cell(parts: &[CellPart]) -> Result<Option<&str>, ()> {
        let mut code_span: Option<&str> = None;
        for part in parts {
            match part {
                CellPart::Text(text) if text.trim().is_empty() => {}
                CellPart::Code(code) if code_span.is_none() => {
                    let trimmed = code.trim();
                    if trimmed.is_empty() || trimmed != code.as_str() {
                        return Err(());
                    }
                    code_span = Some(trimmed);
                }
                _ => return Err(()),
            }
        }
        Ok(code_span)
    }

    fn parse_scenario_cell(parts: &[CellPart]) -> Result<ScenarioCell<'_>, String> {
        if let Ok(code_span) = parse_single_backtick_cell(parts) {
            return Ok(match code_span {
                Some(slug) => ScenarioCell::Slug(slug),
                None => ScenarioCell::Empty,
            });
        }
        let invalid_shape = || {
            "Scenario cell must be empty, a single backtick-wrapped scenario slug, or `untested: <category>` (with optional ` (<detail>)`)"
                .to_owned()
        };
        let [CellPart::Text(raw)] = parts else {
            return Err(invalid_shape());
        };
        let trimmed = raw.trim();
        let Some(after_colon) = trimmed.strip_prefix("untested:") else {
            return Err(invalid_shape());
        };
        if after_colon.trim().is_empty() {
            return Err("Scenario cell `untested:` must name a reason category".to_owned());
        }
        let Some(rest) = after_colon.strip_prefix(' ') else {
            return Err(
                "Scenario cell `untested:` must be followed by a space and a reason category"
                    .to_owned(),
            );
        };
        let category = if let Some((cat, detail_with_close)) = rest.split_once(" (") {
            let Some(detail) = detail_with_close.strip_suffix(')') else {
                return Err(format!(
                    "Scenario cell `{trimmed}` has malformed detail; expected `untested: <category> (<detail>)`"
                ));
            };
            if detail.trim().is_empty() {
                return Err(format!(
                    "Scenario cell `{trimmed}` detail in parentheses must not be empty"
                ));
            }
            if detail.contains('(') || detail.contains(')') {
                return Err(format!(
                    "Scenario cell `{trimmed}` has malformed detail; expected `untested: <category> (<detail>)`"
                ));
            }
            cat
        } else if rest.contains('(') || rest.contains(')') {
            return Err(format!(
                "Scenario cell `{trimmed}` has malformed detail; expected `untested: <category> (<detail>)`"
            ));
        } else {
            rest
        };
        if !UNTESTED_CATEGORIES.contains(&category) {
            return Err(format!(
                "Scenario cell has unknown untested category `{category}`; expected one of: {}",
                UNTESTED_CATEGORIES.join(", ")
            ));
        }
        Ok(ScenarioCell::Untested(trimmed))
    }

    fn starts_with_no_upstream_surface(parts: &[CellPart]) -> bool {
        let Some(first) = parts.iter().find(|part| match part {
            CellPart::Text(text) => !text.trim().is_empty(),
            _ => true,
        }) else {
            return false;
        };
        let CellPart::Text(text) = first else {
            return false;
        };
        let Some(rest) = text.trim_start().strip_prefix("no upstream surface") else {
            return false;
        };
        rest.chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
    }

    fn is_same_doc_anchor_link(link_type: LinkType, dest_url: &str, label: &str) -> bool {
        link_type == LinkType::Inline
            && !label.trim().is_empty()
            && dest_url
                .strip_prefix('#')
                .is_some_and(|frag| !frag.is_empty() && !frag.chars().any(char::is_whitespace))
    }

    fn is_valid_source_link(link_type: LinkType, dest_url: &str, label: &str) -> bool {
        let url = dest_url.trim();
        if url.is_empty() || url.chars().any(char::is_whitespace) || label.trim().is_empty() {
            return false;
        }
        match link_type {
            LinkType::Inline => url.strip_prefix('#').is_none_or(|frag| !frag.is_empty()),
            LinkType::Autolink => url.starts_with("http://") || url.starts_with("https://"),
            _ => false,
        }
    }

    fn classify_upstream_surface(parts: &[CellPart]) -> Result<UpstreamSurface, &'static str> {
        let links: Vec<(LinkType, &str, &str)> = parts
            .iter()
            .filter_map(|part| match part {
                CellPart::Link {
                    link_type,
                    dest_url,
                    label,
                } => Some((*link_type, dest_url.as_str(), label.as_str())),
                _ => None,
            })
            .collect();

        if starts_with_no_upstream_surface(parts) {
            if !links.is_empty()
                && links.iter().all(|(link_type, dest_url, label)| {
                    is_valid_source_link(*link_type, dest_url, label)
                })
            {
                return Ok(UpstreamSurface::NoUpstreamSurface);
            }
            return Err("Upstream surface `no upstream surface` must include a cited source link");
        }

        let has_same_doc_anchor = links.iter().any(|(link_type, dest_url, label)| {
            is_same_doc_anchor_link(*link_type, dest_url, label)
        });
        let all_links_valid = links
            .iter()
            .all(|(link_type, dest_url, label)| is_valid_source_link(*link_type, dest_url, label));
        if has_same_doc_anchor && all_links_valid {
            Ok(UpstreamSurface::Anchored)
        } else {
            Err(
                "Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
            )
        }
    }

    fn check_reference_doc_element_sources(
        kind: &str,
        markdown: &str,
        observed_elements: &BTreeSet<String>,
    ) -> Result<(), String> {
        let doc = format!("docs/externals/agent-adapter/{kind}-reference.md");
        let (section_count, tables) = extract_element_sources_tables(markdown);
        if section_count == 0 {
            return Ok(());
        }
        if section_count > 1 {
            return Err(format!("{doc}: duplicate `## Element sources` section"));
        }
        if tables.is_empty() {
            return Err(format!(
                "{doc}: `## Element sources` section must contain one table"
            ));
        }
        if tables.len() > 1 {
            return Err(format!(
                "{doc}: `## Element sources` section must contain only one table, found {}",
                tables.len()
            ));
        }

        let table = &tables[0];
        let headers: Vec<String> = table
            .headers
            .iter()
            .map(|cell| cell_plain_text(cell))
            .collect();
        if headers.as_slice() != ["Element", "Upstream surface", "Scenario"] {
            return Err(format!(
                "{doc}: `## Element sources` header must be `Element | Upstream surface | Scenario`, got `{}`",
                headers.join(" | ")
            ));
        }
        if table.rows.is_empty() {
            return Err(format!(
                "{doc}: `## Element sources` table must contain at least one row"
            ));
        }

        let observations: BTreeMap<&'static str, &'static ObservationElement> =
            OBSERVATION_ELEMENTS
                .iter()
                .map(|element| (element.id, element))
                .collect();
        let registered_scenarios: BTreeSet<&'static str> =
            samples::SCENARIOS.iter().map(|spec| spec.slug).collect();

        let mut seen_elements = BTreeSet::new();
        let mut referenced_scenarios = BTreeSet::new();
        let mut violations = Vec::new();

        for (row_idx, row) in table.rows.iter().enumerate() {
            let row_num = row_idx + 1;
            if row.len() != 3 {
                violations.push(format!(
                    "{doc}: row {row_num}: expected 3 columns, got {}",
                    row.len()
                ));
                continue;
            }

            let raw_label = cell_plain_text(&row[0]);
            let row_label = if raw_label.is_empty() {
                "<empty>"
            } else {
                raw_label.as_str()
            };

            let element = match parse_single_backtick_cell(&row[0]) {
                Ok(Some(id)) => match observations.get(id) {
                    Some(&obs) => {
                        if !seen_elements.insert(obs.id) {
                            violations.push(format!(
                                "{doc}: row {row_num} ({id}): duplicate catalog observation element id `{id}`"
                            ));
                        }
                        if obs.applicability.excepts(kind) {
                            violations.push(format!(
                                "{doc}: row {row_num} ({id}): element `{id}` is not applicable to `{kind}`"
                            ));
                            None
                        } else {
                            Some(obs)
                        }
                    }
                    None => {
                        violations.push(format!(
                            "{doc}: row {row_num} ({id}): element `{id}` is not a catalog observation element id"
                        ));
                        None
                    }
                },
                Ok(None) | Err(()) => {
                    violations.push(format!(
                        "{doc}: row {row_num} ({row_label}): Element cell must be a single backtick-wrapped catalog observation element id"
                    ));
                    None
                }
            };

            let surface = classify_upstream_surface(&row[1]);
            if let Err(reason) = surface {
                violations.push(format!("{doc}: row {row_num} ({row_label}): {reason}"));
            }

            match parse_scenario_cell(&row[2]) {
                Err(reason) => {
                    violations.push(format!("{doc}: row {row_num} ({row_label}): {reason}"));
                }
                Ok(ScenarioCell::Slug(slug)) => {
                    if !registered_scenarios.contains(slug) {
                        violations.push(format!(
                            "{doc}: row {row_num} ({row_label}): scenario `{slug}` is missing from samples::SCENARIOS"
                        ));
                    } else if matches!(surface, Ok(UpstreamSurface::NoUpstreamSurface)) {
                        violations.push(format!(
                            "{doc}: row {row_num} ({row_label}): Scenario cell must be empty for `no upstream surface`, got `{slug}`"
                        ));
                    } else if let Some(obs) = element {
                        match obs.check {
                            Some(check) if check.scenario != slug => {
                                violations.push(format!(
                                    "{doc}: row {row_num} ({row_label}): scenario `{slug}` does not match catalog check scenario `{}` for `{}`",
                                    check.scenario, obs.id
                                ));
                            }
                            Some(check) => {
                                referenced_scenarios.insert(check.scenario.to_owned());
                                if !observed_elements.contains(obs.id) {
                                    violations.push(format!(
                                        "{doc}: row {row_num} ({row_label}): element `{}` is not observed in support_report/report.json for `{kind}`, so Scenario cell must use `untested: <category>` instead of `{slug}`",
                                        obs.id
                                    ));
                                }
                            }
                            None => {
                                violations.push(format!(
                                    "{doc}: row {row_num} ({row_label}): element `{}` has no catalog check, so Scenario cell must be empty, got `{slug}`",
                                    obs.id
                                ));
                            }
                        }
                    }
                }
                Ok(ScenarioCell::Untested(raw)) => {
                    if matches!(surface, Ok(UpstreamSurface::NoUpstreamSurface)) {
                        violations.push(format!(
                            "{doc}: row {row_num} ({row_label}): Scenario cell must be empty for `no upstream surface`, got `{raw}`"
                        ));
                    } else if let Some(obs) = element {
                        match obs.check {
                            Some(check) => {
                                referenced_scenarios.insert(check.scenario.to_owned());
                                if observed_elements.contains(obs.id) {
                                    violations.push(format!(
                                        "{doc}: row {row_num} ({row_label}): element `{}` is observed in support_report/report.json for `{kind}`, so Scenario cell must be `{}` instead of `{raw}`",
                                        obs.id, check.scenario
                                    ));
                                }
                            }
                            None => {
                                violations.push(format!(
                                    "{doc}: row {row_num} ({row_label}): element `{}` has no catalog check, so Scenario cell must be empty, got `{raw}`",
                                    obs.id
                                ));
                            }
                        }
                    }
                }
                Ok(ScenarioCell::Empty) => {
                    if matches!(surface, Ok(UpstreamSurface::Anchored))
                        && let Some(obs) = element
                        && let Some(check) = obs.check
                    {
                        if observed_elements.contains(obs.id) {
                            violations.push(format!(
                                "{doc}: row {row_num} ({row_label}): Scenario cell is empty, expected `{}` for `{}`",
                                check.scenario, obs.id
                            ));
                        } else {
                            violations.push(format!(
                                "{doc}: row {row_num} ({row_label}): Scenario cell is empty, expected `untested: <category>` for unobserved `{}`",
                                obs.id
                            ));
                        }
                    }
                }
            }
        }

        if let Some(sampled) = corpus_scenarios_by_adapter().get(kind) {
            for scenario in sampled {
                if !referenced_scenarios.contains(scenario.as_str()) {
                    violations.push(format!(
                        "{doc}: checked-in sample scenario `{scenario}` for `{kind}` appears in no `## Element sources` row"
                    ));
                }
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations.join("\n"))
        }
    }

    struct ClaudeFixtureParts {
        covered_rows: Vec<(String, &'static str, String)>,
        extra_checked_for_no_surface: &'static ObservationElement,
        extra_checked_for_mutation: &'static ObservationElement,
        extra_checked_unobserved_in_base: &'static ObservationElement,
        extra_checked_for_unobserved_mutation: &'static ObservationElement,
        excepted_for_claude: &'static ObservationElement,
        observed_elements: BTreeSet<String>,
    }

    fn claude_fixture_parts() -> ClaudeFixtureParts {
        let scenarios = corpus_scenarios_by_adapter()
            .get("claude")
            .expect("claude has checked-in samples");
        assert!(
            scenarios.len() >= 2,
            "claude must have at least two checked-in sample scenarios"
        );

        let mut used_ids = BTreeSet::new();
        let mut covered_rows = Vec::new();
        let mut observed_elements = BTreeSet::new();
        for (idx, scenario) in scenarios.iter().enumerate() {
            let element = OBSERVATION_ELEMENTS
                .iter()
                .find(|obs| {
                    !obs.applicability.excepts("claude")
                        && obs.check.is_some_and(|check| check.scenario == scenario)
                })
                .unwrap_or_else(|| panic!("no catalog element checks scenario `{scenario}`"));
            used_ids.insert(element.id);
            if idx != 1 {
                observed_elements.insert(element.id.to_owned());
            }
            let surface = if idx == 0 {
                "[Hooks](#hooks), [Statusline](#statusline)".to_owned()
            } else {
                "[Hooks](#hooks)".to_owned()
            };
            covered_rows.push((scenario.clone(), element.id, surface));
        }

        let mut extra_checked = OBSERVATION_ELEMENTS.iter().filter(|obs| {
            !obs.applicability.excepts("claude")
                && obs.check.is_some()
                && !used_ids.contains(obs.id)
        });
        let extra_checked_for_no_surface = extra_checked
            .next()
            .expect("at least one extra checked element exists");
        let extra_checked_for_mutation = extra_checked
            .next()
            .expect("at least two extra checked elements exist");
        let extra_checked_unobserved_in_base = extra_checked
            .next()
            .expect("at least three extra checked elements exist");
        let extra_checked_for_unobserved_mutation = extra_checked
            .next()
            .expect("at least four extra checked elements exist");
        observed_elements.insert(extra_checked_for_mutation.id.to_owned());
        let excepted_for_claude = OBSERVATION_ELEMENTS
            .iter()
            .find(|obs| obs.applicability.excepts("claude"))
            .expect("at least one observation element excepts claude");

        ClaudeFixtureParts {
            covered_rows,
            extra_checked_for_no_surface,
            extra_checked_for_mutation,
            extra_checked_unobserved_in_base,
            extra_checked_for_unobserved_mutation,
            excepted_for_claude,
            observed_elements,
        }
    }

    fn build_doc_with_rows(rows: &[String]) -> String {
        let mut doc = String::from(
            "# Claude Code protocol reference\n\n\
             ## Upstream sources\n\n\
             | Surface | Source |\n\
             | --- | --- |\n\
             | Hooks | <https://code.claude.com/docs/en/hooks> |\n\n\
             ```markdown\n\
             ## Element sources\n\n\
             | Not | A | Real table |\n\
             ```\n\n\
             ## Hooks\n\n\
             ## Statusline\n\n\
             ## Sessions\n\n\
             ## Element sources\n\n\
             | Element | Upstream surface | Scenario |\n\
             | --- | --- | --- |\n",
        );
        for row in rows {
            doc.push_str(row);
            doc.push('\n');
        }
        doc.push_str("\n## Project skills\n\n| Key | Value |\n| --- | --- |\n| a | b |\n");
        doc
    }

    fn valid_claude_rows(parts: &ClaudeFixtureParts) -> Vec<String> {
        let mut rows: Vec<String> = parts
            .covered_rows
            .iter()
            .map(|(scenario, id, surface)| {
                if parts.observed_elements.contains(*id) {
                    format!("| `{id}` | {surface} | `{scenario}` |")
                } else {
                    format!("| `{id}` | {surface} | untested: not captured |")
                }
            })
            .collect();
        rows.push("| `state.hand_started_session` | [Sessions](#sessions) | |".to_owned());
        rows.push(
            "| `state.daemon_session_tracked` | no upstream surface (<https://code.claude.com/docs/en/sessions>) | |"
                .to_owned(),
        );
        rows.push(
            "| `state.closed_daemon_reaped` | no upstream surface ([Hooks](#hooks)) | |".to_owned(),
        );
        rows.push(format!(
            "| `{}` | no upstream surface ([Claude hooks](https://code.claude.com/docs/en/hooks)) | |",
            parts.extra_checked_for_no_surface.id
        ));
        rows.push(format!(
            "| `{}` | [Hooks](#hooks) | untested: no trigger (synthetic fixture detail) |",
            parts.extra_checked_unobserved_in_base.id
        ));
        rows
    }

    #[test]
    fn reference_doc_element_sources_accepts_valid_fixture_and_absent_section() {
        let parts = claude_fixture_parts();
        let valid = build_doc_with_rows(&valid_claude_rows(&parts));
        assert_eq!(
            check_reference_doc_element_sources("claude", &valid, &parts.observed_elements),
            Ok(())
        );

        let absent_with_fenced_example = "# Claude Code protocol reference\n\n\
             ```markdown\n\
             ## Element sources\n\n\
             | Bad | Header |\n\
             | --- | --- |\n\
             | x | y |\n\
             ```\n";
        assert_eq!(
            check_reference_doc_element_sources(
                "claude",
                absent_with_fenced_example,
                &parts.observed_elements,
            ),
            Ok(())
        );
    }

    #[test]
    fn reference_doc_element_sources_rejects_every_rule_violation() {
        let parts = claude_fixture_parts();
        let base_rows = valid_claude_rows(&parts);
        let extra_row_num = base_rows.len() + 1;
        let mutate_obs = parts.extra_checked_for_mutation;
        let mutate_scenario = mutate_obs
            .check
            .expect("mutation element carries check")
            .scenario;
        let unobs = parts.extra_checked_for_unobserved_mutation;
        let unobs_scenario = unobs
            .check
            .expect("unobserved mutation element carries check")
            .scenario;
        let other_scenario = samples::SCENARIOS
            .iter()
            .map(|spec| spec.slug)
            .find(|slug| *slug != mutate_scenario)
            .expect("another scenario exists");
        let first_covered_id = parts.covered_rows[0].1;
        let dropped_scenario = &parts.covered_rows[0].0;
        let excepted_obs = parts.excepted_for_claude;
        let excepted_scenario_cell = excepted_obs
            .check
            .map(|check| format!("`{}`", check.scenario))
            .unwrap_or_default();
        let doc_path = "docs/externals/agent-adapter/claude-reference.md";

        let with_extra = |extra: String| {
            let mut rows = base_rows.clone();
            rows.push(extra);
            build_doc_with_rows(&rows)
        };

        let missing_scenario_doc = build_doc_with_rows(&base_rows[1..]);
        let wrong_header_doc = "# Ref\n\n## Element sources\n\n\
             | Element | Surface | Scenario |\n\
             | --- | --- | --- |\n\
             | `state.turn_starts` | [Hooks](#hooks) | `turn_starts` |\n";
        let missing_table_doc = "# Ref\n\n## Element sources\n\nNo table here.\n";
        let duplicate_section_doc = format!(
            "{}\n## Element sources\n\n| Element | Upstream surface | Scenario |\n| --- | --- | --- |\n| `state.turn_starts` | [Hooks](#hooks) | `turn_starts` |\n",
            build_doc_with_rows(&base_rows)
        );
        let reference_link_doc = format!(
            "{}\n[hooks]: #hooks\n",
            with_extra(format!(
                "| `{}` | [Hooks][hooks] | `{mutate_scenario}` |",
                mutate_obs.id
            ))
        );

        let cases: Vec<(&str, String, String)> = vec![
            (
                "unknown observation element id",
                with_extra(format!(
                    "| `state.not_a_real_element` | [Hooks](#hooks) | `{mutate_scenario}` |"
                )),
                format!(
                    "{doc_path}: row {extra_row_num} (state.not_a_real_element): element `state.not_a_real_element` is not a catalog observation element id"
                ),
            ),
            (
                "action element id instead of observation",
                with_extra(format!(
                    "| `deliver.send_now` | [Hooks](#hooks) | `{mutate_scenario}` |"
                )),
                format!(
                    "{doc_path}: row {extra_row_num} (deliver.send_now): element `deliver.send_now` is not a catalog observation element id"
                ),
            ),
            (
                "un-backticked element id",
                with_extra(format!(
                    "| {} | [Hooks](#hooks) | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Element cell must be a single backtick-wrapped catalog observation element id",
                    mutate_obs.id
                ),
            ),
            (
                "duplicate observation element id",
                with_extra(format!(
                    "| `{first_covered_id}` | [Hooks](#hooks) | `{}` |",
                    parts.covered_rows[0].0
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({first_covered_id}): duplicate catalog observation element id `{first_covered_id}`"
                ),
            ),
            (
                "element excepted for adapter",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | {excepted_scenario_cell} |",
                    excepted_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): element `{}` is not applicable to `claude`",
                    excepted_obs.id, excepted_obs.id
                ),
            ),
            (
                "upstream surface plain text without link",
                with_extra(format!(
                    "| `{}` | Hooks section | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "upstream surface external link without no upstream surface",
                with_extra(format!(
                    "| `{}` | [Hooks](https://code.claude.com/docs/en/hooks) | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "upstream surface cross-file anchor link",
                with_extra(format!(
                    "| `{}` | [Hooks](./codex-reference.md#hooks) | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "upstream surface reference-style anchor link",
                reference_link_doc,
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "upstream surface empty hash fragment",
                with_extra(format!(
                    "| `{}` | [Hooks](#) | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface cell must link to a same-doc `#anchor` or state `no upstream surface` with a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "no upstream surface without cited link",
                with_extra(format!(
                    "| `{}` | no upstream surface (verified in binary) | |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Upstream surface `no upstream surface` must include a cited source link",
                    mutate_obs.id
                ),
            ),
            (
                "no upstream surface with non-empty scenario",
                with_extra(format!(
                    "| `{}` | no upstream surface (<https://code.claude.com/docs/en/hooks>) | `{mutate_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell must be empty for `no upstream surface`, got `{mutate_scenario}`",
                    mutate_obs.id
                ),
            ),
            (
                "scenario missing from SCENARIOS",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | `not_a_registered_scenario` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): scenario `not_a_registered_scenario` is missing from samples::SCENARIOS",
                    mutate_obs.id
                ),
            ),
            (
                "scenario mismatching catalog check",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | `{other_scenario}` |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): scenario `{other_scenario}` does not match catalog check scenario `{mutate_scenario}` for `{}`",
                    mutate_obs.id, mutate_obs.id
                ),
            ),
            (
                "scenario populated for element without check",
                build_doc_with_rows(
                    &base_rows
                        .iter()
                        .map(|row| {
                            if row.starts_with("| `state.hand_started_session` |") {
                                format!(
                                    "| `state.hand_started_session` | [Sessions](#sessions) | `{mutate_scenario}` |"
                                )
                            } else {
                                row.clone()
                            }
                        })
                        .collect::<Vec<_>>(),
                ),
                format!(
                    "{doc_path}: row {} (state.hand_started_session): element `state.hand_started_session` has no catalog check, so Scenario cell must be empty, got `{mutate_scenario}`",
                    parts.covered_rows.len() + 1
                ),
            ),
            (
                "empty scenario for checked element with anchored surface",
                with_extra(format!("| `{}` | [Hooks](#hooks) | |", mutate_obs.id)),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell is empty, expected `{mutate_scenario}` for `{}`",
                    mutate_obs.id, mutate_obs.id
                ),
            ),
            (
                "un-backticked scenario slug",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | {mutate_scenario} |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell must be empty, a single backtick-wrapped scenario slug, or `untested: <category>` (with optional ` (<detail>)`)",
                    mutate_obs.id
                ),
            ),
            (
                "untested reason for observed checked element",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | untested: not captured |",
                    mutate_obs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): element `{}` is observed in support_report/report.json for `claude`, so Scenario cell must be `{mutate_scenario}` instead of `untested: not captured`",
                    mutate_obs.id, mutate_obs.id
                ),
            ),
            (
                "scenario slug for unobserved checked element",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | `{unobs_scenario}` |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): element `{}` is not observed in support_report/report.json for `claude`, so Scenario cell must use `untested: <category>` instead of `{unobs_scenario}`",
                    unobs.id, unobs.id
                ),
            ),
            (
                "empty scenario for unobserved checked element",
                with_extra(format!("| `{}` | [Hooks](#hooks) | |", unobs.id)),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell is empty, expected `untested: <category>` for unobserved `{}`",
                    unobs.id, unobs.id
                ),
            ),
            (
                "untested reason with unknown category",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | untested: bogus reason |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell has unknown untested category `bogus reason`; expected one of: login ruling, no working credential, no trigger, reader gap, not captured",
                    unobs.id
                ),
            ),
            (
                "untested reason with empty category",
                with_extra(format!("| `{}` | [Hooks](#hooks) | untested: |", unobs.id)),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell `untested:` must name a reason category",
                    unobs.id
                ),
            ),
            (
                "untested reason missing space after colon",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | untested:no trigger |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell `untested:` must be followed by a space and a reason category",
                    unobs.id
                ),
            ),
            (
                "untested reason with empty parenthesized detail",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | untested: no trigger () |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell `untested: no trigger ()` detail in parentheses must not be empty",
                    unobs.id
                ),
            ),
            (
                "untested reason with malformed parenthesized detail",
                with_extra(format!(
                    "| `{}` | [Hooks](#hooks) | untested: no trigger (unclosed |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell `untested: no trigger (unclosed` has malformed detail; expected `untested: <category> (<detail>)`",
                    unobs.id
                ),
            ),
            (
                "untested reason for no upstream surface",
                with_extra(format!(
                    "| `{}` | no upstream surface (<https://code.claude.com/docs/en/hooks>) | untested: not captured |",
                    unobs.id
                )),
                format!(
                    "{doc_path}: row {extra_row_num} ({}): Scenario cell must be empty for `no upstream surface`, got `untested: not captured`",
                    unobs.id
                ),
            ),
            (
                "untested reason for element without check",
                build_doc_with_rows(
                    &base_rows
                        .iter()
                        .map(|row| {
                            if row.starts_with("| `state.hand_started_session` |") {
                                "| `state.hand_started_session` | [Sessions](#sessions) | untested: not captured |"
                                    .to_owned()
                            } else {
                                row.clone()
                            }
                        })
                        .collect::<Vec<_>>(),
                ),
                format!(
                    "{doc_path}: row {} (state.hand_started_session): element `state.hand_started_session` has no catalog check, so Scenario cell must be empty, got `untested: not captured`",
                    parts.covered_rows.len() + 1
                ),
            ),
            (
                "checked-in sample scenario absent from table",
                missing_scenario_doc,
                format!(
                    "{doc_path}: checked-in sample scenario `{dropped_scenario}` for `claude` appears in no `## Element sources` row"
                ),
            ),
            (
                "wrong table header columns",
                wrong_header_doc.to_owned(),
                format!(
                    "{doc_path}: `## Element sources` header must be `Element | Upstream surface | Scenario`, got `Element | Surface | Scenario`"
                ),
            ),
            (
                "missing table in section",
                missing_table_doc.to_owned(),
                format!("{doc_path}: `## Element sources` section must contain one table"),
            ),
            (
                "duplicate section",
                duplicate_section_doc,
                format!("{doc_path}: duplicate `## Element sources` section"),
            ),
        ];

        let actual: Vec<(&str, Result<(), String>)> = cases
            .iter()
            .map(|(name, markdown, _)| {
                (
                    *name,
                    check_reference_doc_element_sources(
                        "claude",
                        markdown,
                        &parts.observed_elements,
                    ),
                )
            })
            .collect();
        let expected: Vec<(&str, Result<(), String>)> = cases
            .iter()
            .map(|(name, _, err)| (*name, Err(err.clone())))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn checked_in_reference_docs_satisfy_element_sources_rules() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/externals/agent-adapter");
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()))
            .map(|entry| entry.expect("read_dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());

        let observed_by_adapter = observed_elements_by_adapter();
        let empty_observed = BTreeSet::new();
        let mut seen_kinds = BTreeSet::new();
        let mut failures = Vec::new();
        for entry in entries {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(kind) = file_name.strip_suffix("-reference.md") else {
                continue;
            };
            let markdown = fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            seen_kinds.insert(kind.to_owned());
            let observed = observed_by_adapter.get(kind).unwrap_or(&empty_observed);
            if let Err(err) = check_reference_doc_element_sources(kind, &markdown, observed) {
                failures.push(err);
            }
        }

        for def in BUILTINS {
            let kind = def.spec().kind;
            assert!(
                seen_kinds.contains(kind),
                "expected docs/externals/agent-adapter/{kind}-reference.md to exist"
            );
        }
        assert!(
            failures.is_empty(),
            "reference-doc element sources check failed:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn no_surface_entries_match_reference_docs_for_grid_elements() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/externals/agent-adapter");
        let grid_elements = crate::agents::support_report::grids::referenced_observation_ids();
        let mut doc_no_surface: BTreeMap<&'static str, BTreeSet<&'static str>> = BTreeMap::new();
        let obs_by_id: BTreeMap<&'static str, &'static ObservationElement> = OBSERVATION_ELEMENTS
            .iter()
            .map(|element| (element.id, element))
            .collect();

        for def in BUILTINS {
            let kind = def.spec().kind;
            let path = dir.join(format!("{kind}-reference.md"));
            let markdown = fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            let (_, tables) = extract_element_sources_tables(&markdown);
            let Some(table) = tables.first() else {
                continue;
            };
            for row in &table.rows {
                let Ok(Some(id)) = parse_single_backtick_cell(&row[0]) else {
                    continue;
                };
                let Some(&obs) = obs_by_id.get(id) else {
                    continue;
                };
                if !grid_elements.contains(obs.id) {
                    continue;
                }
                if classify_upstream_surface(&row[1]) == Ok(UpstreamSurface::NoUpstreamSurface) {
                    doc_no_surface.entry(obs.id).or_default().insert(kind);
                }
            }
        }

        let mut mismatches = Vec::new();
        for element in OBSERVATION_ELEMENTS {
            let catalog_set: BTreeSet<&str> = element.no_surface.iter().copied().collect();
            if !grid_elements.contains(element.id) {
                if !catalog_set.is_empty() {
                    mismatches.push(format!(
                        "`{}` sets no_surface {catalog_set:?} but is not used by any grid row",
                        element.id
                    ));
                }
                continue;
            }
            let doc_set = doc_no_surface.get(element.id).cloned().unwrap_or_default();
            if catalog_set != doc_set {
                mismatches.push(format!(
                    "`{}`: catalog no_surface {catalog_set:?} != reference docs {doc_set:?}",
                    element.id
                ));
            }
        }
        assert!(
            mismatches.is_empty(),
            "catalog no_surface entries diverged from ## Element sources tables:\n{}",
            mismatches.join("\n")
        );
    }

    #[test]
    fn observed_elements_reads_only_tested_version() {
        let snapshot: ReportSnapshot = serde_json::from_value(serde_json::json!({
            "adapters": [
                {
                    "kind": "antigravity",
                    "tested_version": "1.5.29",
                    "versions": [
                        {
                            "version": "1.5.25",
                            "elements": {
                                "state.older_only": { "state": "observed" },
                                "state.both": { "state": "observed" }
                            }
                        },
                        {
                            "version": "1.5.29",
                            "elements": {
                                "state.older_only": { "state": "untested" },
                                "state.both": { "state": "observed" },
                                "state.newer_only": { "state": "observed" }
                            }
                        }
                    ]
                },
                {
                    "kind": "untested_agent",
                    "tested_version": null,
                    "versions": [
                        {
                            "version": "0.1.0",
                            "elements": {
                                "state.older_only": { "state": "observed" }
                            }
                        }
                    ]
                }
            ]
        }))
        .expect("synthetic report snapshot parses");
        let observed = observed_elements_from_snapshot(&snapshot);
        assert_eq!(
            observed.get("antigravity"),
            Some(&BTreeSet::from([
                "state.both".to_owned(),
                "state.newer_only".to_owned(),
            ]))
        );
        assert_eq!(observed.get("untested_agent"), Some(&BTreeSet::new()));
    }
}

#[test]
fn native_child_outcome_witness_checks_provider_reported_outcome() {
    use crate::agents::SubagentOutcome;

    let cancelled_child = samples::CheckpointSubAgent {
        id: "child-cancel".to_owned(),
        provider_native: true,
        name: "sleeper".to_owned(),
        description: None,
        model: None,
        effort: None,
        tokens: None,
        status: AgentStatus::Success,
        outcome: Some(SubagentOutcome::Cancelled),
        phase: TurnPhase::Idle,
        compacting: false,
        compaction_count: 0,
        cost_micro_usd: None,
        last_activity_offset_ms: None,
    };
    let matching = Checkpoint {
        sub_agents: Some(vec![cancelled_child.clone()]),
        ..Checkpoint::default()
    };
    assert!(
        CheckWitness::NativeChildOutcome(SubagentOutcome::Cancelled).matches(&matching, Some(500))
    );
    assert!(
        !CheckWitness::NativeChildOutcome(SubagentOutcome::Failed).matches(&matching, Some(500))
    );

    let non_native = Checkpoint {
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            provider_native: false,
            ..cancelled_child.clone()
        }]),
        ..Checkpoint::default()
    };
    assert!(
        !CheckWitness::NativeChildOutcome(SubagentOutcome::Cancelled)
            .matches(&non_native, Some(500))
    );

    let unreported = Checkpoint {
        sub_agents: Some(vec![samples::CheckpointSubAgent {
            outcome: None,
            ..cancelled_child
        }]),
        ..Checkpoint::default()
    };
    assert!(
        !CheckWitness::NativeChildOutcome(SubagentOutcome::Cancelled)
            .matches(&unreported, Some(500))
    );
}
