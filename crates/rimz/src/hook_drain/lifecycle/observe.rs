//! Lifecycle observation ingestion and transition checks.

use super::*;
use crate::agents::HookIngressOwner;

pub(super) fn record_lifecycle_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
    ingress_owner: HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<Option<RecordedLifecycle>> {
    let Some(mut observation) = decoded.take_lifecycle() else {
        return Ok(None);
    };
    if decoded.event_name() == crate::agents::PROVIDER_PERMISSION_ASK_EVENT
        && matches!(observation.signal, LifecycleSignal::AwaitingInput { .. })
    {
        let admitted = observation
            .agent_id
            .as_ref()
            .and_then(|agent_id| {
                store
                    .agent_with_context(
                        &agent.spec().kind_id(),
                        agent_id,
                        crate::RuntimeScope::Audit,
                    )
                    .transpose()
            })
            .transpose()?
            .is_some_and(|row| {
                row.admits_provider_permission_ask(crate::hook_drain::frame_timestamp())
            });
        if !admitted {
            return Ok(None);
        }
    }
    observation.assign_ask_ids(|id| agent_state(store, agent, id));
    agent.attach_model_context_window(
        &mut observation,
        || {
            store
                .snapshot_with_context(|_, _| false)
                .ok()
                .map(|snapshot| snapshot.agents)
        },
        || crate::agents::pricing::cached_book(&store.runtime_paths().shared_pricing_table_path()),
    );
    attach_agent_owner(ingress_owner, &mut observation);
    attach_agent_pane(&mut observation);
    correlate_subagent_observation(
        workspace,
        store,
        agent,
        &mut observation,
        decoded.opens_native_subagent(),
    );
    record_mapped_lifecycle_observation(
        workspace,
        store,
        agent,
        decoded.event_name(),
        observation,
        mux_hint,
    )
    .map(Some)
}

