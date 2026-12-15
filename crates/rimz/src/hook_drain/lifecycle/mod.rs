use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;
use tracing::{debug, warn};

use crate::Store;
#[cfg(test)]
use crate::agents::AgentState;
use crate::agents::lifecycle::LifecycleSignal;
use crate::agents::{AgentDefinition, AgentLifecycleObservation, HookOutput};
use crate::ids::MuxName;
use crate::store::snapshot::find_agent;
use crate::store::writer::AgentLifecycleIntent;
use crate::workspace::ResolvedWorkspace;

use super::binding::{enrich_pane_stamp_from_cache, recover_focused_pane_binding};
use super::owner::{attach_agent_owner, attach_agent_pane};

/// Whether a hook's lifecycle signal ends the turn, so its cost is due.
fn ends_turn(signal: Option<&LifecycleSignal>) -> bool {
    matches!(
        signal,
        Some(LifecycleSignal::TurnEnded { .. } | LifecycleSignal::TurnInterrupted { .. })
    )
}

/// Whether the store folded this lifecycle observation as a late turn report
/// whose provider turn id was already superseded by a later turn start.
fn is_superseded_turn_report(recorded: &RecordedLifecycle) -> bool {
    recorded
        .receipt
        .transition
        .is_some_and(crate::agents::lifecycle::Transition::is_superseded_turn_report)
}

mod active_time;
mod context;
mod delivery;
mod identity;
mod observe;
mod reactors;
mod runtime_env;
mod transcript;

use context::*;
use delivery::*;
use identity::{
    agent_identity_env, env_run_id, validate_agent_name_env, validate_non_empty_identity_env,
};
use observe::{
    record_derived_lifecycle_observation, record_lifecycle_observation, record_provider_rest,
    release_resolved_keyed_ask,
};
use reactors::ReactorCtx;
use transcript::*;

pub(super) use identity::fill_root_launch_identity;
#[cfg(test)]
pub(super) use observe::root_identity_rollup;

