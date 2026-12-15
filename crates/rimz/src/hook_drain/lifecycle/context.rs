//! Agent context sidecar merge and realtime-cost enrichment.

use super::*;

pub(super) fn manage_agent_context(ctx: AgentContextHook<'_>) {
    // Remove the session's statusline context sidecar before the normal
    // activity, merge, and refresh fall-through. Refresh-capable adapters can
    // then repopulate the ended row with their final local context reading.
    if ctx.context.decoded.ends_session()
        && let Err(err) = crate::store::agent_context::remove(
            ctx.store.runtime_paths(),
            ctx.agent.spec().kind,
            ctx.context.agent_id,
        )
    {
        warn!(
            agent = ctx.agent.spec().kind,
            event = %ctx.context.event_name,
            error = %err,
            "lifecycle: failed to remove the session's context sidecar",
        );
    }
    record_agent_activity(&ctx);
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
        model_hint,
        transcript_path,
        turn_ended,
        clears_retry,
        ..
    } = context;
    // Child details travel on the durable child observation. Provider payloads
    // can repeat root model/transcript fields, so root-scoped sidecars and
    // detached refreshes stay out of every exact-ID child path.
    if parent_agent_id.is_some() {
        return;
    }
    let sets_retry = decoded
        .observed_context()
        .is_some_and(|obs| obs.context.request_retry.is_some());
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
    if clears_retry
        && !sets_retry
        && agent.spec().may_supply(crate::agents::ValueClass::Card(
            crate::agents::CardValue::RequestRetry,
        ))
    {
        match crate::store::agent_context::clear_request_retry(
            store.runtime_paths(),
            agent.spec().kind,
            agent_id,
            crate::hook_drain::frame_timestamp(),
        ) {
            Ok(true) => {
                let _ = crate::wakeup::wake_store_delta(store.runtime_paths());
            }
            Ok(false) => {}
            Err(err) => {
                warn!(
                    agent = agent.spec().kind,
                    session = %agent_id,
                    tags.operation = "agent.context_retry_clear",
                    error = &err as &dyn std::error::Error,
                    "lifecycle: failed to clear request retry state",
                );
            }
        }
    }
    // An adapter can request a detached `rimz` helper after a lifecycle event.
    // Spawned with fresh stdio and never awaited, so it adds no latency to the
    // agent's turn.
    let refresh_ctx = crate::agents::LifecycleRefreshCtx {
        agent_id,
        workspace_id: &workspace.workspace_id,
        model_hint,
        server_url: decoded.routing().server_url(),
    };
    if let Some(spawn) = agent.context_refresh_spawn(
        crate::agents::RefreshTrigger::Hook(event_name),
        &refresh_ctx,
    ) {
        spawn_refresh_detached(&spawn);
    }
}

fn record_agent_activity(ctx: &AgentContextHook<'_>) {
    if crate::hook_drain::is_replay() {
        return;
    }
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
        tool_run,
        tool_used,
        signal,
        ping_edge,
        ..
    } = context;
    let record_progress = (decoded.records_progress() && !*ping_edge) || parent_agent_id.is_some();
    let tool_change = if *ping_edge {
        crate::agent_activity::ToolActivityChange::Keep
    } else {
        decoded.tool_activity_change(*signal)
    };
    let update_tools = !matches!(tool_change, crate::agent_activity::ToolActivityChange::Keep);
    if record_progress || *tool_used || update_tools {
        let heartbeat = record_progress.then_some(*tool_run);
        match crate::agent_activity::record_activity(
            store.runtime_paths(),
            agent.spec().kind,
            agent_id,
            heartbeat,
            *tool_used,
            tool_change,
            crate::hook_drain::frame_timestamp(),
        ) {
            Ok(outcome) => {
                if let Some(run) = heartbeat {
                    maybe_emit_tool_loop_escalated(
                        workspace,
                        agent,
                        agent_id,
                        run,
                        outcome.repeat_count,
                    );
                }
                if outcome.running_tool_changed {
                    let _ = crate::wakeup::wake_store_delta(store.runtime_paths());
                }
            }
            Err(err) => {
                warn!(
                    agent = agent.spec().kind,
                    event = %event_name,
                    error = %err,
                    "lifecycle: failed to update the agent activity heartbeat",
                );
            }
        }
    }
    if let Some(parent_agent_id) = parent_activity_id {
        touch_agent_activity(
            workspace,
            store,
            agent,
            event_name,
            parent_agent_id,
            crate::agent_activity::ToolRun::Reset,
            false,
        );
    }
}

fn maybe_emit_tool_loop_escalated(
    workspace: &ResolvedWorkspace,
    agent: &AgentDefinition,
    agent_id: &str,
    run: crate::agent_activity::ToolRun<'_>,
    repeat_count: u32,
) {
    if repeat_count
        != crate::config::AttentionConfig::load_lenient()
            .tool_repeat_attention_after
            .get()
    {
        return;
    }
    let crate::agent_activity::ToolRun::Call { tool, .. } = run else {
        return;
    };
    crate::diag::DiagSink::for_workspace(
        workspace.workspace_id.clone(),
        workspace.session_name.clone(),
        None,
    )
    .emit(crate::diag::record::DiagEvent::ToolLoopEscalated {
        agent_kind: agent.spec().kind_id(),
        agent_id: agent_id.into(),
        tool: tool.to_owned(),
        count: repeat_count,
    });
}

