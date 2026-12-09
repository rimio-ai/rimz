//! Agent context sidecar merge and realtime-cost enrichment.

use super::*;

pub(super) fn manage_agent_context(ctx: AgentContextHook<'_>) {
    let AgentContextHook {
        workspace,
        store,
        agent,
        context,
    } = ctx;
    let LifecycleEventContext {
        event_name,
        decoded,
        agent_id,
        parent_agent_id,
        parent_activity_id,
        model_hint,
        transcript_path,
        turn_ended,
        tool_run,
        tool_used,
        ping_edge,
    } = context;
    // Remove the session's statusline context sidecar before the normal
    // activity, merge, and refresh fall-through. Refresh-capable adapters can
    // then repopulate the ended row with their final local context reading.
    if decoded.ends_session()
        && let Err(err) =
            rimz::store::agent_context::remove(store.runtime_paths(), agent.spec().kind, agent_id)
    {
        warn!(
            agent = agent.spec().kind,
            event = %event_name,
            error = %err,
            "lifecycle: failed to remove the session's context sidecar",
        );
    }
    // Refresh the activity heartbeat on progress-proving events so the
    // sidebar's `last_activity` advances per tool call, not just per turn.
    if !rimz::harness::hook_drain::is_replay()
        && ((decoded.records_progress() && !ping_edge) || parent_agent_id.is_some())
    {
        touch_agent_activity(
            workspace, store, agent, event_name, agent_id, tool_run, tool_used,
        );
    } else if !rimz::harness::hook_drain::is_replay()
        && tool_used
        && let Err(err) = rimz::agent_activity::touch_tool_clock(
            store.runtime_paths(),
            agent.spec().kind,
            agent_id,
            rimz::harness::hook_drain::frame_timestamp(),
        )
    {
        warn!(
            agent = agent.spec().kind,
            event = %event_name,
            error = %err,
            "lifecycle: failed to advance the tool clock",
        );
    }
    if !rimz::harness::hook_drain::is_replay()
        && let Some(parent_agent_id) = parent_activity_id
    {
        touch_agent_activity(
            workspace,
            store,
            agent,
            event_name,
            parent_agent_id,
            rimz::agent_activity::ToolRun::Reset,
            false,
        );
    }
    // Child details travel on the durable child observation. Provider payloads
    // can repeat root model/transcript fields, so root-scoped sidecars and
    // detached refreshes stay out of every exact-ID child path.
    if parent_agent_id.is_some() {
        return;
    }
    if let Some(context_agent_id) = decoded.context_agent_id().cloned() {
        merge_agent_context_sidecars(ContextSidecarInput {
            workspace,
            store,
            agent,
            event_name,
            decoded,
            context_agent_id: context_agent_id.as_str(),
            model_hint,
            transcript_path,
            turn_ended,
        });
    }
    // An adapter can request a detached `rimz` helper after a lifecycle event.
    // Spawned with fresh stdio and never awaited, so it adds no latency to the
    // agent's turn.
    let refresh_ctx = rimz::agents::LifecycleRefreshCtx {
        agent_id,
        workspace_id: &workspace.workspace_id,
        model_hint,
        server_url: decoded.routing().server_url(),
    };
    if let Some(spawn) =
        agent.context_refresh_spawn(rimz::agents::RefreshTrigger::Hook(event_name), &refresh_ctx)
    {
        spawn_refresh_detached(&spawn);
    }
}

pub(super) fn touch_agent_activity(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    agent_id: &str,
    run: rimz::agent_activity::ToolRun<'_>,
    tool_used: bool,
) {
    match rimz::agent_activity::touch(
        store.runtime_paths(),
        agent.spec().kind,
        agent_id,
        run,
        tool_used,
        rimz::harness::hook_drain::frame_timestamp(),
    ) {
        Ok(count)
            if count
                == rimz::config::AttentionConfig::load_lenient()
                    .tool_repeat_attention_after
                    .get() =>
        {
            let rimz::agent_activity::ToolRun::Call { tool, .. } = run else {
                return;
            };
            rimz::diag::DiagSink::for_workspace(
                workspace.workspace_id.clone(),
                workspace.session_name.clone(),
                None,
            )
            .emit(rimz::diag::record::DiagEvent::ToolLoopEscalated {
                agent_kind: agent.spec().kind_id(),
                agent_id: agent_id.into(),
                tool: tool.to_owned(),
                count,
            });
        }
        Ok(_) => {}
        Err(err) => {
            warn!(
                agent = agent.spec().kind,
                event = %event_name,
                error = %err,
                "lifecycle: failed to touch the agent activity heartbeat",
            );
        }
    }
}