#[cfg(test)]
pub(super) fn handle_lifecycle_hook(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
    payload: &Value,
    ingress_owner: crate::agents::HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<crate::agents::HookReply> {
    let login_env = crate::utils::env::frame_env().unwrap_or_default();
    handle_lifecycle_frame(
        workspace,
        &workspace.worktree_root,
        store,
        agent,
        decoded,
        payload,
        &login_env,
        ingress_owner,
        mux_hint,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_lifecycle_frame(
    workspace: &ResolvedWorkspace,
    hook_cwd: &Path,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
    payload: &Value,
    login_env: &BTreeMap<String, String>,
    ingress_owner: crate::agents::HookIngressOwner,
    mux_hint: Option<MuxName>,
    recovered: &[crate::store::event::EventEnvelope],
) -> Result<crate::agents::HookReply> {
    let workflow_edge = is_workflow_edge(decoded);
    let replay = crate::hook_drain::is_replay();
    let agent_id = decoded.event_agent_id().cloned();
    let mut session_runs = FrameSessionRunLookup::default();
    let (released, recorded, derived) = if replay {
        let event_name = decoded.event_name().to_owned();
        decoded.take_lifecycle();
        let mut primary = None;
        let mut others = Vec::new();
        for envelope in recovered {
            let crate::store::event::EventKind::AgentLifecycle(payload) = envelope.kind() else {
                continue;
            };
            let Some(receipt) = store.recover_hook_lifecycle(envelope)? else {
                continue;
            };
            let recorded = RecordedLifecycle {
                model_hint: payload.observation.launch.model.clone(),
                observation: payload.observation,
                receipt,
            };
            if payload.event_name.as_deref() == Some(event_name.as_str())
                && recorded.observation.agent_id == agent_id
            {
                primary = Some(recorded);
            } else {
                others.push(recorded);
            }
        }
        (None, primary, others)
    } else {
        store.with_hook_transaction::<_, anyhow::Error>(|store| {
            let released = release_resolved_keyed_ask(
                workspace,
                store,
                agent,
                decoded,
                payload,
                login_env,
                ingress_owner,
                mux_hint,
            )?;
            let recorded = if decoded.reports_provider_rest() {
                record_provider_rest(workspace, store, agent, decoded, ingress_owner, mux_hint)?
            } else {
                record_lifecycle_observation(
                    workspace,
                    store,
                    agent,
                    decoded,
                    ingress_owner,
                    mux_hint,
                )?
            };
            let derived = if let Some(recorded) = recorded.as_ref().filter(|recorded| {
                recorded.receipt.side_conversation.is_none()
                    && !recorded.receipt.stale
                    && !recorded.receipt.fenced
                    && !is_superseded_turn_report(recorded)
                    && !recorded.observation.is_state_snapshot()
                    && recorded.observation.agent_id.is_some()
                    && recorded.observation.parent_agent_id.is_none()
            }) {
                derive_subagent_lifecycle(
                    workspace,
                    store,
                    agent,
                    &recorded.observation,
                    ingress_owner,
                    mux_hint,
                )?
            } else {
                Vec::new()
            };
            Ok((released, recorded, derived))
        })?
    };
    // A fenced crash leaves no envelope, so its frame is redone rather than replayed.
    if recorded
        .as_ref()
        .is_some_and(|recorded| recorded.receipt.fenced)
    {
        return Ok(decoded.reply().clone());
    }
    // A rest report or guarded permission ask that records nothing is no activity: it refreshes and
    // reacts to nothing.
    if (decoded.reports_provider_rest()
        || decoded.event_name() == crate::agents::PROVIDER_PERMISSION_ASK_EVENT)
        && recorded.is_none()
    {
        return Ok(decoded.reply().clone());
    }
    if let Some(recorded) = recorded.as_ref()
        && recorded.observation.is_state_snapshot()
    {
        merge_observed_context(store, agent, decoded);
        if recorded.receipt.rotation_due {
            spawn_auto_rotation(workspace);
        }
        // A prompt the agent took in mid-turn confirms its message without opening a turn.
        if recorded.observation.prompt.is_some()
            && !recorded.receipt.stale
            && !recorded.receipt.replaced
        {
            record_prompt_taken_in(workspace, store, agent, recorded, &mut session_runs);
        }
        return Ok(decoded.reply().clone());
    }
    // A replaced process's late event is kept in the log and triggers nothing.
    if recorded
        .as_ref()
        .is_some_and(|recorded| recorded.receipt.stale)
    {
        return Ok(decoded.reply().clone());
    }
    // A late turn report for a turn a later start superseded is kept in the log
    // and triggers no turn-end, run, activity, context, transcript, or reactor effects.
    if recorded.as_ref().is_some_and(is_superseded_turn_report) {
        if recorded
            .as_ref()
            .is_some_and(|recorded| recorded.receipt.rotation_due)
            || released
                .as_ref()
                .is_some_and(|released| released.receipt.rotation_due)
        {
            spawn_auto_rotation(workspace);
        }
        return Ok(decoded.reply().clone());
    }
    // A replaced session's event keeps its session-level effects only: none
    // of the agent's runs, deliveries, or archives answer to it.
    let replaced = recorded
        .as_ref()
        .is_some_and(|recorded| recorded.receipt.replaced);
    // The role index is read whole on each write, so only a session new to this room or one
    // (re)registering reaches it.
    let new_sessions = released
        .iter()
        .chain(recorded.iter())
        .chain(&derived)
        .filter(|record| {
            record.receipt.side_conversation.is_none()
                && (record.receipt.prior_status.is_none()
                    || matches!(
                        record.observation.signal,
                        crate::agents::LifecycleSignal::Registered
                    ))
        })
        .filter_map(|record| record.observation.agent_id.as_ref())
        .collect::<Vec<_>>();
    if !new_sessions.is_empty() {
        record_session_roles(store, agent, &new_sessions);
    }
    for record in released.iter().chain(recorded.iter()).chain(&derived) {
        if replay {
            crate::harness::team_stage::replay_lifecycle(
                workspace,
                store,
                &record.receipt,
                mux_hint,
            );
        } else {
            crate::harness::team_stage::react_to_lifecycle(
                workspace,
                store,
                &record.receipt,
                mux_hint,
            );
        }
    }
    if let Some(recorded) = recorded.as_ref()
        && let Some(side) = recorded.receipt.side_conversation.as_ref()
    {
        if !replay && let Some(host) = side.host.as_ref() {
            touch_agent_activity(
                workspace,
                store,
                agent,
                decoded.event_name(),
                host.as_str(),
                crate::agent_activity::ToolRun::Reset,
                false,
            );
            active_time::record_side_conversation(
                store,
                agent,
                &recorded.observation.signal,
                host.as_str(),
                side.host_running,
                decoded.event_name(),
            );
        }
        if recorded.receipt.rotation_due {
            spawn_auto_rotation(workspace);
        }
        return Ok(decoded.reply().clone());
    }
    let event_name = decoded.event_name().to_owned();
    let events: Vec<_> = released
        .iter()
        .chain(recorded.as_ref())
        .chain(&derived)
        .flat_map(|recorded| recorded.receipt.events.clone())
        .collect();
    let derived_rotation_due = derived.iter().any(|recorded| recorded.receipt.rotation_due);
    if derived_rotation_due || released.is_some_and(|released| released.receipt.rotation_due) {
        spawn_auto_rotation(workspace);
    }
    // A cache ping's open or close is not agent activity: it leaves the
    // heartbeat, active time, and the supervised run's reply and verdict alone.
    let ping_edge = recorded
        .as_ref()
        .and_then(|recorded| recorded.receipt.transition.as_ref())
        .is_some_and(|transition| transition.ping.is_some());
    let mut run_id = (!replaced)
        .then(|| session_runs.resolve(store, agent, agent_id.as_ref()))
        .flatten();
    record_native_answer(workspace, store, agent, decoded, recorded.as_ref());
    let (model_hint, transcript_path, observed_agent_id, parent_agent_id, signal) =
        match recorded.as_ref() {
            Some(recorded) => (
                recorded.model_hint.as_deref(),
                recorded.observation.transcript_path.as_deref(),
                recorded.observation.agent_id.clone(),
                recorded.observation.parent_agent_id.as_deref(),
                Some(&recorded.observation.signal),
            ),
            None => (None, None, None, None, None),
        };
    let turn_ended = ends_turn(signal);
    let root_tool_used =
        parent_agent_id.is_none() && matches!(signal, Some(LifecycleSignal::ToolUsed { .. }));
    let tool_call = agent.tool_call_signature(&event_name, payload, signal);
    let tool_run = tool_call
        .as_ref()
        .map_or(crate::agent_activity::ToolRun::Reset, |(tool, digest)| {
            crate::agent_activity::ToolRun::Call { tool, digest }
        });
    let context_agent_id = observed_agent_id
        .or_else(|| decoded.context_agent_id().cloned())
        .or_else(|| agent_id.clone());
    if !ping_edge {
        active_time::record(
            store,
            agent,
            decoded,
            recorded.as_ref(),
            context_agent_id.as_deref(),
            &event_name,
        );
    }
    if let Some(agent_id) = context_agent_id {
        let parent_activity_id = match signal {
            Some(LifecycleSignal::SubagentStopped { .. }) => parent_agent_id,
            _ => None,
        };
        manage_agent_context(AgentContextHook {
            workspace,
            store,
            agent,
            context: LifecycleEventContext {
                event_name: &event_name,
                decoded,
                agent_id: agent_id.as_str(),
                parent_agent_id,
                parent_activity_id,
                model_hint,
                transcript_path,
                turn_ended,
                clears_retry: signal.is_some_and(LifecycleSignal::clears_request_retry),
                tool_run,
                tool_used: root_tool_used,
                signal,
                ping_edge,
            },
        });
    }
    let mut run_completion = None;
    if let Some(recorded) = recorded.as_ref() {
        let assistant_message = assistant_message_for_lifecycle(recorded, run_id.is_some(), || {
            if decoded.reports_provider_rest() {
                rest_turn_end_assistant_message(agent, recorded)
            } else {
                decoded.final_message().map(ToOwned::to_owned)
            }
        });
        if !ping_edge && !replaced {
            run_completion = record_run_lifecycle(
                store,
                agent,
                &event_name,
                recorded,
                assistant_message.as_deref(),
                decoded.turn_error(),
                run_id.as_ref(),
            );
            // Before the reactor picks the card's queue head, so a due reminder is that head.
            if run_completion.is_none()
                && turn_ended
                && let Some(run_id) = run_id.as_ref()
                && let Err(error) = crate::harness::run::result_file::queue_reminder(
                    store,
                    &workspace.session_name,
                    run_id,
                )
            {
                warn!(%run_id, %error, "lifecycle: could not queue a result reminder");
            }
            if run_completion.is_none()
                && turn_ended
                && let Some(run_id) = run_id.as_ref()
                && let Err(error) = crate::harness::call::queue_answer_notice(
                    store,
                    &workspace.session_name,
                    run_id,
                )
            {
                warn!(%run_id, %error, "lifecycle: could not queue an owed-answer notice");
            }
            if turn_ended
                && parent_agent_id.is_none()
                && let Some(agent_id) = recorded.observation.agent_id.as_ref()
            {
                book_rest_close(store, agent, agent_id);
            }
        }
        let compaction_prompt = !replaced
            && matches!(
                recorded.observation.signal,
                LifecycleSignal::CompactionEnded {
                    failed: false,
                    echo: false,
                    ..
                }
            )
            && recorded.observation.prompt.is_some();
        let (in_flight, confirmed) = if replaced {
            (
                Vec::new(),
                ConfirmedPromptBatches::unconfirmed(
                    recorded.observation.prompt.as_deref().unwrap_or_default(),
                ),
            )
        } else if compaction_prompt {
            // Confirm and record any continuation prompt carried on the close before the
            // compaction ack withdraws queued records with broken premises.
            record_prompt_taken_in(workspace, store, agent, recorded, &mut session_runs);
            (
                Vec::new(),
                confirm_sent_message_for_lifecycle(store, agent, recorded, workspace),
            )
        } else {
            (
                in_flight_messages_for_lifecycle(store, agent, recorded),
                confirm_sent_message_for_lifecycle(store, agent, recorded, workspace),
            )
        };
        if !confirmed.delivered.is_empty() {
            session_runs.forget();
        }
        if run_id.is_none() && !replaced {
            run_id = session_runs.resolve(store, agent, recorded.observation.agent_id.as_ref());
        }
        let sections = if compaction_prompt {
            Vec::new()
        } else {
            confirmed.classify(&in_flight.iter().collect::<Vec<_>>())
        };
        let opened_by_human = crate::store::message::human_opened_turn(
            &recorded.observation,
            payload,
            &sections,
            &confirmed.delivered,
            env_run_id().is_some(),
        );
        if !replay {
            record_user_input_for_lifecycle(
                workspace,
                agent,
                recorded,
                opened_by_human && run_id.is_none(),
                user_input_state_root(store),
            );
            if opened_by_human && let Some(agent_id) = recorded.observation.agent_id.as_ref() {
                withdraw_idle_stop(store, agent, agent_id);
            }
        }
        let questions = match &recorded.observation.signal {
            LifecycleSignal::AwaitingInput { .. } => decoded.questions(),
            _ => &[],
        };
        if !decoded.reports_provider_rest()
            && let Err(err) = record_conversation(
                workspace,
                store,
                agent,
                recorded,
                ConversationInput {
                    assistant_message: assistant_message.as_deref(),
                    questions,
                    sections: &sections,
                    run_id: run_id.as_ref(),
                    mid_turn: false,
                },
            )
        {
            warn!(
                agent = agent.spec().kind,
                event = %event_name,
                error = %err,
                "lifecycle: failed to record transcript entry",
            );
        }
        let typed_by_human = opened_by_human
            || env_run_id().is_some()
                && typed_into_supervised_turn(
                    store,
                    run_id.as_ref(),
                    &recorded.observation,
                    payload,
                    &sections,
                    &confirmed.delivered,
                );
        record_raised_attention(
            workspace,
            store,
            agent,
            recorded,
            typed_by_human && !replay,
            assistant_message.as_deref(),
        );
        runtime_env::attach_runtime_env(
            workspace,
            hook_cwd,
            store,
            agent,
            decoded,
            recorded,
            &sections,
            ingress_owner,
        );
        if recorded.receipt.rotation_due {
            spawn_auto_rotation(workspace);
        }
    }
    reactors::dispatch(
        &ReactorCtx {
            workspace,
            store,
            primary_event_id: recorded
                .as_ref()
                .and_then(|recorded| recorded.receipt.primary_event_id.as_ref()),
            run_completion: run_completion.as_ref(),
            replaced,
            launch: recorded
                .as_ref()
                .and_then(|recorded| recorded.observation.launch_id.as_ref()),
        },
        &events,
    );
    if workflow_edge
        && run_completion
            .as_ref()
            .is_none_or(|run| !run.status.is_terminal())
        && let Ok(raw) = crate::utils::env::var("RIMZ_WORKFLOW_RUN")
    {
        match raw.parse::<crate::ids::WorkflowRunId>() {
            Ok(id) => crate::launcher::workflow_start::wake(store.paths(), &id),
            Err(error) => warn!(%raw, %error, "lifecycle: ignoring invalid workflow run id"),
        }
    }
    Ok(decoded.reply().clone())
}

/// Spawn a hook-triggered `rimz` helper detached, with all stdio nulled (the
/// fresh-stdio invariant for hook helper children). The hook drops the child
/// into the shared reaper, so it returns before the helper runs and never adds
/// latency to the agent's turn. Best-effort: a spawn failure is logged and
/// ignored; durable queue work remains pending for a later transition.
fn spawn_refresh_detached(spawn: &crate::agents::RefreshSpawn) {
    let result = crate::hook_drain::spawn_refresh_detached(spawn, "adapter-refresh");
    if let Err(err) = result {
        warn!(error = %err, "lifecycle: failed to spawn the adapter refresh helper");
    }
}

fn is_workflow_edge(decoded: &HookOutput) -> bool {
    decoded.lifecycle().is_some()
        || decoded.turn_error().is_some()
        || decoded.reports_provider_rest()
}

/// Harvest the conversation's last reply from its transcript only when a provider
/// rest report recorded a parked turn's clean end, never on an interrupt or shell
/// clear. Resolves the transcript by conversation id through the adapter so an
/// unreadable or absent transcript still ends the turn with no answer.
fn rest_turn_end_assistant_message(
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
) -> Option<String> {
    if !matches!(
        recorded.observation.signal,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            ..
        }
    ) {
        return None;
    }
    let agent_id = recorded.observation.agent_id.as_ref()?;
    let path = agent.session_transcript(agent_id.as_str(), None, &crate::agents::ambient_env())?;
    let messages = match agent.read_transcript_messages(&path, Some(agent_id)) {
        Ok(messages) => messages,
        Err(error) => {
            warn!(
                agent = agent.spec().kind,
                agent_id = %agent_id,
                %error,
                "lifecycle: failed to read transcript for rest turn end",
            );
            return None;
        }
    };
    messages
        .into_iter()
        .rev()
        .take_while(|message| message.role != crate::agents::transcript::TranscriptRole::User)
        .find(|message| {
            message.role == crate::agents::transcript::TranscriptRole::Assistant
                && !message.text.trim().is_empty()
        })
        .map(|message| message.text)
}

fn assistant_message_for_lifecycle(
    recorded: &RecordedLifecycle,
    supervised_run: bool,
    extract: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let needs_run_message =
        supervised_run && recorded.observation.signal.terminal_disposition().is_some();
    let needs_conversation_message = recorded.observation.parent_agent_id.is_none()
        && matches!(
            recorded.observation.signal,
            LifecycleSignal::TurnEnded { .. } | LifecycleSignal::AwaitingInput { .. }
        );
    (needs_run_message || needs_conversation_message)
        .then(extract)
        .flatten()
}

/// Whether the user typed into a supervised turn: a human section other than the run's own
/// prompt, which RimZ submits for the parent or the harness. A run that cannot be read
/// proves nothing, so the turn reads as RimZ's.
fn typed_into_supervised_turn(
    store: &Store,
    run_id: Option<&crate::RunId>,
    observation: &crate::agents::AgentLifecycleObservation,
    payload: &serde_json::Value,
    sections: &[crate::store::message::PromptSection<'_>],
    delivered: &[crate::store::message::MessageRecord],
) -> bool {
    let Some(run) = run_id.and_then(|id| crate::harness::run::load(store.paths(), id).ok()) else {
        return false;
    };
    let rimz_prompt = run.prompt_origin() != crate::store::run::RunPromptOrigin::Human;
    crate::store::message::human_opened_turn(observation, payload, sections, delivered, false)
        && sections.iter().any(|section| {
            section.origin == crate::transcript::SectionOrigin::Human
                && section
                    .record
                    .is_none_or(crate::store::message::MessageRecord::is_user_input)
                && !(rimz_prompt && section.record.is_none() && is_run_prompt(&run, &section.text))
        })
}

fn record_raised_attention(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    human: bool,
    reply: Option<&str>,
) {
    let kind = agent.spec().kind_id();
    let result = crate::store::raised::observe(
        store.paths(),
        &kind,
        &recorded.observation,
        recorded.receipt.transition,
        crate::hook_drain::frame_timestamp(),
        human,
        reply,
    );
    let closed = match result {
        Ok(closed) => closed,
        Err(error) => {
            warn!(%error, "lifecycle: could not update raised attention");
            return;
        }
    };
    let Some((ask, cause)) = closed else { return };
    let Some(agent_id) = recorded.observation.agent_id.as_ref() else {
        return;
    };
    let params = serde_json::json!({"ask_id": ask.ask_id, "cause": cause.as_str()});
    if let Err(error) = crate::store::raised::audit(
        store,
        &workspace.session_name,
        "ask.closed",
        &kind,
        agent_id,
        params,
    ) {
        warn!(%error, "lifecycle: could not record the raised ask close");
    }
}

fn derive_subagent_lifecycle(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    parent: &AgentLifecycleObservation,
    ingress_owner: crate::agents::HookIngressOwner,
    mux_hint: Option<MuxName>,
) -> Result<Vec<RecordedLifecycle>> {
    let Some(parent_agent_id) = parent.agent_id.as_ref() else {
        return Ok(Vec::new());
    };
    let observations = agent.derive_subagent_observations(crate::agents::SubagentSpawnInput {
        parent_agent_id,
        parent_transcript_path: parent.transcript_path.as_deref().map(std::path::Path::new),
        parent_workspace: Some(&workspace.worktree_root),
        login_env: &crate::agents::ambient_env(),
    });
    if observations.is_empty() {
        return Ok(Vec::new());
    }
    let snapshot = match store.snapshot_with_context(|_, _| false) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            debug!(
                kind = agent.spec().kind,
                error = %err,
                "lifecycle: skipped derived subagents because the prior rollup was unreadable",
            );
            return Ok(Vec::new());
        }
    };
    let kind = agent.spec().kind;
    let mut events = Vec::new();
    for observation in observations {
        let (Some(child_id), Some(parent_id)) = (
            observation.agent_id.as_ref(),
            observation.parent_agent_id.as_ref(),
        ) else {
            continue;
        };
        if find_agent(&snapshot.agents, kind, parent_id).is_none() {
            continue;
        }
        let prior = find_agent(&snapshot.agents, kind, child_id);
        let event_name = match &observation.signal {
            LifecycleSignal::SubagentStarted if prior.is_none() => "derivedSubagentStart",
            LifecycleSignal::SubagentStopped { .. }
                if !prior.is_some_and(|state| {
                    matches!(
                        state.status,
                        crate::agents::AgentStatus::Success | crate::agents::AgentStatus::Failed
                    )
                }) =>
            {
                "derivedSubagentStop"
            }
            _ => continue,
        };
        let recorded = record_derived_lifecycle_observation(
            workspace,
            store,
            agent,
            event_name,
            observation,
            ingress_owner,
            mux_hint,
        )?;
        events.push(recorded);
    }
    Ok(events)
}

/// The fixture root a test's user-input records go under, or `None` for the machine log. This
/// crate's tests get it by `cfg(test)`; the binary's unit tests link this library without that
/// flag, so they get it by entering through `testkit`.
fn user_input_state_root(store: &Store) -> Option<&std::path::Path> {
    #[cfg(feature = "testkit")]
    let testkit_scoped = crate::hook_drain::testkit::fixture_user_input_root_active();
    #[cfg(not(feature = "testkit"))]
    let testkit_scoped = false;

    if cfg!(test) || testkit_scoped {
        store.paths().root.ancestors().nth(2)
    } else {
        None
    }
}

struct RecordedLifecycle {
    model_hint: Option<String>,
    observation: AgentLifecycleObservation,
    receipt: crate::store::writer::AgentLifecycleReceipt,
}

/// Index each session's role for spend attribution: a subagent iff this hook runs
/// under a supervised run launched as one. A failed write only warns.
fn record_session_roles(
    store: &Store,
    agent: &AgentDefinition,
    sessions: &[&crate::ids::AgentSessionId],
) {
    use crate::agents::spending::session_roles::{self, AgentSeat, SessionRole, SessionRoleRecord};
    let subagent = env_run_id()
        .and_then(|run_id| crate::harness::run::load(store.paths(), &run_id).ok())
        .is_some_and(|run| run.subagent);
    let profile = agent_identity_env(
        None,
        crate::harness::launch::ENV_AGENT_PROFILE,
        validate_non_empty_identity_env,
    );
    let role = if subagent {
        let owner = agent_identity_env(
            None,
            crate::harness::launch::ENV_AGENT_ID,
            validate_non_empty_identity_env,
        )
        .and_then(
            |launch_id| match store.snapshot_with_context(|_, _| false) {
                Ok(snapshot) => session_roles::resolve_owner(&snapshot.agents, &launch_id.into()),
                Err(error) => {
                    debug!(%error, "lifecycle: could not resolve subagent owner from snapshot");
                    None
                }
            },
        );
        SessionRole::Subagent {
            profile: profile.unwrap_or_else(|| agent.spec().kind.to_owned()),
            owner,
        }
    } else {
        let team = agent_identity_env(
            None,
            crate::harness::launch::ENV_TEAM,
            validate_non_empty_identity_env,
        );
        let seat = AgentSeat::from_identity(
            profile.as_deref(),
            team.as_deref(),
            agent_identity_env(
                None,
                crate::harness::launch::ENV_AGENT_ROLE,
                validate_non_empty_identity_env,
            )
            .as_deref(),
            agent.spec().kind,
        );
        SessionRole::Agent {
            profile,
            seat: Some(seat),
        }
    };
    for session in sessions {
        let record = SessionRoleRecord {
            kind: agent.spec().kind_id(),
            session: (*session).clone(),
            role: role.clone(),
            at: jiff::Timestamp::now(),
        };
        if let Err(error) = session_roles::record(store.runtime_paths(), &record) {
            warn!(kind = agent.spec().kind, %session, %error, "lifecycle: failed to record session role");
        }
    }
}

fn spawn_auto_rotation(workspace: &ResolvedWorkspace) {
    spawn_refresh_detached(&crate::agents::RefreshSpawn {
        args: vec![
            "--root".to_owned(),
            workspace.project_root.display().to_string(),
            "workspace".to_owned(),
            "rotate-events".to_owned(),
        ],
    });
}

struct AgentContextHook<'a> {
    workspace: &'a ResolvedWorkspace,
    store: &'a Store,
    agent: &'a AgentDefinition,
    context: LifecycleEventContext<'a>,
}

