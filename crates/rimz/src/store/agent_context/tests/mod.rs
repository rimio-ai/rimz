use super::*;
use crate::ids::WorkspaceId;

fn runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(std::path::Path::new("/tmp/ctx-test"));
    let runtime = RuntimePaths::under(id, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn ctx(observed_at: Timestamp) -> AgentContext {
    AgentContext {
        model_context_limits: None,
        last_cache_write: None,
        recorded_request_at: None,
        unstopped_rest_at: None,
        post_compaction_estimate: None,
        source: "claude".to_owned(),
        session_name: None,
        session_preview: None,
        model_id: Some("claude-opus-4-8".to_owned()),
        model_display_name: None,
        model_provider: None,
        sub_provider: None,
        effort: None,
        fast: None,
        permission_mode: None,
        request_retry: None,
        thinking_enabled: None,
        output_style: None,
        vim_mode: None,
        agent_version: None,
        exceeds_200k_tokens: None,
        cost: None,
        tokens: None,
        rate_limits: None,
        pr: None,
        account: None,
        turn_opened_by: Vec::new(),
        turn_error: None,
        settle: None,
        permission_settle: None,
        wait_observed_at: None,
        wait_released_at: None,
        observed_at,
    }
}

#[test]
fn write_then_read_round_trips() {
    let (_dir, runtime) = runtime();
    let now = Timestamp::now();
    write(&runtime, "claude", "sess-1", &ctx(now), None, false).unwrap();
    let all = read_all(&runtime);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].kind, "claude");
    assert_eq!(all[0].agent_id, "sess-1");
    assert_eq!(all[0].context.model_id.as_deref(), Some("claude-opus-4-8"));
}

