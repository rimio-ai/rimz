//! Lifecycle observation ingestion and transition checks.

use super::*;
use rimz::agents::ToolEffect;
use rimz::agents::{HookIngressOwner, SubagentCorrelationInput, SubagentSpawnInput};

const MAX_SUBAGENT_PARENT_CANDIDATES: usize = 64;

pub(super) fn record_lifecycle_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
    ingress_owner: HookIngressOwner,
    globals: &GlobalFlags,
) -> Result<Option<RecordedLifecycle>> {
    let Some(mut observation) = decoded.take_lifecycle() else {
        return Ok(None);
    };
    if let LifecycleSignal::AwaitingInput { ask_id, .. } = &mut observation.signal {
        ask_id.get_or_insert_with(rimz::ids::AskId::new);
    }
    if let Some(edit) = &mut observation.ask_queue {
        let prior = observation
            .agent_id
            .as_ref()
            .and_then(|id| agent_state(store, agent, id));
        let find_id = |key: &str| {
            prior
                .as_ref()?
                .queued_asks
                .iter()
                .find(|ask| ask.native_key == key)
                .map(|ask| ask.id.clone())
        };
        for question in &mut edit.queued {
            question.ask_id =
                Some(find_id(&question.native_key).unwrap_or_else(rimz::ids::AskId::new));
        }
        for answer in &mut edit.answered {
            answer.ask_id = find_id(&answer.native_key);
        }
    }
    if observation.usage.context_window.is_none()
        && let Some(model) = observation.launch.model.as_deref()
        && context_window_is_unset(store, agent.spec().kind, observation.agent_id.as_ref())
    {
        let prices =
            rimz::agents::pricing::cached_book(&store.runtime_paths().shared_pricing_table_path());
        observation.usage.context_window = agent.context_window_for_model(model, &prices);
    }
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
        globals,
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
pub(super) fn release_resolved_keyed_ask(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &HookOutput,
    payload: &Value,
    ingress_owner: HookIngressOwner,
    globals: &GlobalFlags,
) -> Result<Option<RecordedLifecycle>> {
    let Some(observation) = decoded.lifecycle() else {
        return Ok(None);
    };
    let incoming_key = match &observation.signal {
        LifecycleSignal::ToolUsed {
            native_key: Some(key),
            ..
        } => Some(key),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        } => None,
        _ => return Ok(None),
    };
    // A child's tool never answers its parent's ask on this path: Store
    // derives that edge from the child observation itself.
    if observation.parent_agent_id.is_some() {
        return Ok(None);
    }
    let Some(agent_id) = observation.agent_id.as_ref() else {
        return Ok(None);
    };
    let Some(open_key) = agent_state(store, agent, agent_id)
        .filter(|state| state.status == rimz::agents::AgentStatus::Waiting)
        .and_then(|state| state.open_ask?.native_key)
    else {
        return Ok(None);
    };
    if incoming_key == Some(&open_key) || !agent.tool_call_resolved(payload, &open_key) {
        return Ok(None);
    }
    record_derived_lifecycle_observation(
        workspace,
        store,
        agent,
        "AskCallResolved",
        AgentLifecycleObservation::new(
            Some(agent_id.clone()),
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: Some(open_key),
                turn_id: None,
            },
        ),
        ingress_owner,
        globals,
    )
    .map(Some)
}

/// Record what a provider's report that it rests stands for
/// (`HookOutput::reports_provider_rest`), decided here in log order on one audit
/// read. A turn the hook-folded row still holds open at the report's instant
/// (`AgentState::rest_interrupts_turn`) ends with `TurnInterrupted`, as another
/// provider's interrupt hook ends it; when the row also lists background shells
/// (`AgentState::rest_clears_background_shells`), the same observation empties
/// the list. A parked turn (`AgentState::rest_ends_parked_turn`) ends cleanly
/// with an unparked `TurnEnded` when the report rules out live native subagents
/// too (`HookOutput::provider_rest_ends_parked_turn`), keeping any owed
/// compaction continue and emptying listed shells when present. Any other row
/// (including a parked row whose report carries a live subagent) that still
/// lists shells clears them with a keyless `AskResolved` carrying an empty
/// `BackgroundShellReport::Snapshot`: `lifecycle::step` ignores `AskResolved`
/// on every non-waiting row, leaving status, phase, an owed compaction
/// continue, and any open supervised run untouched while `assemble_agent_state`
/// still applies the empty snapshot. The audit scope leaves out the transcript
/// overlay, which can open a turn before its hook. Any other row records
/// nothing.
pub(super) fn record_provider_rest(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &HookOutput,
    ingress_owner: HookIngressOwner,
    globals: &GlobalFlags,
) -> Result<Option<RecordedLifecycle>> {
    let Some(agent_id) = decoded.event_agent_id() else {
        return Ok(None);
    };
    let Some(row) =
        store.agent_with_context(&agent.spec().kind_id(), agent_id, rimz::RuntimeScope::Audit)?
    else {
        return Ok(None);
    };
    let reported_at = rimz::harness::hook_drain::frame_timestamp();
    let interrupts = row.rest_interrupts_turn(reported_at);
    let ends_parked =
        decoded.provider_rest_ends_parked_turn() && row.rest_ends_parked_turn(reported_at);
    let clears_shells = row.rest_clears_background_shells(reported_at);
    if !interrupts && !ends_parked && !clears_shells {
        return Ok(None);
    }
    let signal = if interrupts {
        LifecycleSignal::TurnInterrupted { turn_id: None }
    } else if ends_parked {
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }
    } else {
        LifecycleSignal::AskResolved { native_key: None }
    };
    let mut observation = AgentLifecycleObservation::new(Some(agent_id.clone()), signal);
    observation.transcript_path.clone_from(&row.transcript_path);
    observation.worktree_path.clone_from(&row.worktree_path);
    if clears_shells {
        observation.background_shells =
            Some(rimz::agents::BackgroundShellReport::Snapshot { shells: Vec::new() });
    }
    record_derived_lifecycle_observation(
        workspace,
        store,
        agent,
        decoded.event_name(),
        observation,
        ingress_owner,
        globals,
    )
    .map(Some)
}