struct LifecycleEventContext<'a> {
    event_name: &'a str,
    decoded: &'a mut HookOutput,
    agent_id: &'a str,
    parent_agent_id: Option<&'a str>,
    parent_activity_id: Option<&'a str>,
    model_hint: Option<&'a str>,
    transcript_path: Option<&'a str>,
    turn_ended: bool,
    clears_retry: bool,
    tool_run: crate::agent_activity::ToolRun<'a>,
    tool_used: bool,
    signal: Option<&'a LifecycleSignal>,
    ping_edge: bool,
}

struct ContextSidecarInput<'a> {
    workspace: &'a ResolvedWorkspace,
    store: &'a Store,
    agent: &'a AgentDefinition,
    event_name: &'a str,
    decoded: &'a mut HookOutput,
    context_agent_id: &'a str,
    model_hint: Option<&'a str>,
    transcript_path: Option<&'a str>,
    turn_ended: bool,
}

fn record_run_lifecycle(
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    recorded: &RecordedLifecycle,
    assistant_message: Option<&str>,
    turn_error: Option<&crate::agents::AgentTurnError>,
    run_id: Option<&crate::RunId>,
) -> Option<crate::store::run::RunRecord> {
    let run_id = run_id?;
    match crate::harness::run::settle_lifecycle(
        store,
        run_id,
        agent,
        &recorded.observation,
        assistant_message.map(ToOwned::to_owned),
        turn_error,
    ) {
        Ok(record) => record.or_else(|| {
            if !crate::hook_drain::is_replay() {
                return None;
            }
            crate::harness::run::load(store.paths(), run_id)
                .ok()
                .filter(|record| record.status.is_terminal())
        }),
        Err(err) => {
            warn!(
                agent = agent.spec().kind,
                event = %event_name,
                run_id = %run_id,
                error = %err,
                "lifecycle: failed to update the supervised run",
            );
            None
        }
    }
}