/// Close a keyed ask whose own call the transcript already resolved, before
/// the tool event that would otherwise be ignored as its sibling or the clean
/// parked turn end that would otherwise hold it. Hooks alone cannot separate a
/// parallel sibling from a successor — both arrive as a tool with a different
/// key — or a card a script still holds open from one already rejected, since
/// an ask rejected with typed feedback fires no completion edge of its own. So
/// the ask's call id in the provider's transcript is the proof. The derived
/// answer edge is the same shape Store derives for a child's keyed completion
/// (`SubagentAskAnswered`), recorded first so the fold closes the ask before
/// the incoming event registers work.
/// Fails safe: no proof leaves the ask open for the next event to retry.
#[allow(clippy::too_many_arguments)]
pub(super) fn release_resolved_keyed_ask(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &HookOutput,
    payload: &Value,
    login_env: &BTreeMap<String, String>,
    ingress_owner: HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<Option<RecordedLifecycle>> {
    let Some(derived) = decoded.lifecycle().and_then(|observation| {
        observation.resolved_keyed_ask(agent, payload, login_env, |id| {
            agent_state(store, agent, id)
        })
    }) else {
        return Ok(None);
    };
    record_derived_lifecycle_observation(
        workspace,
        store,
        agent,
        AgentLifecycleObservation::ASK_CALL_RESOLVED_EVENT,
        derived,
        ingress_owner,
        mux_hint,
    )
    .map(Some)
}

/// Record what a provider's report that it rests stands for
/// (`HookOutput::reports_provider_rest`), decided in log order on one audit read through
/// [`crate::agents::AgentState::provider_rest_observation`]. The audit scope leaves out the
/// transcript overlay, which can open a turn before its hook.
pub(super) fn record_provider_rest(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &HookOutput,
    ingress_owner: HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<Option<RecordedLifecycle>> {
    let Some(agent_id) = decoded.event_agent_id() else {
        return Ok(None);
    };
    let Some(row) = store.agent_with_context(
        &agent.spec().kind_id(),
        agent_id,
        crate::RuntimeScope::Audit,
    )?
    else {
        return Ok(None);
    };
    let Some(observation) =
        row.provider_rest_observation(decoded, crate::hook_drain::frame_timestamp())
    else {
        return Ok(None);
    };
    record_derived_lifecycle_observation(
        workspace,
        store,
        agent,
        decoded.event_name(),
        observation,
        ingress_owner,
        mux_hint,
    )
    .map(Some)
}

/// The rollup's view of a root session for the launch-identity seed: whether
/// model and effort may still be seeded, and the model the row already shows.
/// Without a session id or a readable snapshot nothing is seeded, as with
/// [`AgentDefinition::attach_model_context_window`].
pub(in crate::hook_drain) fn root_identity_rollup(
    store: &Store,
    kind: &str,
    observation: &AgentLifecycleObservation,
) -> ((bool, bool), Option<String>) {
    let Some(agent_id) = observation.agent_id.as_ref() else {
        return ((false, false), None);
    };
    let Ok(snapshot) = store.snapshot_with_context(|_, _| false) else {
        return ((false, false), None);
    };
    let state = find_agent(&snapshot.agents, kind, agent_id);
    let seed = (
        observation.launch.model.is_none() && state.is_none_or(|state| state.model.is_none()),
        observation.launch.effort.is_none() && state.is_none_or(|state| state.effort.is_none()),
    );
    (seed, state.and_then(|state| state.model.clone()))
}

pub(super) fn record_derived_lifecycle_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    mut observation: AgentLifecycleObservation,
    ingress_owner: HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<RecordedLifecycle> {
    attach_agent_owner(ingress_owner, &mut observation);
    attach_agent_pane(&mut observation);
    record_mapped_lifecycle_observation(workspace, store, agent, event_name, observation, mux_hint)
}

fn record_mapped_lifecycle_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    mut observation: AgentLifecycleObservation,
    mux_hint: Option<MuxName>,
) -> Result<RecordedLifecycle> {
    // Launch identity belongs to the pane's root session. A child stop can
    // omit its optional label fields; filling those from the parent
    // process environment would overwrite the child's carried identity.
    if observation.parent_agent_id.is_none() && observation.agent_name.is_none() {
        observation.agent_name = agent_identity_env(
            observation.agent_pid,
            crate::harness::launch::ENV_AGENT_NAME,
            validate_agent_name_env,
        );
    }
    let mut rollup_model = None;
    if observation.parent_agent_id.is_none()
        && (observation.launch.role.is_none()
            || observation.launch.profile.is_none()
            || observation.launch.model.is_none()
            || observation.launch.effort.is_none())
    {
        let (seed, model) = root_identity_rollup(store, agent.spec().kind, &observation);
        rollup_model = model;
        let configured_identity = if seed.0 || seed.1 {
            agent.configured_identity(&crate::agents::ambient_env())
        } else {
            (None, None)
        };
        fill_root_launch_identity(
            &mut observation,
            configured_identity,
            seed,
            |agent_pid, var| agent_identity_env(agent_pid, var, validate_non_empty_identity_env),
        );
    }
    if observation.worktree_path.is_none() {
        observation.worktree_path = Some(workspace.worktree_root.display().to_string());
    }
    if observation.worktree_branch.is_none() {
        observation.worktree_branch = workspace.worktree_branch.clone();
    }
    if observation.parent_agent_id.is_none()
        && observation.launch.lane.is_none()
        && let Some(path) = observation.worktree_path.as_deref()
    {
        observation.launch.lane = Some(crate::worktree::own_lane(
            &workspace.project_root,
            std::path::Path::new(path),
        ));
    }
    enrich_pane_stamp_from_cache(workspace, store, &mut observation);
    recover_focused_pane_binding(
        agent.spec().kind,
        agent.spec().capabilities.registers_lazily,
        mux_hint,
        workspace,
        store,
        &mut observation,
    );
    // A stop while RimZ ends the turn for a hard compaction or a stall interrupt is RimZ's own:
    // it records as a clean turn end so no reader cancels, holds, or drops the owed continue or
    // wake.
    if let LifecycleSignal::TurnInterrupted { turn_id } = &observation.signal
        && observation
            .agent_id
            .as_ref()
            .and_then(|id| super::transcript::agent_state(store, agent, id))
            .is_some_and(|row| row.ends_turn_for_rimz(crate::hook_drain::frame_timestamp()))
    {
        observation.signal = LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: turn_id.clone(),
        };
    }
    let model_hint = observation.launch.model.clone().or(rollup_model);
    let spawned_subagents = observation.spawned_subagents(agent, None, crate::agents::ambient_env);
    let receipt = store.append_agent_lifecycle(AgentLifecycleIntent {
        session_name: &workspace.session_name,
        agent_kind: agent.spec().kind_id(),
        event_name,
        observation: &observation,
        spawned_subagents: &spawned_subagents,
    })?;
    let side_conversation = receipt.side_conversation.is_some();
    if side_conversation {
        debug!(agent = agent.spec().kind, "lifecycle: side conversation");
    } else {
        log_lifecycle_receipt(agent.spec().kind, &observation, &receipt);
    }
    Ok(RecordedLifecycle {
        model_hint,
        observation,
        receipt,
    })
}