fn context_window_is_unset(
    store: &Store,
    kind: &str,
    agent_id: Option<&rimz::ids::AgentSessionId>,
) -> bool {
    let Some(agent_id) = agent_id else {
        return false;
    };
    let Ok(snapshot) = store.snapshot_with_context(|_, _| false) else {
        return false;
    };
    find_agent(&snapshot.agents, kind, agent_id)
        .is_none_or(|state| state.usage.context_window.is_none())
}

/// The rollup's view of a root session for the launch-identity seed: whether
/// model and effort may still be seeded, and the model the row already shows.
/// Without a session id or a readable snapshot nothing is seeded, as with
/// `context_window_is_unset`.
pub(in crate::cli::hooks) fn root_identity_rollup(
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
    globals: &GlobalFlags,
) -> Result<RecordedLifecycle> {
    attach_agent_owner(ingress_owner, &mut observation);
    attach_agent_pane(&mut observation);
    record_mapped_lifecycle_observation(workspace, store, agent, event_name, observation, globals)
}

fn record_mapped_lifecycle_observation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    mut observation: AgentLifecycleObservation,
    globals: &GlobalFlags,
) -> Result<RecordedLifecycle> {
    // Launch identity belongs to the pane's root session. A child stop can
    // omit its optional label fields; filling those from the parent
    // process environment would overwrite the child's carried identity.
    if observation.parent_agent_id.is_none() && observation.agent_name.is_none() {
        observation.agent_name = agent_identity_env(
            observation.agent_pid,
            rimz::harness::launch::ENV_AGENT_NAME,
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
            agent.configured_identity(&rimz::harness::hook_drain::login_env())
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
        observation.launch.lane = Some(rimz::worktree::own_lane(
            &workspace.project_root,
            std::path::Path::new(path),
        ));
    }
    enrich_pane_stamp_from_cache(workspace, store, &mut observation);
    recover_focused_pane_binding(
        agent.spec().kind,
        agent.spec().capabilities.registers_lazily,
        globals.mux,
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
            .is_some_and(|row| row.ends_turn_for_rimz(rimz::harness::hook_drain::frame_timestamp()))
    {
        observation.signal = LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: turn_id.clone(),
        };
    }
    let model_hint = observation.launch.model.clone().or(rollup_model);
    let spawned_subagents = if observation.parent_agent_id.is_none()
        && matches!(
            observation.signal,
            LifecycleSignal::ToolUsed { .. } | LifecycleSignal::TurnEnded { .. }
        ) {
        observation
            .agent_id
            .as_ref()
            .map_or_else(Vec::new, |parent_id| {
                agent.spawned_subagents(SubagentSpawnInput {
                    parent_agent_id: parent_id,
                    parent_transcript_path: observation.transcript_path.as_deref().map(Path::new),
                    parent_workspace: observation.worktree_path.as_deref().map(Path::new),
                    login_env: &rimz::harness::hook_drain::login_env(),
                })
            })
    } else {
        Vec::new()
    };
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

/// Join a hook's session to its parent: a known provider-native child by its row, whatever the
/// signal and state snapshots included, else a new one by its parent's transcript among the
/// roots on its pane. A hook the adapter reports as a native subagent's opener
/// (`HookOutput::opens_native_subagent`) that no transcript joins yet takes the one live root of
/// its kind on its pane as parent when that root runs in the hook's workspace, and joins
/// nothing when that root is absent, not unique, or elsewhere; the parent's reverse pass later
/// fills its spawn metadata.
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
    let prior_state = find_agent(&snapshot.agents, agent.spec().kind, child_id);
    // Pane-backed launched children keep ordinary multi-turn lifecycle and run
    // completion semantics. Their durable parent stamp is carried by the
    // rollup; only provider-native children normalize root turn signals into
    // subagent signals here.
    if prior_state.is_some_and(|state| state.launch_depth.is_some()) {
        return;
    }
    if let Some(parent_id) = prior_state
        .and_then(|state| state.parent_agent_id.clone())
        .filter(|parent_id| parent_id != child_id)
    {
        observation.parent_agent_id = Some(parent_id);
        if !observation.is_state_snapshot() {
            normalize_correlated_subagent_signal(observation);
        }
        return;
    }
    if observation.is_state_snapshot()
        || !matches!(
            observation.signal,
            LifecycleSignal::TurnStarted { .. }
                | LifecycleSignal::TurnEnded {
                    parked_on_background: false,
                    ..
                }
        )
    {
        return;
    }
    let (Some(pane_id), Some(child_workspace)) = (
        observation.pane_id.as_ref(),
        observation.worktree_path.as_deref().map(Path::new),
    ) else {
        return;
    };
    let mut candidates = snapshot
        .agents
        .iter()
        .filter(|state| {
            state.kind.as_str() == agent.spec().kind
                && state.agent_id != *child_id
                && state
                    .pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == *pane_id)
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|state| std::cmp::Reverse(state.last_activity));
    let parent_workspace = |candidate: &rimz::agents::AgentState| {
        candidate
            .worktree_path
            .as_deref()
            .map_or(workspace.worktree_root.clone(), std::path::PathBuf::from)
    };
    let pane_root = {
        let mut live_roots = candidates.iter().filter(|state| {
            state.parent_agent_id.is_none()
                && state.ended_at.is_none()
                && !state.agent_id.is_provisional()
        });
        match (live_roots.next(), live_roots.next()) {
            (Some(root), None)
                if opens_native_subagent
                    && same_canonical_path(child_workspace, &parent_workspace(root)) =>
            {
                Some(root.agent_id.clone())
            }
            _ => None,
        }
    };
    if candidates.len() > MAX_SUBAGENT_PARENT_CANDIDATES {
        debug!(
            kind = agent.spec().kind,
            child_id = child_id.as_str(),
            candidates = candidates.len(),
            "lifecycle: skipped the subagent transcript scan because the pane-local parent set exceeded its bound",
        );
        candidates.clear();
    }

    let login_env = rimz::harness::hook_drain::login_env();
    let mut matched = candidates.into_iter().filter_map(|candidate| {
        let correlation = agent.correlate_subagent(SubagentCorrelationInput {
            child_agent_id: child_id,
            child_workspace: Some(child_workspace),
            parent_agent_id: &candidate.agent_id,
            parent_workspace: Some(&parent_workspace(candidate)),
            parent_transcript_path: candidate.transcript_path.as_deref().map(Path::new),
            login_env: &login_env,
        })?;
        let root_parent = candidate
            .parent_agent_id
            .as_ref()
            .unwrap_or(&candidate.agent_id)
            .clone();
        let root_parent_kind = candidate
            .parent_agent_kind
            .as_ref()
            .unwrap_or(&candidate.kind)
            .clone();
        (root_parent != *child_id).then_some((root_parent, root_parent_kind, correlation))
    });
    let Some((parent_id, parent_kind, correlation)) = matched.next() else {
        if let Some(parent_id) = pane_root {
            observation.parent_agent_id = Some(parent_id);
            normalize_correlated_subagent_signal(observation);
        }
        return;
    };
    if matched.next().is_some() {
        debug!(
            kind = agent.spec().kind,
            child_id = child_id.as_str(),
            "lifecycle: ambiguous pane-local subagent parents — correlation quarantined",
        );
        return;
    }
    observation.parent_agent_id = Some(parent_id);
    if parent_kind.as_str() != agent.spec().kind {
        observation.launch.parent_agent_kind = Some(parent_kind);
    }
    observation.agent_name = correlation.agent_name;
    observation.launch.role = correlation.role;
    observation.task = correlation.task;
    observation.prompt = rimz::agents::SanitizedPrompt::new(correlation.prompt.as_deref());
    observation.launch.model = correlation.model;
    normalize_correlated_subagent_signal(observation);
}

/// Whether `a` and `b` name one directory; a path that does not resolve matches nothing, as
/// the transcript join refuses it.
fn same_canonical_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn normalize_correlated_subagent_signal(observation: &mut AgentLifecycleObservation) {
    observation.signal = match observation.signal {
        LifecycleSignal::TurnStarted { .. } => LifecycleSignal::SubagentStarted,
        LifecycleSignal::TurnEnded {
            errored,
            parked_on_background: false,
            ..
        } => LifecycleSignal::SubagentStopped { errored },
        ref signal => signal.clone(),
    };
}

fn log_lifecycle_receipt(
    kind: &str,
    observation: &AgentLifecycleObservation,
    receipt: &rimz::store::writer::AgentLifecycleReceipt,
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
    to: rimz::agents::AgentStatus,
    transition: &rimz::agents::LifecycleTransition,
) {
    match transition {
        rimz::agents::LifecycleTransition::Reconciled { from, reason } => warn!(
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
        rimz::agents::LifecycleTransition::Ignored { reason } => debug!(
            target: "rimz::agent::lifecycle",
            kind,
            agent_id,
            signal = ?signal,
            reason,
            "ignored lifecycle signal",
        ),
        rimz::agents::LifecycleTransition::Normal => {}
    }
}