/// A rest stay's first turn end books its close. Best effort after the hook transaction: a
/// failure warns, and the agent stays. It reads the rows without attaching their sidecars, the
/// cost that grows with the fleet.
fn book_rest_close(store: &Store, agent: &AgentDefinition, agent_id: &crate::ids::AgentSessionId) {
    let Ok(snapshot) = store.snapshot_with_context(|_, _| false) else {
        return;
    };
    let Some(row) = find_agent(&snapshot.agents, agent.spec().kind, agent_id) else {
        return;
    };
    if let Err(error) =
        crate::harness::call::book_rest(store.paths(), row, crate::hook_drain::frame_timestamp())
    {
        warn!(%agent_id, %error, "lifecycle: could not book a rest stay's close, so it stays");
    }
}

/// A human prompt withdraws the session's pending idle stop. Best effort after
/// the hook transaction: a failure warns and leaves the rest of the frame to
/// run, and the stop stays armed.
fn withdraw_idle_stop(
    store: &Store,
    agent: &AgentDefinition,
    agent_id: &crate::ids::AgentSessionId,
) {
    let stop = match crate::store::idle_stop::withdraw_before(
        store.paths(),
        &agent.spec().kind_id(),
        agent_id,
        crate::hook_drain::frame_timestamp(),
    ) {
        Ok(Some(stop)) => stop,
        Ok(None) => return,
        Err(error) => {
            warn!(%error, "lifecycle: failed to withdraw idle stop on a human prompt");
            return;
        }
    };
    let label = store.snapshot_cached().ok().and_then(|snapshot| {
        find_agent(&snapshot.agents, agent.spec().kind, agent_id).map(|peer| {
            crate::address::agent_handle(peer, &crate::address::addressable_agents(&snapshot), true)
        })
    });
    crate::harness::assist_log::append(&crate::harness::assist_log::AssistRecord {
        at: jiff::Timestamp::now(),
        assist: crate::harness::assist_log::Assist::IdleStopWithdrawn {
            kind: agent.spec().kind_id(),
            agent_id: agent_id.clone(),
            label,
            idle_after_secs: stop.after_secs,
            requested_by: stop.requested_by,
            requested_at: stop.requested_at,
        },
    });
}