fn correlate_subagent_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    observation: &mut AgentLifecycleObservation,
    opens_native_subagent: bool,
) {
    if observation.parent_agent_id.is_some() {
        return;
    }
    let Some(child_id) = observation.agent_id.as_ref() else {
        return;
    };
    let snapshot = match store.snapshot_with_context(|_, _| false) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            debug!(
                kind = agent.spec().kind,
                child_id = child_id.as_str(),
                error = %err,
                "lifecycle: skipped subagent correlation because the prior rollup was unreadable",
            );
            return;
        }
    };
    observation.correlate_subagent(
        agent,
        snapshot.agents.iter(),
        &workspace.worktree_root,
        opens_native_subagent,
        crate::agents::ambient_env,
    );
}

fn log_lifecycle_receipt(
    kind: &str,
    observation: &AgentLifecycleObservation,
    receipt: &crate::store::writer::AgentLifecycleReceipt,
) {
    let Some(agent_id) = observation.agent_id.as_deref() else {
        warn!(
            target: "rimz::agent::lifecycle",
            kind,
            signal = ?observation.signal,
            "session-less agent.lifecycle event — the reducer will quarantine it",
        );
        return;
    };
    if receipt.prior_status.is_none() && !observation.signal.establishes_identity() {
        debug!(
            target: "rimz::agent::binding",
            kind,
            agent_id,
            signal = ?observation.signal,
            "non-start lifecycle event observed for an unseen session",
        );
    }
    if let Some(transition) = receipt.transition {
        log_transition(
            kind,
            agent_id,
            observation.parent_agent_id.as_deref(),
            &observation.signal,
            transition.next.status,
            &transition.kind.into(),
        );
        if transition.compaction_closed
            && !matches!(observation.signal, LifecycleSignal::CompactionEnded { .. })
        {
            debug!(
                target: "rimz::agent::lifecycle",
                kind,
                agent_id,
                signal = ?observation.signal,
                "closed compaction bracket on a non-compaction signal",
            );
        }
    }

    for event in receipt
        .events
        .iter()
        .filter(|event| receipt.primary_event_id.as_ref() != Some(&event.event_id))
    {
        log_transition(
            kind,
            event.agent_id.as_str(),
            event.parent_agent_id.as_deref(),
            &event.signal,
            event.status,
            &event.transition,
        );
    }
}

fn log_transition(
    kind: &str,
    agent_id: &str,
    parent_agent_id: Option<&str>,
    signal: &LifecycleSignal,
    to: crate::agents::AgentStatus,
    transition: &crate::agents::LifecycleTransition,
) {
    match transition {
        crate::agents::LifecycleTransition::Reconciled { from, reason } => warn!(
            target: "rimz::agent::lifecycle",
            kind,
            agent_id,
            parent_agent_id = parent_agent_id.unwrap_or(""),
            from = ?from,
            to = ?to,
            signal = ?signal,
            reason,
            "reconciled lifecycle transition",
        ),
        crate::agents::LifecycleTransition::Ignored { reason } => debug!(
            target: "rimz::agent::lifecycle",
            kind,
            agent_id,
            signal = ?signal,
            reason,
            "ignored lifecycle signal",
        ),
        crate::agents::LifecycleTransition::Normal => {}
    }
}