pub(super) fn merge_observed_context(
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
) {
    let Some(context) = decoded.take_observed_context() else {
        return;
    };
    let kind = agent.spec().kind;
    match rimz::store::agent_context::merge_observed(
        store.runtime_paths(),
        kind,
        context.agent_id.as_str(),
        context.context,
    ) {
        Ok(true) => {
            let _ = rimz::wakeup::wake_store_delta(store.runtime_paths(), None, None);
        }
        Ok(false) => {}
        Err(err) => {
            warn!(
                agent = kind,
                session = %context.agent_id,
                tags.operation = "agent.context_observed_merge",
                error = &err as &dyn std::error::Error,
                "lifecycle: failed to merge observed context",
            );
        }
    }
}

pub(super) fn merge_agent_context_sidecars(input: ContextSidecarInput<'_>) {
    let ContextSidecarInput {
        workspace,
        store,
        agent,
        event_name,
        decoded,
        context_agent_id,
        model_hint,
        transcript_path,
        turn_ended,
    } = input;
    let mut turn_error_updated = false;
    if let Some(marker) = decoded.turn_error() {
        turn_error_updated |= merge_turn_error_marker_and_transcript(
            workspace,
            store,
            agent,
            event_name,
            context_agent_id,
            marker,
        );
        if turn_error_updated
            && marker.class == rimz::agents::TurnErrorClass::NotEntitled
            && !rimz::harness::hook_drain::is_replay()
        {
            if let Some(state) = agent_state(
                store,
                agent,
                &rimz::ids::AgentSessionId::from(context_agent_id),
            ) {
                rimz::sidebar::refresh::usage::mark_entitlement_lapsed(
                    store.runtime_paths(),
                    &state.login_key(),
                    rimz::utils::time::unix_now_ms(),
                );
            } else {
                warn!(agent = agent.spec().kind, session = %context_agent_id, "lifecycle: entitlement marker has no agent row");
            }
        }
    }
    if turn_error_updated {
        let _ = rimz::wakeup::wake_store_delta(store.runtime_paths(), None, None);
    }

    merge_observed_context(store, agent, decoded);

    let shared_pricing_cache_path = store.runtime_paths().shared_pricing_table_path();

    let prior = rimz::store::agent_context::read_one(
        store.runtime_paths(),
        agent.spec().kind,
        context_agent_id,
    );
    let local_model_hint = model_hint.or_else(|| {
        prior
            .as_ref()
            .and_then(|record| record.context.model_id.as_deref())
    });
    let prior_transcript_path = prior
        .as_ref()
        .and_then(|record| record.transcript_path.as_deref());
    let selected_transcript_path = transcript_path.or(prior_transcript_path);
    let prior_transcript_stat = (selected_transcript_path == prior_transcript_path)
        .then(|| {
            prior
                .as_ref()
                .and_then(|record| record.transcript_stat.as_ref())
        })
        .flatten();
    let prior_spend_fold = (selected_transcript_path == prior_transcript_path)
        .then(|| prior.as_ref().and_then(|record| record.spend_fold.as_ref()))
        .flatten();
    let login_env = rimz::harness::hook_drain::capture_env();
    // Every hook that refreshes context is itself later activity or leaves
    // Waiting, so the open ask is left to the tick and watch passes.
    let refresh_ctx = rimz::agents::LocalContextRefreshCtx {
        open_permission_since: None,
        prior_permission_settle: None,
        login_env: &login_env,
        agent_id: context_agent_id,
        model_hint: local_model_hint,
        prior_session_name: prior
            .as_ref()
            .and_then(|record| record.context.session_name.as_deref()),
        prior_model_display_name: prior
            .as_ref()
            .and_then(|record| record.context.model_display_name.as_deref()),
        current_transcript_path: transcript_path,
        prior_transcript_path: selected_transcript_path,
        prior_transcript_stat,
        prior_spend_fold,
        prior_model_context_limits_key: prior
            .as_ref()
            .and_then(|record| record.model_context_limits_key.as_ref()),
        shared_pricing_cache_path: &shared_pricing_cache_path,
    };
    let mut refresh =
        agent.local_context_refresh(rimz::agents::RefreshTrigger::Hook(event_name), &refresh_ctx);
    supplement_realtime_cost(
        agent,
        context_agent_id,
        &shared_pricing_cache_path,
        turn_ended,
        prior.as_ref(),
        &mut refresh,
    );
    let Some(refresh) = refresh else {
        return;
    };
    if let Err(err) = rimz::store::agent_context::merge_local_context(
        store.runtime_paths(),
        agent.spec(),
        context_agent_id,
        refresh,
        jiff::Timestamp::now(),
    ) {
        warn!(
            agent = agent.spec().kind,
            event = %event_name,
            error = %err,
            "lifecycle: failed to merge local context sidecar",
        );
    } else {
        let _ = rimz::wakeup::wake_store_delta(store.runtime_paths(), None, None);
    }
}