#[test]
fn statusline_windows_keep_content_stamps_per_key() {
    use crate::agents::{AgentRateLimits, RateLimitWindow};
    use jiff::SignedDuration;

    let (_dir, runtime) = runtime();
    let start = Timestamp::now();
    let reset = start + SignedDuration::from_secs(86_400);
    let windows = vec![
        RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(20),
            resets_at: Some(reset),
            ..Default::default()
        },
        RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: Some(95),
            resets_at: Some(reset),
            ..Default::default()
        },
    ];
    for (seconds, change_weekly, drop_short, expected) in [
        (0, false, false, vec![0, 0]),
        (20, false, false, vec![0, 0]),
        (30, true, false, vec![0, 30]),
        (40, true, true, vec![30]),
    ] {
        let at = start + SignedDuration::from_secs(seconds);
        let mut context = ctx(at);
        let mut windows = windows.clone();
        if change_weekly {
            windows[1].used_percentage = Some(5);
        }
        if drop_short {
            windows.remove(0);
        }
        context.rate_limits = Some(AgentRateLimits { windows }.stamped_at(at));
        write(&runtime, "claude", "sess-1", &context, None, false).unwrap();
        let stored = read_one(&runtime, "claude", "sess-1").unwrap().context;
        assert_eq!(stored.observed_at, at);
        assert_eq!(
            stored
                .rate_limits
                .unwrap()
                .windows
                .iter()
                .map(|window| window.observed_at)
                .collect::<Vec<_>>(),
            expected
                .into_iter()
                .map(|seconds| Some(start + SignedDuration::from_secs(seconds)))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn statusline_window_stamp_changes_only_for_new_content() {
    use crate::agents::context::WindowSource;
    use crate::agents::{AgentRateLimits, RateLimitWindow};
    use jiff::SignedDuration;

    let (_dir, runtime) = runtime();
    let start = Timestamp::now();
    let at = start + SignedDuration::from_secs(20);
    let reset = start + SignedDuration::from_secs(86_400);
    for (name, prior_stamp, source, reset_change, expected) in [
        ("unstamped", None, WindowSource::BestEffort, 0, at),
        (
            "authoritative",
            Some(start),
            WindowSource::Authoritative,
            0,
            at,
        ),
        ("new-reset", Some(start), WindowSource::BestEffort, 1, at),
        ("unchanged", Some(start), WindowSource::BestEffort, 0, start),
    ] {
        let mut context = ctx(start);
        context.rate_limits = Some(AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(5),
                duration_mins: Some(10_080),
                resets_at: Some(reset),
                observed_at: prior_stamp,
                source,
                ..Default::default()
            }],
        });
        write(&runtime, "claude", name, &context, None, false).unwrap();
        context.observed_at = at;
        let window = &mut context.rate_limits.as_mut().unwrap().windows[0];
        window.observed_at = Some(at);
        window.resets_at = Some(reset + SignedDuration::from_secs(reset_change));
        write(&runtime, "claude", name, &context, None, false).unwrap();
        assert_eq!(
            read_one(&runtime, "claude", name)
                .unwrap()
                .context
                .rate_limits
                .unwrap()
                .windows[0]
                .observed_at,
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn first_statusline_windows_use_the_owner_start_floor() {
    use crate::agents::context::WindowSource;
    use crate::agents::{AgentRateLimits, RateLimitWindow};
    use jiff::SignedDuration;

    let (_dir, runtime) = runtime();
    let capture = Timestamp::from_second(1_700_000_100).unwrap();
    let older = capture - SignedDuration::from_secs(60);
    for prior in ["missing", "hook", "empty"] {
        for (index, owner) in [
            None,
            Some(capture + SignedDuration::from_secs(1)),
            Some(older),
        ]
        .into_iter()
        .enumerate()
        {
            let session = format!("{prior}-{index}");
            if prior != "missing" {
                let mut context = ctx(capture);
                if prior == "empty" {
                    context.rate_limits = Some(AgentRateLimits::default());
                }
                write(&runtime, "claude", &session, &context, None, false).unwrap();
            }
            let mut context = ctx(capture);
            context.rate_limits = Some(AgentRateLimits {
                windows: [WindowSource::BestEffort, WindowSource::Authoritative]
                    .into_iter()
                    .map(|source| RateLimitWindow {
                        duration_mins: Some(if source.is_authoritative() {
                            300
                        } else {
                            10_080
                        }),
                        used_percentage: Some(95),
                        observed_at: Some(capture),
                        source,
                        ..Default::default()
                    })
                    .collect(),
            });
            write(&runtime, "claude", &session, &context, owner, false).unwrap();
            let windows = read_one(&runtime, "claude", &session)
                .unwrap()
                .context
                .rate_limits
                .unwrap()
                .windows;
            assert_eq!(
                windows[0].observed_at,
                Some(owner.map_or(capture, |start| capture.min(start))),
                "{session}"
            );
            assert_eq!(
                windows[1].observed_at,
                Some(capture),
                "authoritative {session}"
            );
        }
    }
}

#[test]
fn a_new_window_in_a_populated_sidecar_keeps_capture_time() {
    use crate::agents::{AgentRateLimits, RateLimitWindow};
    use jiff::SignedDuration;

    let (_dir, runtime) = runtime();
    let capture = Timestamp::from_second(1_700_000_100).unwrap();
    let owner = capture - SignedDuration::from_secs(60);
    let mut context = ctx(capture);
    context.rate_limits = Some(AgentRateLimits {
        windows: vec![RateLimitWindow {
            duration_mins: Some(10_080),
            used_percentage: Some(95),
            observed_at: Some(capture),
            ..Default::default()
        }],
    });
    write(&runtime, "claude", "session", &context, Some(owner), false).unwrap();
    let later = capture + SignedDuration::from_secs(20);
    context.observed_at = later;
    let windows = &mut context.rate_limits.as_mut().unwrap().windows;
    windows[0].observed_at = Some(later);
    windows.push(RateLimitWindow {
        duration_mins: Some(300),
        used_percentage: Some(2),
        observed_at: Some(later),
        ..Default::default()
    });
    write(&runtime, "claude", "session", &context, Some(owner), false).unwrap();
    let windows = read_one(&runtime, "claude", "session")
        .unwrap()
        .context
        .rate_limits
        .unwrap()
        .windows;
    assert_eq!(windows[0].observed_at, Some(owner));
    assert_eq!(windows[1].observed_at, Some(later));
}

#[test]
fn old_context_record_without_current_scalar_still_decodes() {
    let now = Timestamp::now();
    let mut record = AgentContextRecord::new("qwen", "sess-1", ctx(now));
    record.context.tokens =
        Some(crate::agents::AgentTokenUsage::from_tokens(42).with_context_window(Some(1_000_000)));
    let mut value = serde_json::to_value(record).unwrap();
    value
        .pointer_mut("/context/tokens")
        .and_then(serde_json::Value::as_object_mut)
        .unwrap()
        .remove("current_context_tokens");

    let decoded: AgentContextRecord = serde_json::from_value(value).unwrap();
    assert_eq!(decoded.context.tokens.unwrap().reading_tokens(), None);
}

#[test]
fn turn_openers_replace_and_survive_statusline_refresh() {
    let (_dir, runtime) = runtime();
    let now = Timestamp::now();
    let first = crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap();
    let second = crate::ids::MessageId::parse("msg_123456789abcdef0").unwrap();

    assert!(merge_turn_opened_by(&runtime, "claude", "sess-1", vec![first.clone()]).unwrap());
    write(&runtime, "claude", "sess-1", &ctx(now), None, false).unwrap();
    assert_eq!(
        read_one(&runtime, "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by,
        vec![first]
    );

    assert!(merge_turn_opened_by(&runtime, "claude", "sess-1", vec![second.clone()]).unwrap());
    assert_eq!(
        read_one(&runtime, "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by,
        vec![second]
    );
    assert!(merge_turn_opened_by(&runtime, "claude", "sess-1", Vec::new()).unwrap());
    assert!(
        read_one(&runtime, "claude", "sess-1")
            .unwrap()
            .context
            .turn_opened_by
            .is_empty()
    );
}

#[test]
fn statusline_refresh_replaces_the_live_fast_reading() {
    let (_dir, runtime) = runtime();
    for fast in [Some(true), Some(false), None] {
        let mut context = ctx(Timestamp::now());
        context.fast = fast;
        write(&runtime, "claude", "sess-1", &context, None, false).unwrap();
        assert_eq!(
            read_one(&runtime, "claude", "sess-1").unwrap().context.fast,
            fast
        );
    }
}

#[test]
fn post_compaction_estimate_survives_whole_context_statusline_refresh() {
    let (_dir, runtime) = runtime();
    let now = Timestamp::now();
    let mut record = AgentContextRecord::new("claude", "sess-1", ctx(now));
    let expected = crate::agents::AgentTokenUsage::from_reading(
        crate::agents::context::reading::ContextReading::post_compaction_estimate(
            crate::agents::context::reading::Occupancy::tokens(14_786),
            now,
        ),
    );
    record.context.post_compaction_estimate = Some(expected.clone());
    write_record(&runtime, &record).unwrap();

    write(&runtime, "claude", "sess-1", &ctx(now), None, false).unwrap();
    let stored = read_one(&runtime, "claude", "sess-1").unwrap();
    assert_eq!(stored.context.post_compaction_estimate, Some(expected));
    assert!(stored.context.tokens.is_none());
}

#[test]
fn session_usage_survives_whole_context_statusline_refresh() {
    let (_dir, runtime) = runtime();
    let now = Timestamp::now();
    let mut folded = ctx(now);
    folded.tokens = Some(
        crate::agents::AgentTokenUsage::default().with_session_usage(Some(
            crate::agents::AgentSessionUsage {
                input_tokens: Some(10),
                cache_read_input_tokens: Some(90),
                ..Default::default()
            },
        )),
    );
    write(&runtime, "claude", "sess-1", &folded, None, false).unwrap();

    let mut statusline = ctx(now);
    statusline.tokens =
        Some(crate::agents::AgentTokenUsage::from_percent(25).with_context_window(Some(200_000)));
    write(&runtime, "claude", "sess-1", &statusline, None, false).unwrap();
    let tokens = read_one(&runtime, "claude", "sess-1")
        .unwrap()
        .context
        .tokens
        .unwrap();
    assert_eq!(tokens.reading_percent(), Some(25));
    assert_eq!(
        tokens
            .session_usage
            .and_then(|usage| usage.cache_hit_percent()),
        Some(90)
    );

    write(&runtime, "claude", "sess-1", &ctx(now), None, false).unwrap();
    assert_eq!(
        read_one(&runtime, "claude", "sess-1")
            .unwrap()
            .context
            .tokens
            .and_then(|tokens| tokens.session_usage)
            .and_then(|usage| usage.cache_hit_percent()),
        Some(90),
        "a statusline without any token reading still retains the projection"
    );
}

#[test]
fn statusline_refresh_keeps_the_local_fold_bound_to_its_transcript() {
    let (_dir, runtime) = runtime();
    let now = Timestamp::now();
    let mut record = AgentContextRecord::new("claude", "sess-1", ctx(now));
    record.transcript_path = Some("/tmp/sess-1.jsonl".to_owned());
    record.transcript_stat = Some(crate::agents::TranscriptStat {
        mtime_secs: 1,
        mtime_nanos: 2,
        len: 3,
        companion: None,
    });
    let mut spend_fold = crate::agents::LocalSpendFold::default();
    spend_fold.input = 10;
    spend_fold.cache_read = 90;
    record.spend_fold = Some(spend_fold);
    write_record(&runtime, &record).unwrap();

    write(&runtime, "claude", "sess-1", &ctx(now), None, false).unwrap();
    let refreshed = read_one(&runtime, "claude", "sess-1").unwrap();
    assert_eq!(
        refreshed.transcript_path.as_deref(),
        Some("/tmp/sess-1.jsonl")
    );
    assert_eq!(refreshed.transcript_stat, None);
    assert_eq!(refreshed.spend_fold, record.spend_fold);
}

#[test]
fn old_record_is_read_liveness_gating_is_the_rollups_job() {
    let (_dir, runtime) = runtime();
    let old = Timestamp::from_second(0).unwrap();
    write(&runtime, "claude", "sess-old", &ctx(old), None, false).unwrap();

    let all = read_all(&runtime);

    assert_eq!(all.len(), 1);
    assert_eq!(all[0].agent_id, "sess-old");
    assert_eq!(all[0].context.observed_at, old);
}

#[test]
fn turn_error_survives_unobserved_statusline_push_and_clears_when_observed() {
    use crate::agents::context::{AgentTurnError, TurnErrorClass};

    let (_dir, runtime) = runtime();
    let marker_at = Timestamp::from_second(1_000).unwrap();
    let marker = AgentTurnError {
        model: None,
        ended_turn: false,
        class: TurnErrorClass::PausedRateLimit,
        at: marker_at,
        label: Some("Individual quota reached".into()),
        refill_at: None,
    };

    // Hook marker lands before the first statusline push (so no model stamp yet).
    assert!(merge_turn_error(&runtime, "antigravity", "sess-1", marker.clone()).unwrap());
    let mut first_push = ctx(Timestamp::from_second(1_001).unwrap());
    first_push.model_id = Some("gemini-4-neon-high".into());
    write(&runtime, "antigravity", "sess-1", &first_push, None, false).unwrap();
    let after_first = read_one(&runtime, "antigravity", "sess-1")
        .unwrap()
        .context
        .turn_error;
    assert_eq!(
        after_first,
        Some(AgentTurnError {
            model: Some("gemini-4-neon-high".into()),
            ..marker.clone()
        }),
        "an unobserved push keeps the stored marker and stamps its model before stamp_model"
    );

    // A later unobserved push on another model keeps both the marker and its first model stamp.
    let mut second_push = ctx(Timestamp::from_second(1_002).unwrap());
    second_push.model_id = Some("gemini-4-hydrogen-high".into());
    write(&runtime, "antigravity", "sess-1", &second_push, None, false).unwrap();
    let after_second = read_one(&runtime, "antigravity", "sess-1")
        .unwrap()
        .context
        .turn_error;
    assert_eq!(
        after_second.as_ref().and_then(|err| err.model.as_deref()),
        Some("gemini-4-neon-high"),
        "a kept marker keeps the model it was first stamped with"
    );

    // An observed push carrying no marker (Claude with a clean readable tail) clears it.
    let clear_push = ctx(Timestamp::from_second(1_003).unwrap());
    write(&runtime, "antigravity", "sess-1", &clear_push, None, true).unwrap();
    assert_eq!(
        read_one(&runtime, "antigravity", "sess-1")
            .unwrap()
            .context
            .turn_error,
        None,
        "an observed push with turn_error == None clears the stored marker"
    );

    // Qwen and Copilot statusline observations leave turn_error_observed false, so hook markers
    // survive.
    for (kind, payload) in [
        (
            "qwen",
            serde_json::json!({
                "session_id": "qwen-1",
                "model": { "id": "qwen3-coder" },
            }),
        ),
        (
            "copilot",
            serde_json::json!({
                "session_id": "copilot-1",
                "model": { "id": "gpt-5" },
            }),
        ),
    ] {
        let def = crate::agents::definition_by_kind(kind).unwrap();
        let obs = def.observe_context(kind, &payload).unwrap();
        assert!(
            !obs.turn_error_observed,
            "{kind} statusline does not read a turn-error source"
        );
        assert!(merge_turn_error(&runtime, kind, obs.agent_id.as_str(), marker.clone()).unwrap());
        write(
            &runtime,
            kind,
            obs.agent_id.as_str(),
            &obs.context,
            None,
            obs.turn_error_observed,
        )
        .unwrap();
        let kept = read_one(&runtime, kind, obs.agent_id.as_str())
            .unwrap()
            .context
            .turn_error;
        assert!(
            kept.is_some(),
            "{kind} hook-written marker must survive its statusline push"
        );
    }
}

#[test]
fn write_observation_tracks_permission_ask_pending_independently_of_native_wait() {
    use crate::agents::context::{ContextObservation, LocalContextPatch};
    use crate::agents::{
        LocalContextRefresh, PROVIDER_PERMISSION_ASK_EVENT, TurnSettle, TurnSettleOutcome,
    };
    use jiff::SignedDuration;

    let (_dir, runtime) = runtime();
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let obs = |at: Timestamp, native_wait: bool, permission_pending: Option<bool>| {
        let mut context = AgentContext::new("antigravity", at);
        if native_wait {
            context.settle = Some(TurnSettle::new(at, TurnSettleOutcome::NativeWait));
        }
        ContextObservation {
            agent_id: "sess-edge".into(),
            context,
            provider_at_rest: false,
            provider_permission_pending: permission_pending,
            turn_error_observed: false,
            request_retry_observed: false,
            permission_mode_observed: false,
            session_name_observed: false,
        }
    };
    let push = |observation: &ContextObservation, accept: bool| {
        let mut emitted = Vec::new();
        let applied = write_observation(&runtime, "antigravity", observation, None, |event| {
            emitted.push(event);
            accept
        })
        .unwrap();
        (applied, emitted)
    };

    // Relay frame: sets display-only NativeWait without setting permission_ask_pending.
    assert_eq!(push(&obs(t0, true, Some(false)), true), (true, vec![]));
    let stored = read_one(&runtime, "antigravity", "sess-edge").unwrap();
    assert!(stored.context.has_waiting_settle());
    assert!(!stored.permission_ask_pending);

    // Duplicate relay frame and non-ask clear both emit no permission edge.
    let t1 = t0 + SignedDuration::from_secs(1);
    assert_eq!(push(&obs(t1, true, Some(false)), true), (true, vec![]));

    // A root card immediately after a relay is NOT masked by the relay's NativeWait.
    let t2 = t0 + SignedDuration::from_secs(2);
    assert_eq!(
        push(&obs(t2, true, Some(true)), true),
        (true, vec![PROVIDER_PERMISSION_ASK_EVENT])
    );
    assert!(
        read_one(&runtime, "antigravity", "sess-edge")
            .unwrap()
            .permission_ask_pending
    );

    // An intervening local refresh keeps permission_ask_pending intact and does not block a newer
    // rich push.
    let t3 = t0 + SignedDuration::from_secs(3);
    let spec = crate::agents::spec_by_kind("antigravity").unwrap();
    merge_local_context(
        &runtime,
        spec,
        "sess-edge",
        LocalContextRefresh {
            context: LocalContextPatch::default(),
            transcript_path: None,
            transcript_stat: None,
            model_context_limits_key: None,
            spend_fold: crate::agents::context::FieldPatch::Keep,
        },
        t3,
    )
    .unwrap();

    // Duplicate root card emits no second open edge.
    let t4 = t0 + SignedDuration::from_secs(4);
    assert_eq!(push(&obs(t4, true, Some(true)), true), (true, vec![]));

    // Older clear (t1 < t4) is rejected without emitting an edge or clearing the flag.
    assert_eq!(push(&obs(t1, false, Some(false)), true), (false, vec![]));
    assert!(
        read_one(&runtime, "antigravity", "sess-edge")
            .unwrap()
            .permission_ask_pending
    );

    // Failed close keeps permission_ask_pending true so the next clear retries.
    let t5 = t0 + SignedDuration::from_secs(5);
    assert_eq!(
        push(&obs(t5, false, Some(false)), false),
        (true, vec![PROVIDER_PERMISSION_ASK_EVENT])
    );
    assert!(
        read_one(&runtime, "antigravity", "sess-edge")
            .unwrap()
            .permission_ask_pending
    );

    // Clearing frame retries, emits close, and resets permission_ask_pending to false.
    let t6 = t0 + SignedDuration::from_secs(6);
    assert_eq!(
        push(&obs(t6, false, Some(false)), true),
        (true, vec![PROVIDER_PERMISSION_ASK_EVENT])
    );
    assert!(
        !read_one(&runtime, "antigravity", "sess-edge")
            .unwrap()
            .permission_ask_pending
    );

    // Follow-up frame emits nothing.
    let t7 = t0 + SignedDuration::from_secs(7);
    assert_eq!(push(&obs(t7, false, Some(false)), true), (true, vec![]));
}

mod merge;
mod mod_reading;