fn record_prompt_taken_in(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    session_runs: &mut FrameSessionRunLookup,
) {
    let in_flight = in_flight_messages_for_lifecycle(store, agent, recorded);
    let in_flight = in_flight.iter().collect::<Vec<_>>();
    let prompt = recorded.observation.prompt.as_deref().unwrap_or_default();
    let confirmed = confirm_prompt_batches(store, agent, recorded, workspace, prompt);
    if !confirmed.delivered.is_empty() {
        session_runs.forget();
    }
    let sections = confirmed.classify(&in_flight);
    let run_id = session_runs.resolve(store, agent, recorded.observation.agent_id.as_ref());
    if let Err(err) = record_conversation(
        workspace,
        store,
        agent,
        recorded,
        ConversationInput {
            assistant_message: None,
            questions: &[],
            sections: &sections,
            run_id: run_id.as_ref(),
            mid_turn: true,
        },
    ) {
        warn!(
            agent = agent.spec().kind,
            error = %err,
            "lifecycle: failed to record a prompt taken in mid-turn",
        );
    }
}

#[derive(Default)]
struct FrameSessionRunLookup {
    cached: Option<(Option<crate::ids::AgentSessionId>, Option<crate::RunId>)>,
}

impl FrameSessionRunLookup {
    fn resolve(
        &mut self,
        store: &Store,
        agent: &AgentDefinition,
        agent_id: Option<&crate::ids::AgentSessionId>,
    ) -> Option<crate::RunId> {
        self.resolve_with(agent_id, |id| session_run_id(store, agent, id))
    }