pub(super) fn supplement_realtime_cost(
    agent: &AgentDefinition,
    context_agent_id: &str,
    pricing_cache_path: &Path,
    turn_ended: bool,
    prior: Option<&rimz::agents::context::record::AgentContextRecord>,
    refresh: &mut Option<rimz::agents::LocalContextRefresh>,
) {
    if !turn_ended || refresh_total_cost(refresh.as_ref()).is_some() {
        return;
    }
    let policy = realtime_cost_reconciliation(agent);
    let replace = match policy {
        rimz::agents::definition::RealtimeCostReconciliation::None => return,
        rimz::agents::definition::RealtimeCostReconciliation::Replace => true,
        rimz::agents::definition::RealtimeCostReconciliation::Supplement => false,
    };

    let prior_path = refresh
        .as_ref()
        .and_then(|refresh| refresh.transcript_path.as_deref())
        .or_else(|| prior.and_then(|record| record.transcript_path.as_deref()))
        .map(Path::new);
    let Some(path) = agent.session_transcript(
        context_agent_id,
        prior_path,
        &rimz::harness::hook_drain::capture_env(),
    ) else {
        return;
    };
    let Some(stat) = agent.transcript_stat(&path) else {
        return;
    };
    if !replace
        && prior_total_cost(prior).is_some()
        && prior
            .and_then(|record| record.transcript_stat.as_ref())
            .is_some_and(|prior_stat| *prior_stat == stat)
        && refresh
            .as_ref()
            .and_then(|refresh| refresh.transcript_stat.as_ref())
            .is_none_or(|refresh_stat| *refresh_stat == stat)
    {
        return;
    }

    let prices = rimz::agents::pricing::cached_book(pricing_cache_path);
    let Some(cost) =
        rimz::agents::spending::session_cost_usd(agent, context_agent_id, &path, &prices)
    else {
        return;
    };

    // A Supplement policy, such as Claude's live statusline, reconciles
    // live-session-only figures upward from the transcript without dragging
    // down a fresher live figure the price book cannot rebuild.
    if !replace
        && prior_total_cost(prior)
            .is_some_and(|prior_usd| cost.total_cost_usd.unwrap_or_default() <= prior_usd)
    {
        return;
    }

    let refresh = refresh.get_or_insert_default();
    refresh.context.cost = rimz::agents::FieldPatch::Set(cost);
    refresh.transcript_path = Some(path.to_string_lossy().into_owned());
    refresh.transcript_stat = Some(stat);
}