pub(super) fn touch_agent_activity(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    agent_id: &str,
    run: crate::agent_activity::ToolRun<'_>,
    tool_used: bool,
) {
    match crate::agent_activity::touch(
        store.runtime_paths(),
        agent.spec().kind,
        agent_id,
        run,
        tool_used,
        crate::hook_drain::frame_timestamp(),
    ) {
        Ok(count) => maybe_emit_tool_loop_escalated(workspace, agent, agent_id, run, count),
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
    let Some(mut context) = decoded.take_observed_context() else {
        return;
    };
    let frame_at = crate::hook_drain::frame_timestamp();
    context.context.observed_at = frame_at;
    context.context.set_reading_observed_at(frame_at);
    let kind = agent.spec().kind;
    let session = context.agent_id.clone();
    match crate::store::agent_context::merge_observation(store.runtime_paths(), kind, context) {
        Ok(true) => {
            let _ = crate::wakeup::wake_store_delta(store.runtime_paths());
        }
        Ok(false) => {}
        Err(err) => {
            warn!(
                agent = kind,
                session = %session,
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
            && marker.class == crate::agents::TurnErrorClass::NotEntitled
            && !crate::hook_drain::is_replay()
        {
            if let Some(state) = agent_state(
                store,
                agent,
                &crate::ids::AgentSessionId::from(context_agent_id),
            ) {
                crate::sidebar::refresh::usage::mark_entitlement_lapsed(
                    store.runtime_paths(),
                    &state.login_key(),
                    crate::utils::time::unix_now_ms(),
                );
            } else {
                warn!(agent = agent.spec().kind, session = %context_agent_id, "lifecycle: entitlement marker has no agent row");
            }
        }
    }
    if turn_error_updated {
        let _ = crate::wakeup::wake_store_delta(store.runtime_paths());
    }

    merge_observed_context(store, agent, decoded);

    let shared_pricing_cache_path = store.runtime_paths().shared_pricing_table_path();

    let prior = crate::store::agent_context::read_one(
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
    let login_env = crate::hook_drain::capture_env();
    // Every hook that refreshes context is itself later activity or leaves
    // Waiting, so the open ask is left to the tick and watch passes.
    let refresh_ctx = crate::agents::LocalContextRefreshCtx {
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
    let mut refresh = agent.local_context_refresh(
        crate::agents::RefreshTrigger::Hook(event_name),
        &refresh_ctx,
    );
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
    if let Err(err) = crate::store::agent_context::merge_local_context(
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
        let _ = crate::wakeup::wake_store_delta(store.runtime_paths());
    }
}

pub(super) fn supplement_realtime_cost(
    agent: &AgentDefinition,
    context_agent_id: &str,
    pricing_cache_path: &Path,
    turn_ended: bool,
    prior: Option<&crate::agents::context::record::AgentContextRecord>,
    refresh: &mut Option<crate::agents::LocalContextRefresh>,
) {
    if !turn_ended || refresh_total_cost(refresh.as_ref()).is_some() {
        return;
    }
    let policy = realtime_cost_reconciliation(agent);
    let replace = match policy {
        crate::agents::definition::RealtimeCostReconciliation::None => return,
        crate::agents::definition::RealtimeCostReconciliation::Replace => true,
        crate::agents::definition::RealtimeCostReconciliation::Supplement => false,
    };

    let prior_path = refresh
        .as_ref()
        .and_then(|refresh| refresh.transcript_path.as_deref())
        .or_else(|| prior.and_then(|record| record.transcript_path.as_deref()))
        .map(Path::new);
    let Some(path) = agent.session_transcript(
        context_agent_id,
        prior_path,
        &crate::hook_drain::capture_env(),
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

    let prices = crate::agents::pricing::cached_book(pricing_cache_path);
    let Some(cost) =
        crate::agents::spending::session_cost_usd(agent, context_agent_id, &path, &prices)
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
    refresh.context.cost = crate::agents::FieldPatch::Set(cost);
    refresh.transcript_path = Some(path.to_string_lossy().into_owned());
    refresh.transcript_stat = Some(stat);
}

pub(super) fn realtime_cost_reconciliation(
    agent: &AgentDefinition,
) -> crate::agents::definition::RealtimeCostReconciliation {
    agent.spec().capabilities.realtime_cost_reconciliation
}

pub(super) fn refresh_total_cost(
    refresh: Option<&crate::agents::LocalContextRefresh>,
) -> Option<f64> {
    refresh
        .and_then(|refresh| match &refresh.context.cost {
            crate::agents::FieldPatch::Set(cost) => Some(cost),
            crate::agents::FieldPatch::Keep | crate::agents::FieldPatch::Clear => None,
        })
        .and_then(|cost| cost.total_cost_usd)
}

pub(super) fn prior_total_cost(
    prior: Option<&crate::agents::context::record::AgentContextRecord>,
) -> Option<f64> {
    prior
        .and_then(|record| record.context.cost.as_ref())
        .and_then(|cost| cost.total_cost_usd)
}

#[cfg(test)]
mod tests;