    fn resolve_with(
        &mut self,
        agent_id: Option<&crate::ids::AgentSessionId>,
        lookup: impl FnOnce(Option<&crate::ids::AgentSessionId>) -> Option<crate::RunId>,
    ) -> Option<crate::RunId> {
        if let Some((cached_id, cached_run)) = &self.cached
            && cached_id.as_ref() == agent_id
        {
            return cached_run.clone();
        }
        let resolved = lookup(agent_id);
        self.cached = Some((agent_id.cloned(), resolved.clone()));
        resolved
    }

    fn forget(&mut self) {
        self.cached = None;
    }
}

#[cfg(test)]
thread_local! {
    static SESSION_RUN_ID_LOOKUPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn session_run_id_lookup_count() -> u64 {
    SESSION_RUN_ID_LOOKUPS.with(std::cell::Cell::get)
}

fn session_run_id(
    store: &Store,
    agent: &AgentDefinition,
    agent_id: Option<&crate::ids::AgentSessionId>,
) -> Option<crate::RunId> {
    #[cfg(test)]
    SESSION_RUN_ID_LOOKUPS.with(|count| count.set(count.get() + 1));
    if let Some(run_id) = env_run_id() {
        return Some(run_id);
    }
    let agent_id = agent_id?;
    // SessionEnd has already removed the peer from the live snapshot.
    let peer = agent_state(store, agent, agent_id).or_else(|| {
        store
            .agent_with_context(
                &agent.spec().kind_id(),
                agent_id,
                crate::RuntimeScope::Audit,
            )
            .inspect_err(|error| warn!(%error, "lifecycle: failed to read peer identity"))
            .ok()
            .flatten()
    })?;
    let open = if peer.is_team_seat() {
        crate::harness::run::open_team_run(store.paths(), &peer)
    } else {
        crate::harness::run::open_peer_run(store.paths(), &peer)
    };
    match open {
        Ok(record) => record.map(|record| record.run_id),
        Err(error) => {
            warn!(%error, "lifecycle: failed to find peer or team run");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace_id =
            crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"));
        let paths =
            crate::disk::paths::StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime = crate::disk::paths::RuntimePaths::under(workspace_id, dir.path()).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        (dir, store)
    }

    #[test]
    fn native_child_session_end_keeps_root_context_cleanup_identity() {
        let (_dir, store) = test_store();
        let mut decoded = crate::agents::definition_by_kind("claude")
            .unwrap()
            .decode_hook(
                "SessionEnd",
                &serde_json::json!({
                    "session_id": "root-session",
                    "agent_id": "foreign-child"
                }),
                &std::collections::BTreeMap::new(),
            )
            .expect("session end decodes");
        assert!(decoded.ends_session());
        let observation = decoded
            .lifecycle()
            .expect("child session end has lifecycle identity");
        assert_eq!(observation.agent_id.as_deref(), Some("foreign-child"));
        assert_eq!(observation.parent_agent_id.as_deref(), Some("root-session"));
        assert_eq!(
            decoded
                .context_agent_id()
                .map(crate::ids::AgentSessionId::as_str),
            Some("root-session")
        );
        let event_name = decoded.event_name().to_owned();
        let agent_id = decoded.context_agent_id().unwrap().to_string();

        let mut context = crate::agents::AgentContext::new("claude", jiff::Timestamp::now());
        context.model_id = Some("claude-sonnet".to_owned());
        crate::store::agent_context::merge_observed(
            store.runtime_paths(),
            "claude",
            "root-session",
            context,
        )
        .expect("context sidecar writes");
        let signal = decoded.lifecycle().map(|obs| obs.signal.clone());
        manage_agent_context(AgentContextHook {
            workspace: &test_workspace(),
            store: &store,
            agent: crate::agents::definition_by_kind("claude").unwrap(),
            context: LifecycleEventContext {
                event_name: &event_name,
                decoded: &mut decoded,
                agent_id: &agent_id,
                parent_agent_id: None,
                parent_activity_id: None,
                model_hint: None,
                transcript_path: None,
                turn_ended: false,
                clears_retry: false,
                tool_run: crate::agent_activity::ToolRun::Reset,
                tool_used: false,
                ping_edge: false,
                signal: signal.as_ref(),
            },
        });
        assert!(
            crate::store::agent_context::read_one(store.runtime_paths(), "claude", "root-session")
                .is_none()
        );
    }

    fn transcript_entry(
        entry: crate::transcript::TranscriptKind,
        text: &str,
        seconds_after_now: i64,
    ) -> crate::transcript::TranscriptEntry {
        crate::transcript::TranscriptEntry::new(
            jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds_after_now),
            crate::ids::AgentKind::new_unchecked("claude"),
            crate::ids::AgentSessionId::from("sess-1"),
            entry,
            text.to_owned(),
        )
    }

    #[test]
    fn native_ask_log_detects_open_ask() {
        let (_dir, store) = test_store();
        let ask = transcript_entry(crate::transcript::TranscriptKind::Ask, "approve?", 0);
        crate::transcript::append(store.paths(), &ask).expect("append ask");

        assert!(has_open_native_ask(&store, "claude", "sess-1"));
    }

    #[test]
    fn native_ask_log_detects_answered_ask() {
        let (_dir, store) = test_store();
        let mut ask = transcript_entry(crate::transcript::TranscriptKind::Ask, "approve?", 0);
        ask.id = Some(crate::ids::AskId::parse("ask_0123456789abcdef").unwrap());
        let mut answer = transcript_entry(crate::transcript::TranscriptKind::Answer, "yes", 1);
        answer.id = ask.id.clone();
        crate::transcript::append(store.paths(), &ask).expect("append ask");
        crate::transcript::append(store.paths(), &answer).expect("append answer");

        assert!(!has_open_native_ask(&store, "claude", "sess-1"));
        assert_eq!(
            crate::transcript::latest_ask_id_at(
                store.paths(),
                &crate::ids::AgentKind::new_unchecked("claude"),
                &crate::ids::AgentSessionId::from("sess-1"),
                jiff::Timestamp::now(),
            )
            .expect("latest ask id")
            .as_ref()
            .map(crate::ids::AskId::as_str),
            Some("ask_0123456789abcdef")
        );
    }

    #[test]
    fn native_ask_log_treats_empty_log_as_closed() {
        let (_dir, store) = test_store();

        assert!(!has_open_native_ask(&store, "claude", "sess-1"));
    }

    fn workspace_id() -> crate::ids::WorkspaceId {
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/hooks-test"))
    }

    fn test_workspace() -> ResolvedWorkspace {
        ResolvedWorkspace {
            workspace_id: workspace_id(),
            project_root: std::path::PathBuf::from("/tmp/hooks-test"),
            cwd_project_root: None,
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: std::path::PathBuf::from("/tmp/hooks-test"),
            worktree_branch: None,
            session_name: "hooks-test".to_owned(),
            mux_hint: None,
        }
    }

    #[test]
    fn lifecycle_confirms_matching_message_body() {
        let (_dir, store) = test_store();
        let agent = test_agent();
        let command = crate::store::message::MessageRecord::new(
            workspace_id(),
            &agent,
            "/compact".to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
        .with_body(crate::store::message::MessageBody::Command);
        let prompt = crate::store::message::MessageRecord::new(
            workspace_id(),
            &agent,
            "real prompt".to_owned(),
            crate::store::message::DeliveryGate::Done,
        );
        store.queue_message(&command, "session").unwrap();
        store.queue_message(&prompt, "session").unwrap();
        store
            .record_sent_batch(std::slice::from_ref(&command), "session")
            .unwrap()
            .first()
            .expect("command sent");
        store
            .record_sent_batch(std::slice::from_ref(&prompt), "session")
            .unwrap()
            .first()
            .expect("prompt sent");

        let compact_observation = AgentLifecycleObservation::new(
            Some(agent.agent_id.clone()),
            LifecycleSignal::Compacting,
        );
        confirm_sent_message_for_lifecycle(
            &store,
            crate::agents::definition_by_kind("claude").unwrap(),
            &RecordedLifecycle {
                model_hint: None,
                observation: compact_observation,
                receipt: Default::default(),
            },
            &test_workspace(),
        );
        let messages = store.list_messages().unwrap();
        assert!(
            messages
                .iter()
                .all(|message| message.message_id != command.message_id),
            "delivered command self-cleans from the live queue"
        );
        assert_eq!(
            messages
                .iter()
                .find(|message| message.message_id == prompt.message_id)
                .unwrap()
                .status,
            crate::store::message::MessageStatus::Sent,
            "compaction cannot confirm the prompt behind it"
        );

        let mut real_observation = AgentLifecycleObservation::new(
            Some(agent.agent_id.clone()),
            LifecycleSignal::TurnStarted { turn_id: None },
        );
        real_observation.prompt = crate::agents::SanitizedPrompt::new(Some("real prompt"));
        confirm_sent_message_for_lifecycle(
            &store,
            crate::agents::definition_by_kind("claude").unwrap(),
            &RecordedLifecycle {
                model_hint: None,
                observation: real_observation,
                receipt: Default::default(),
            },
            &test_workspace(),
        );
        let messages = store.list_messages().unwrap();
        assert!(
            messages
                .iter()
                .all(|message| message.message_id != prompt.message_id),
            "delivered prompt self-cleans from the live queue"
        );
        assert!(
            store
                .read_events()
                .unwrap()
                .iter()
                .any(|event| event.method == "message.delivered"),
            "terminal delivery event is logged"
        );
    }

    #[test]
    fn turn_end_reconciles_resumed_claude_cost_upward() {
        let dir = tempfile::TempDir::new().unwrap();
        let transcript = dir.path().join("2026-06-02T10-00-00-000Z_sess-1.jsonl");
        let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
        let mut file = std::fs::File::create(&transcript).unwrap();
        writeln!(
            file,
            r#"{{"timestamp":"2026-06-02T10:00:00.000Z","costUSD":15.91,"requestId":"req-1","message":{{"id":"msg-1","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        )
        .unwrap();

        let observed_at = jiff::Timestamp::from_second(1_780_394_400).unwrap();
        let mut prior = crate::agents::context::record::AgentContextRecord::new(
            "claude",
            "sess-1",
            crate::agents::AgentContext::new("claude", observed_at),
        );
        prior.transcript_path = Some(transcript.to_string_lossy().into_owned());
        prior.context.cost = Some(crate::agents::AgentCost {
            total_cost_usd: Some(0.0),
            ..crate::agents::AgentCost::default()
        });

        let mut skipped = None;
        supplement_realtime_cost(
            crate::agents::definition_by_kind("claude").unwrap(),
            "sess-1",
            &pricing_cache_path,
            false,
            Some(&prior),
            &mut skipped,
        );
        assert!(skipped.is_none());

        let mut refresh = None;
        supplement_realtime_cost(
            crate::agents::definition_by_kind("claude").unwrap(),
            "sess-1",
            &pricing_cache_path,
            true,
            Some(&prior),
            &mut refresh,
        );

        let refresh = refresh.expect("turn end reconciles resumed cost");
        let cost = refresh
            .context
            .cost
            .as_set()
            .and_then(|cost| cost.total_cost_usd)
            .expect("supplemented total cost");
        assert!((cost - 15.91).abs() < 1e-9);
        assert_eq!(
            refresh.transcript_path.as_deref(),
            Some(transcript.to_string_lossy().as_ref())
        );
        assert!(refresh.transcript_stat.is_some());

        prior.context.cost = Some(crate::agents::AgentCost {
            total_cost_usd: Some(99.0),
            ..crate::agents::AgentCost::default()
        });
        let mut no_downgrade = None;
        supplement_realtime_cost(
            crate::agents::definition_by_kind("claude").unwrap(),
            "sess-1",
            &pricing_cache_path,
            true,
            Some(&prior),
            &mut no_downgrade,
        );
        assert!(no_downgrade.is_none());
    }

    #[test]
    fn opencode_wal_commit_refreshes_realtime_cost() {
        let dir = tempfile::TempDir::new().unwrap();
        let transcript = dir.path().join("opencode.db");
        let pricing_cache_path = dir.path().join("pricing.v1.sqlite");
        let connection = crate::testkit::opencode::OpenCodeDb::new(&transcript, true, false);
        let initial = r#"{"cost":1.25,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#;
        let updated = r#"{"cost":9.75,"model":{"id":"gpt","providerID":"openai"},"time":{"created":1750000000000},"tokens":{"input":10,"output":5}}"#;
        assert_eq!(initial.len(), updated.len());
        connection.message("msg", "sess-1", "assistant", 1_750_000_000_000, initial);

        let adapter = crate::agents::definition_by_kind("opencode").unwrap();
        let initial_stat = adapter.transcript_stat(&transcript).unwrap();
        assert!(initial_stat.companion.is_some());
        let main_before = crate::agents::TranscriptStat::from_path(&transcript).unwrap();
        let observed_at = jiff::Timestamp::from_second(1_750_000_000).unwrap();
        let mut prior = crate::agents::context::record::AgentContextRecord::new(
            "opencode",
            "sess-1",
            crate::agents::AgentContext::new("opencode", observed_at),
        );
        prior.transcript_path = Some(transcript.to_string_lossy().into_owned());
        prior.transcript_stat = Some(initial_stat);
        prior.context.cost = Some(crate::agents::AgentCost {
            total_cost_usd: Some(1.25),
            ..crate::agents::AgentCost::default()
        });

        let mut unchanged = None;
        supplement_realtime_cost(
            adapter,
            "sess-1",
            &pricing_cache_path,
            true,
            Some(&prior),
            &mut unchanged,
        );
        assert!(unchanged.is_none(), "an exact logical stat is a fast hit");

        connection.update_message("msg", 1_750_000_000_000, updated);
        let main_after = crate::agents::TranscriptStat::from_path(&transcript).unwrap();
        let updated_stat = adapter.transcript_stat(&transcript).unwrap();
        assert_eq!(main_after, main_before, "the commit stayed in the held WAL");
        assert_ne!(updated_stat.companion, initial_stat.companion);

        let mut refresh = None;
        supplement_realtime_cost(
            adapter,
            "sess-1",
            &pricing_cache_path,
            true,
            Some(&prior),
            &mut refresh,
        );

        let refresh = refresh.expect("the WAL change invalidates turn-end cost");
        assert_eq!(refresh.transcript_stat, Some(updated_stat));
        assert_eq!(
            refresh
                .context
                .cost
                .into_set()
                .and_then(|cost| cost.total_cost_usd),
            Some(9.75)
        );
    }

    #[test]
    fn a_provider_rest_report_is_a_workflow_edge() {
        let adapter = crate::agents::definition_by_kind("antigravity").unwrap();
        let complete = adapter
            .decode_hook(
                crate::agents::PROVIDER_REST_EVENT,
                &serde_json::json!({"conversation_id": "sess-1", "agent_state": "idle"}),
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        let foreground = adapter
            .decode_hook(
                crate::agents::PROVIDER_REST_EVENT,
                &serde_json::json!({
                    "conversation_id": "sess-1",
                    "agent_state": "idle",
                    "subagents": [{"name": "self", "status": "running"}],
                }),
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        let ignored = adapter
            .decode_hook(
                "SessionStart",
                &serde_json::json!({"conversationId": "sess-1"}),
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
        assert!(is_workflow_edge(&complete));
        assert!(is_workflow_edge(&foreground));
        assert!(!is_workflow_edge(&ignored));
    }

    #[test]
    fn lifecycle_frame_reuses_session_run_lookup_for_same_agent_id() {
        let (_dir, store) = test_store();
        let workspace = test_workspace();
        let agent = crate::agents::definition_by_kind("claude").unwrap();
        let payload = serde_json::json!({
            "session_id": "sess-1",
            "prompt": "inspect the repository"
        });
        let mut decoded = agent
            .decode_hook("UserPromptSubmit", &payload, &Default::default())
            .unwrap();
        let before = session_run_id_lookup_count();
        handle_lifecycle_frame(
            &workspace,
            &workspace.project_root,
            &store,
            agent,
            &mut decoded,
            &payload,
            &Default::default(),
            crate::agents::HookIngressOwner::agent(Some(std::process::id())),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(
            session_run_id_lookup_count() - before,
            1,
            "same-agent-id lifecycle frame must look up session_run_id once"
        );
    }

    #[test]
    fn frame_session_run_lookup_reuses_same_id_and_queries_different_id() {
        let mut cache = FrameSessionRunLookup::default();
        let a = crate::ids::AgentSessionId::from("sess-a");
        let b = crate::ids::AgentSessionId::from("sess-b");
        let run_a = crate::RunId::new();
        let run_b = crate::RunId::new();
        let calls = std::cell::Cell::new(0);
        let query = |cache: &mut FrameSessionRunLookup,
                     id: Option<&crate::ids::AgentSessionId>,
                     next: Option<crate::RunId>| {
            cache.resolve_with(id, |_| {
                calls.set(calls.get() + 1);
                next
            })
        };

        assert_eq!(query(&mut cache, Some(&a), None), None);
        assert_eq!(query(&mut cache, Some(&a), Some(run_a.clone())), None);
        assert_eq!(calls.get(), 1);

        cache.forget();
        assert_eq!(
            query(&mut cache, Some(&a), Some(run_a.clone())),
            Some(run_a.clone())
        );
        assert_eq!(calls.get(), 2);

        assert_eq!(
            query(&mut cache, Some(&b), Some(run_b.clone())),
            Some(run_b.clone())
        );
        assert_eq!(query(&mut cache, Some(&b), None), Some(run_b));
        assert_eq!(calls.get(), 3);

        assert_eq!(query(&mut cache, None, None), None);
        assert_eq!(query(&mut cache, None, Some(run_a)), None);
        assert_eq!(calls.get(), 4);
    }

    fn test_agent() -> AgentState {
        let now = jiff::Timestamp::now();
        crate::testkit::agent_state("claude", "sess-1", now)
    }
}