pub(super) fn realtime_cost_reconciliation(
    agent: &AgentDefinition,
) -> rimz::agents::definition::RealtimeCostReconciliation {
    agent.spec().capabilities.realtime_cost_reconciliation
}

pub(super) fn refresh_total_cost(
    refresh: Option<&rimz::agents::LocalContextRefresh>,
) -> Option<f64> {
    refresh
        .and_then(|refresh| match &refresh.context.cost {
            rimz::agents::FieldPatch::Set(cost) => Some(cost),
            rimz::agents::FieldPatch::Keep | rimz::agents::FieldPatch::Clear => None,
        })
        .and_then(|cost| cost.total_cost_usd)
}

pub(super) fn prior_total_cost(
    prior: Option<&rimz::agents::context::record::AgentContextRecord>,
) -> Option<f64> {
    prior
        .and_then(|record| record.context.cost.as_ref())
        .and_then(|cost| cost.total_cost_usd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agy_turn_end_prices_the_named_accounts_transcript() {
        let dir = tempfile::TempDir::new().unwrap();
        let session = "6b1f8f2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
        let named_home = dir.path().join("named");
        let logs = named_home
            .join(".gemini/antigravity-cli/brain")
            .join(session)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let row = serde_json::json!({"step_index": 1, "source": "MODEL",
            "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-07-13T23:23:10Z",
            "content": "answer", "model": "gemini-4-neon", "input_tokens": 1000,
            "cache_read_tokens": 0, "output_tokens": 100});
        std::fs::write(logs.join("transcript_full.jsonl"), format!("{row}\n")).unwrap();
        let prices = dir.path().join("pricing.sqlite");
        rimz::agents::pricing::testkit::seed_cache_at(
            &prices,
            r#"{"gemini-4-neon":{"input_cost_per_token":3e-6,"output_cost_per_token":1.5e-5}}"#,
        );
        let frame = rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: rimz::ids::AgentKind::new_unchecked("antigravity"),
            event: Some("Stop".into()),
            payload: "{}".into(),
            cwd: dir.path().to_path_buf(),
            hook_pid: std::process::id(),
            env: std::collections::BTreeMap::from([(
                "HOME".into(),
                named_home.display().to_string(),
            )]),
        };
        let agent = rimz::agents::definition_by_kind("antigravity").unwrap();
        let stop = serde_json::json!({"conversationId": session, "fullyIdle": true});
        let decoded = agent.decode_hook("Stop", &stop, &frame.env).unwrap();
        let turn_ended =
            super::super::ends_turn(decoded.lifecycle().map(|observation| &observation.signal));
        let mut refresh = None;
        rimz::harness::hook_drain::with_frame_env(
            &frame,
            rimz::harness::hook_drain::FrameAttempt::First,
            || {
                supplement_realtime_cost(agent, session, &prices, turn_ended, None, &mut refresh);
            },
        );
        let usd = refresh_total_cost(refresh.as_ref()).expect("the turn end is priced");
        assert!(
            (usd - (1000.0 * 3e-6 + 100.0 * 1.5e-5)).abs() < 1e-12,
            "{usd}"
        );
    }

    struct SessionEndRefreshAdapter;

    impl rimz::agents::capabilities::CoreCapability for SessionEndRefreshAdapter {
        fn spec(&self) -> &'static rimz::agents::AgentSpec {
            rimz::agents::definition_by_kind("grok").unwrap().spec()
        }
    }

    impl rimz::agents::capabilities::HookCapability for SessionEndRefreshAdapter {
        fn decode_hook(
            &self,
            event_name: &str,
            payload: &Value,
            login_env: &std::collections::BTreeMap<String, String>,
        ) -> rimz::agents::Result<rimz::agents::HookOutput> {
            rimz::agents::definition_by_kind("grok")
                .unwrap()
                .decode_hook(event_name, payload, login_env)
        }
    }

    impl rimz::agents::capabilities::ContextCapability for SessionEndRefreshAdapter {
        fn local_context_refresh(
            &self,
            _trigger: rimz::agents::RefreshTrigger<'_>,
            _ctx: &rimz::agents::LocalContextRefreshCtx<'_>,
        ) -> Option<rimz::agents::LocalContextRefresh> {
            let mut refresh = rimz::agents::LocalContextRefresh::default();
            refresh.context.session_preview =
                rimz::agents::FieldPatch::Set("final local context".to_owned());
            Some(refresh)
        }
    }

    #[test]
    fn native_session_end_repopulates_context_from_local_refresh() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace_id =
            rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
        let paths = rimz::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime =
            rimz::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id,
            project_root: "/tmp/hooks-test".into(),
            cwd_project_root: None,
            root_class: rimz::workspace::RootClass::Directory,
            worktree_root: "/tmp/hooks-test".into(),
            worktree_branch: None,
            session_name: "hooks-test".to_owned(),
            mux_hint: None,
        };
        let adapter = Box::leak(Box::new(SessionEndRefreshAdapter));
        let definition = rimz::agents::AgentDefinition::new(adapter);
        let payload = serde_json::json!({
            "sessionId": "root-session",
            "cwd": "/tmp/hooks-test"
        });
        let mut decoded = definition
            .decode_hook("SessionEnd", &payload, &std::collections::BTreeMap::new())
            .expect("session end decodes");
        assert!(decoded.ends_session());
        let event_name = decoded.event_name().to_owned();
        let agent_id = decoded.context_agent_id().unwrap().to_string();

        let mut context = rimz::agents::AgentContext::new("grok", jiff::Timestamp::now());
        context.model_id = Some("stale-model".to_owned());
        rimz::store::agent_context::merge_observed(
            store.runtime_paths(),
            "grok",
            "root-session",
            context,
        )
        .expect("context sidecar writes");
        manage_agent_context(AgentContextHook {
            workspace: &workspace,
            store: &store,
            agent: &definition,
            context: LifecycleEventContext {
                event_name: &event_name,
                decoded: &mut decoded,
                agent_id: &agent_id,
                parent_agent_id: None,
                parent_activity_id: None,
                model_hint: None,
                transcript_path: None,
                turn_ended: false,
                tool_run: rimz::agent_activity::ToolRun::Reset,
                tool_used: false,
                ping_edge: false,
            },
        });

        let context =
            rimz::store::agent_context::read_one(store.runtime_paths(), "grok", "root-session")
                .expect("local refresh repopulates ended context")
                .context;
        assert_eq!(context.model_id, None);
        assert_eq!(
            context.session_preview.as_deref(),
            Some("final local context")
        );
    }

    #[test]
    fn subagent_stop_touches_child_and_parent_activity() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace_id =
            rimz::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
        let paths = rimz::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime =
            rimz::disk::paths::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id,
            project_root: "/tmp/hooks-test".into(),
            cwd_project_root: None,
            root_class: rimz::workspace::RootClass::Directory,
            worktree_root: "/tmp/hooks-test".into(),
            worktree_branch: None,
            session_name: "hooks-test".to_owned(),
            mux_hint: None,
        };
        let definition = rimz::agents::definition_by_kind("claude").unwrap();
        let payload = serde_json::json!({
            "session_id": "root-session",
            "agent_id": "child-session",
            "agent_type": "Explore",
        });
        let mut decoded = definition
            .decode_hook("SubagentStop", &payload, &std::collections::BTreeMap::new())
            .expect("subagent stop decodes");

        manage_agent_context(AgentContextHook {
            workspace: &workspace,
            store: &store,
            agent: definition,
            context: LifecycleEventContext {
                event_name: "SubagentStop",
                decoded: &mut decoded,
                agent_id: "child-session",
                parent_agent_id: Some("root-session"),
                parent_activity_id: Some("root-session"),
                model_hint: None,
                transcript_path: None,
                turn_ended: false,
                tool_run: rimz::agent_activity::ToolRun::Reset,
                tool_used: false,
                ping_edge: false,
            },
        });

        let mut touched = rimz::agent_activity::read_for_keys(
            store.runtime_paths(),
            [("claude", "child-session"), ("claude", "root-session")],
        )
        .into_iter()
        .map(|activity| activity.agent_id.to_string())
        .collect::<Vec<_>>();
        touched.sort();
        assert_eq!(touched, ["child-session", "root-session"]);
    }

    #[test]
    fn realtime_cost_policy_pins_every_builtin_and_plugins() {
        let builtins: Vec<_> = rimz::agents::all_definitions().collect();
        assert_eq!(builtins.len(), 18);

        let policy = |agent: &AgentDefinition| match realtime_cost_reconciliation(agent) {
            rimz::agents::definition::RealtimeCostReconciliation::Supplement => "supplement",
            rimz::agents::definition::RealtimeCostReconciliation::Replace => "replace",
            rimz::agents::definition::RealtimeCostReconciliation::None => "skip",
        };
        let mut actual: Vec<_> = builtins
            .iter()
            .map(|agent| (agent.spec().kind, policy(agent)))
            .collect();
        actual.sort_unstable_by_key(|(kind, _)| *kind);
        assert_eq!(
            actual,
            [
                ("amp", "skip"),
                ("antigravity", "supplement"),
                ("claude", "supplement"),
                ("codex", "supplement"),
                ("copilot", "replace"),
                ("deepseek", "supplement"),
                ("droid", "replace"),
                ("grok", "replace"),
                ("hermes", "skip"),
                ("kimi", "supplement"),
                ("kiro", "skip"),
                ("minimax", "skip"),
                ("muse", "skip"),
                ("omp", "replace"),
                ("opencode", "supplement"),
                ("pi", "supplement"),
                ("qoder", "skip"),
                ("qwen", "replace"),
            ]
        );

        let _plugins = rimz::agents::registry::overlay_standard_test_plugins();
        assert_eq!(
            policy(rimz::agents::definition_by_kind("testbot").unwrap()),
            "supplement"
        );
        assert_eq!(
            policy(rimz::agents::definition_by_kind("minimalbot").unwrap()),
            "skip"
        );
    }

    #[test]
    fn supplement_realtime_cost_pins_replace_supplement_and_skip_for_builtins_and_plugins() {
        let dir = tempfile::TempDir::new().unwrap();
        let prices = dir.path().join("pricing.sqlite");
        rimz::agents::pricing::testkit::seed_cache_at(
            &prices,
            r#"{"gpt-5":{"input_cost_per_token":1e-5,"output_cost_per_token":2e-5,"cache_creation_input_token_cost":1.25e-5,"cache_read_input_token_cost":1e-6}}"#,
        );

        let droid_transcript = dir.path().join("sess-1.settings.json");
        std::fs::write(
            &droid_transcript,
            r#"{"model":"gpt-5","tokenUsage":{"inputTokens":100,"outputTokens":20,"cacheCreationTokens":10,"cacheReadTokens":30,"thinkingTokens":5}}"#,
        )
        .unwrap();
        let droid_stat = rimz::agents::TranscriptStat::from_path(&droid_transcript).unwrap();
        let make_prior = |kind: &str,
                          path: &std::path::Path,
                          stat: Option<rimz::agents::TranscriptStat>,
                          cost: Option<f64>| {
            let mut context = rimz::agents::AgentContext::new(kind, jiff::Timestamp::now());
            context.cost = cost.map(|usd| rimz::agents::AgentCost {
                total_cost_usd: Some(usd),
                ..rimz::agents::AgentCost::default()
            });
            let mut record =
                rimz::agents::context::record::AgentContextRecord::new(kind, "sess-1", context);
            record.transcript_path = Some(path.to_string_lossy().into_owned());
            record.transcript_stat = stat;
            record
        };

        // Replace (`droid`): reconciles downward even when transcript_stat is unchanged.
        let droid = rimz::agents::definition_by_kind("droid").unwrap();
        let droid_prior = make_prior("droid", &droid_transcript, Some(droid_stat), Some(99.0));
        let mut droid_refresh = None;
        supplement_realtime_cost(
            droid,
            "sess-1",
            &prices,
            true,
            Some(&droid_prior),
            &mut droid_refresh,
        );
        let droid_usd =
            refresh_total_cost(droid_refresh.as_ref()).expect("replace updates downward");
        assert!(droid_usd > 0.0 && droid_usd < 1.0, "{droid_usd}");

        // Skip built-in (`amp`): leaves refresh untouched even on turn end with a prior file.
        let amp = rimz::agents::definition_by_kind("amp").unwrap();
        let amp_prior = make_prior("amp", &droid_transcript, None, None);
        let mut amp_refresh = None;
        supplement_realtime_cost(
            amp,
            "sess-1",
            &prices,
            true,
            Some(&amp_prior),
            &mut amp_refresh,
        );
        assert!(amp_refresh.is_none());

        // Protocol-1 plugins: `costbot` (emits `context`) supplements upward only;
        // `silentbot` (omits `context`, identical spend probe) skips completely.
        // Read the request first so the probe cannot exit while the caller is writing it.
        let probe_cmd = serde_json::to_string(
            r#"IFS= read -r request && printf '{"entries":[{"thread_id":"sess-1","timestamp":"2026-07-13T23:23:10Z","model":"m","input_tokens":10,"output_tokens":5,"cost_usd":1.25}]}\n'"#,
        )
        .unwrap();
        let cost_manifest = format!(
            "protocol = 1\nkind = \"costbot\"\ndisplay-name = \"Cost Bot\"\nprocess-names = [\"costbot\"]\nemits = [\"session_start\", \"context\"]\nsetup-doc = \"README.md\"\n[probes]\nspend = [\"/bin/sh\", \"-c\", {probe_cmd}]\n"
        );
        let silent_manifest = format!(
            "protocol = 1\nkind = \"silentbot\"\ndisplay-name = \"Silent Bot\"\nprocess-names = [\"silentbot\"]\nemits = [\"session_start\"]\nsetup-doc = \"README.md\"\n[probes]\nspend = [\"/bin/sh\", \"-c\", {probe_cmd}]\n"
        );
        let _plugins = rimz::agents::registry::overlay_test_plugins(&[
            ("costbot", &cost_manifest),
            ("silentbot", &silent_manifest),
        ]);
        let plugin_transcript = dir.path().join("plugin.jsonl");
        std::fs::write(&plugin_transcript, "{}\n").unwrap();

        let costbot = rimz::agents::definition_by_kind("costbot").unwrap();
        let cost_prior_empty = make_prior("costbot", &plugin_transcript, None, None);
        let mut cost_refresh = None;
        supplement_realtime_cost(
            costbot,
            "sess-1",
            &prices,
            true,
            Some(&cost_prior_empty),
            &mut cost_refresh,
        );
        assert_eq!(refresh_total_cost(cost_refresh.as_ref()), Some(1.25));

        // Supplement never drags down a higher prior live cost.
        let cost_prior_higher = make_prior("costbot", &plugin_transcript, None, Some(2.50));
        let mut higher_refresh = None;
        supplement_realtime_cost(
            costbot,
            "sess-1",
            &prices,
            true,
            Some(&cost_prior_higher),
            &mut higher_refresh,
        );
        assert!(higher_refresh.is_none());

        let silentbot = rimz::agents::definition_by_kind("silentbot").unwrap();
        let silent_prior = make_prior("silentbot", &plugin_transcript, None, None);
        let mut silent_refresh = None;
        supplement_realtime_cost(
            silentbot,
            "sess-1",
            &prices,
            true,
            Some(&silent_prior),
            &mut silent_refresh,
        );
        assert!(silent_refresh.is_none());
    }

    // Capabilities this test double has no behavior for.
    impl rimz::agents::capabilities::InstallationCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::LaunchCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::SessionCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::TranscriptCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::AccountCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::SpendingCapability for SessionEndRefreshAdapter {}
    impl rimz::agents::capabilities::RuntimeControlCapability for SessionEndRefreshAdapter {}
}
