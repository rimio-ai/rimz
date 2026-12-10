//! Transcript recording for lifecycle hooks.

use super::*;

use crate::agents::peel_rimz_blocks;
use crate::agents::spending::session_effort::{self, SessionEffortEvent, SessionEffortRecord};
use crate::store::run::RunPromptOrigin;
use std::borrow::Cow;

#[cfg(test)]
mod tests;

/// Whether submitted `text` is `run`'s own prompt, RimZ blocks aside.
pub(super) fn is_run_prompt(run: &crate::store::run::RunRecord, text: &str) -> bool {
    peel_rimz_blocks(&run.prompt).trim() == peel_rimz_blocks(text).trim()
}

pub(super) fn record_native_answer(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &HookOutput,
    recorded: Option<&RecordedLifecycle>,
) {
    let Some(answers) = decoded.native_answers() else {
        return;
    };
    let answer = crate::transcript::answers_text(answers);
    if answers.is_empty() || answer.is_empty() {
        return;
    }
    let Some(agent_id) = decoded.event_agent_id() else {
        return;
    };

    let open_ask = latest_open_native_ask(store, agent.spec().kind, agent_id.as_str());
    let state = agent_state(store, agent, agent_id);
    // Prefer the cleared ask id from the lifecycle receipt (which covers
    // native permission asks that wrote no `TranscriptKind::Ask` entry),
    // then any still-open native ask on the row, then the newest transcript
    // `Ask` entry (`rimz answer` can close it before Claude's PostToolUse
    // arrives, so keeping the id lets idempotent append suppress duplicates).
    let ask_id = recorded
        .and_then(|recorded| recorded.receipt.cleared_ask_id.clone())
        .or_else(|| {
            state
                .as_ref()
                .and_then(|state| state.open_ask.as_ref())
                .map(|ask| ask.id.clone())
        })
        .or_else(|| latest_native_ask_id(store, agent.spec().kind, agent_id.as_str()));
    if crate::hook_drain::is_replay() && ask_id.is_none() {
        return;
    }
    let awaiting = recorded.is_some_and(|recorded| recorded.receipt.waiting_cleared)
        || state
            .as_ref()
            .is_some_and(|state| state.is_awaiting_input())
        || open_ask.is_some();
    if !awaiting {
        return;
    }

    let worktree_path = decoded
        .worktree_path()
        .filter(|path| !path.is_empty())
        .map(Cow::Borrowed)
        .unwrap_or_else(|| Cow::Owned(workspace.worktree_root.display().to_string()));
    let channel = entry_lane_name(
        workspace,
        state.as_ref(),
        recorded
            .and_then(|recorded| recorded.observation.launch.checkout.as_deref())
            .or_else(|| state.as_ref().and_then(|state| state.checkout.as_deref()))
            .or(Some(worktree_path.as_ref())),
    );
    let mut entry = crate::transcript::TranscriptEntry::new(
        jiff::Timestamp::now(),
        agent.spec().kind_id(),
        agent_id.clone(),
        crate::transcript::TranscriptKind::Answer,
        answer,
    );
    entry.channel = channel;
    let from = if ask_id
        .as_ref()
        .is_some_and(|id| crate::store::auto_approve::is_sent(store.paths(), id))
    {
        crate::transcript::HARNESS_FROM
    } else {
        crate::transcript::HUMAN_FROM
    };
    entry.from = Some(from.to_owned());
    entry.answers = answers.to_vec();
    entry.id = ask_id;
    stamp_parent(&mut entry, state.as_ref());
    if let Err(err) = crate::transcript::append_answer_if_missing(store.paths(), &entry) {
        warn!(
            agent = agent.spec().kind,
            event = %decoded.event_name(),
            agent_id = %agent_id,
            error = %err,
            "lifecycle: failed to record native ask answer",
        );
    }
}

#[cfg(test)]
pub(super) fn has_open_native_ask(store: &Store, kind: &str, agent_id: &str) -> bool {
    latest_open_native_ask(store, kind, agent_id).is_some()
}

fn latest_open_native_ask(
    store: &Store,
    kind: &str,
    agent_id: &str,
) -> Option<crate::transcript::TranscriptEntry> {
    let kind = crate::ids::AgentKind::new_unchecked(kind);
    let agent_id = crate::ids::AgentSessionId::from(agent_id);
    crate::transcript::latest_open_ask(store.paths(), &kind, &agent_id)
        .ok()
        .flatten()
}

pub(super) fn latest_native_ask_id(
    store: &Store,
    kind: &str,
    agent_id: &str,
) -> Option<crate::ids::AskId> {
    crate::transcript::read_since(store.paths(), crate::transcript::recent_floor())
        .ok()?
        .entries
        .into_iter()
        .rev()
        .find(|entry| {
            entry.entry == crate::transcript::TranscriptKind::Ask
                && entry.kind == kind
                && entry.agent_id == agent_id
        })
        .and_then(|entry| entry.id)
}

pub(super) struct ConversationInput<'a> {
    pub(super) assistant_message: Option<&'a str>,
    pub(super) questions: &'a [crate::transcript::AskQuestion],
    pub(super) sections: &'a [crate::store::message::PromptSection<'a>],
    pub(super) run_id: Option<&'a crate::RunId>,
    pub(super) mid_turn: bool,
}

pub(super) fn record_conversation(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    recorded: &RecordedLifecycle,
    input: ConversationInput<'_>,
) -> crate::transcript::Result<()> {
    let ConversationInput {
        assistant_message,
        questions,
        sections,
        run_id,
        mid_turn,
    } = input;
    let observation = &recorded.observation;
    if observation.parent_agent_id.is_some() && observation.ask_queue.is_none() {
        return Ok(());
    }
    let Some(agent_id) = observation.agent_id.clone() else {
        return Ok(());
    };
    let kind = agent.spec().kind_id();
    let snapshot = store.snapshot_with_context(|_, _| false).ok();
    let state = snapshot
        .as_ref()
        .and_then(|snapshot| find_agent(&snapshot.agents, &kind, &agent_id));
    let senders = sections
        .iter()
        .filter_map(|section| match &section.record?.sender {
            crate::store::message::MessageSender::Agent {
                kind,
                agent_id: Some(id),
                ..
            } => Some((kind, id)),
            _ => None,
        });
    let launcher = if run_id.is_some()
        && sections.iter().any(|section| {
            section.origin == crate::transcript::SectionOrigin::Human && section.record.is_none()
        }) {
        state.and_then(crate::agents::AgentState::launcher)
    } else {
        None
    };
    let sender_rows = snapshot
        .as_ref()
        .map(|snapshot| {
            store.rows_with_live_context(crate::address::launch_rows(
                snapshot.agents.iter(),
                senders.chain(launcher),
            ))
        })
        .unwrap_or_default();
    let channel = entry_lane_name(
        workspace,
        state,
        observation
            .launch
            .checkout
            .as_deref()
            .or_else(|| state.and_then(|state| state.checkout.as_deref()))
            .or(observation.worktree_path.as_deref()),
    );
    let entry_base = |entry, text: String| {
        let mut entry = crate::transcript::TranscriptEntry::new(
            jiff::Timestamp::now(),
            kind.clone(),
            agent_id.clone(),
            entry,
            text,
        );
        entry.channel = channel.clone();
        entry.name = observation.agent_name.clone();
        entry.profile = observation.launch.profile.clone();
        entry.role = observation.launch.role.clone();
        stamp_parent(&mut entry, state);
        entry.ingress = store.hook_ingress_id().cloned();
        entry
    };

    let message = assistant_message.unwrap_or_default().trim();
    if let Some(edit) = &observation.ask_queue {
        for question in edit
            .queued
            .iter()
            .filter(|_| !crate::hook_drain::is_replay())
        {
            let mut entry = entry_base(crate::transcript::TranscriptKind::Ask, String::new());
            entry.id = question.ask_id.clone();
            entry.questions = vec![question.question.clone()];
            crate::transcript::append(store.paths(), &entry)?;
        }
        for answer in &edit.answered {
            let Some(id) = &answer.ask_id else { continue };
            let mut entry = entry_base(
                crate::transcript::TranscriptKind::Answer,
                answer.answer.clone(),
            );
            entry.id = Some(id.clone());
            let from = if crate::store::auto_approve::is_sent(store.paths(), id) {
                crate::transcript::HARNESS_FROM
            } else {
                crate::transcript::HUMAN_FROM
            };
            entry.from = Some(from.to_owned());
            entry.answers = vec![crate::transcript::AskAnswer {
                question: None,
                chosen: vec![answer.answer.clone()],
                note: None,
            }];
            crate::transcript::append_answer_if_missing(store.paths(), &entry)?;
        }
    }
    if observation.parent_agent_id.is_some() {
        return Ok(());
    }
    let mut existing = if crate::hook_drain::frame_attempt()
        != crate::hook_drain::FrameAttempt::First
    {
        crate::transcript::read_since(store.paths(), crate::hook_drain::frame_timestamp())?.entries
    } else {
        Vec::new()
    };
    existing.retain(|entry| {
        if entry.ingress.as_ref() != store.hook_ingress_id() {
            return false;
        }
        let Some(edit) = observation.ask_queue.as_ref() else {
            return true;
        };
        let Some(id) = entry.id.as_ref() else {
            return true;
        };
        let queue_entry = match entry.entry {
            crate::transcript::TranscriptKind::Ask => edit
                .queued
                .iter()
                .any(|question| question.ask_id.as_ref() == Some(id)),
            crate::transcript::TranscriptKind::Answer => edit
                .answered
                .iter()
                .any(|answer| answer.ask_id.as_ref() == Some(id)),
            _ => false,
        };
        !queue_entry
    });
    let mut recorded_counts = std::collections::HashMap::new();
    for entry in &existing {
        *recorded_counts.entry(entry.entry).or_insert(0usize) += 1;
    }
    let mut already_recorded = |entry: &crate::transcript::TranscriptEntry| {
        let Some(count) = recorded_counts.get_mut(&entry.entry) else {
            return false;
        };
        if *count == 0 {
            return false;
        }
        *count -= 1;
        true
    };
    let mut entry = match &observation.signal {
        LifecycleSignal::TurnStarted { .. }
        | LifecycleSignal::CompactionEnded { failed: false, .. }
            if matches!(observation.signal, LifecycleSignal::TurnStarted { .. })
                || !sections.is_empty() =>
        {
            let mut entries = Vec::new();
            let mut matched_ids = Vec::new();
            let mut has_non_harness = false;
            let mut open_ask_id = (recorded.receipt.waiting_cleared && !sections.is_empty())
                .then(|| latest_open_native_ask(store, agent.spec().kind, agent_id.as_str()))
                .flatten()
                .and_then(|ask| ask.id)
                .or_else(|| {
                    existing
                        .iter()
                        .find(|entry| {
                            entry.entry == crate::transcript::TranscriptKind::Answer
                                && entry.ingress.as_ref() == store.hook_ingress_id()
                        })
                        .and_then(|entry| entry.id.clone())
                });
            // One read per turn, and none when no section needs it.
            let mut run = None;
            for section in sections {
                use crate::transcript::SectionOrigin;
                let mut origin = Cow::Borrowed(&section.origin);
                let mut sender = match section.record.map(|message| &message.sender) {
                    Some(crate::store::message::MessageSender::Agent {
                        kind,
                        agent_id: Some(id),
                        ..
                    }) => crate::address::launch_row(
                        sender_rows.iter().map(|row| row.as_ref()),
                        kind,
                        id,
                    ),
                    _ => None,
                };
                if section.origin == SectionOrigin::Human
                    && section.record.is_none()
                    && let Some(run) = run
                        .get_or_insert_with(|| {
                            run_id.and_then(|id| crate::harness::run::load(store.paths(), id).ok())
                        })
                        .as_ref()
                    && is_run_prompt(run, &section.text)
                {
                    origin = Cow::Owned(match run.prompt_origin() {
                        RunPromptOrigin::Parent => {
                            sender = state.and_then(|state| {
                                let (kind, id) = state.launcher()?;
                                crate::address::launch_row(
                                    sender_rows.iter().map(|row| row.as_ref()),
                                    kind,
                                    id,
                                )
                            });
                            let parent = state.and_then(|state| {
                                launched_parent_handle(
                                    snapshot.as_ref()?,
                                    state,
                                    channel.as_ref(),
                                    sender,
                                )
                            });
                            parent.map_or(SectionOrigin::Harness, SectionOrigin::Agent)
                        }
                        RunPromptOrigin::Harness => SectionOrigin::Harness,
                        RunPromptOrigin::Human => SectionOrigin::Human,
                    });
                }
                let (kind, from) = origin.entry_kind_and_from();
                let mut entry = entry_base(kind, section.text.clone());
                entry.from = from;
                let non_harness = !entry.is_harness();
                has_non_harness |= non_harness;
                if let Some(message) = section.record {
                    entry.message_id = Some(message.message_id.clone());
                    entry.enqueued_at = Some(message.enqueued_at);
                    entry.reply_to = message.in_reply_to.clone();
                    if !mid_turn || non_harness {
                        matched_ids.push(message.message_id.clone());
                    }
                }
                // Only direct human input answers an open ask. The entry's
                // origin is what says so, after the run record has had its
                // say: an attributed queue record arrived through RimZ's
                // separate delivery path, and a harness-authored launch
                // prompt would otherwise become the user's answer.
                let fallback_prompt = if *origin == SectionOrigin::Human
                    && section.record.is_none()
                    && let Some(ask_id) = open_ask_id
                        .take()
                        .filter(|id| !crate::store::auto_approve::is_sent(store.paths(), id))
                {
                    let fallback = entry.clone();
                    entry.entry = crate::transcript::TranscriptKind::Answer;
                    entry.id = Some(ask_id);
                    entry.from = Some(crate::transcript::HUMAN_FROM.to_owned());
                    entry.answers = vec![crate::transcript::AskAnswer {
                        question: None,
                        chosen: vec![entry.text.clone()],
                        note: None,
                    }];
                    Some(fallback)
                } else {
                    None
                };
                entries.push((entry, fallback_prompt, sender));
            }
            if !mid_turn || has_non_harness {
                replace_turn_opened_by(store, agent, &agent_id, matched_ids);
            }
            for (entry, fallback_prompt, sender) in entries {
                if already_recorded(&entry) {
                    continue;
                }
                let entry = append_turn_entry(store.paths(), &entry, fallback_prompt.as_ref())?;
                let event = match entry.entry {
                    crate::transcript::TranscriptKind::Prompt
                        if entry.origin() == crate::transcript::EntryOrigin::Human =>
                    {
                        SessionEffortEvent::FromUser
                    }
                    crate::transcript::TranscriptKind::Message => SessionEffortEvent::FromAgent {
                        sender_kind: sender.map(|sender| sender.kind.clone()),
                        sender_session: sender.map(|sender| sender.agent_id.clone()),
                    },
                    _ => continue,
                };
                if let Err(error) = session_effort::record(
                    store.runtime_paths(),
                    &SessionEffortRecord {
                        kind: entry.kind.clone(),
                        session: entry.agent_id.clone(),
                        at: entry.at,
                        event,
                    },
                ) {
                    warn!(
                        agent = agent.spec().kind,
                        %error,
                        "lifecycle: failed to append session effort"
                    );
                }
            }
            return Ok(());
        }
        LifecycleSignal::TurnEnded { .. } if !message.is_empty() => entry_base(
            crate::transcript::TranscriptKind::Assistant,
            message.to_owned(),
        ),
        LifecycleSignal::AwaitingInput { ask_id, .. } if !questions.is_empty() => {
            let mut entry = entry_base(crate::transcript::TranscriptKind::Ask, message.to_owned());
            entry.id = ask_id.clone();
            entry.questions = questions.to_vec();
            entry
        }
        _ => return Ok(()),
    };
    if already_recorded(&entry) {
        return Ok(());
    }
    entry.reply_to = turn_opened_by(store, agent, &agent_id);
    crate::transcript::append(store.paths(), &entry)?;
    Ok(())
}

fn launched_parent_handle(
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    child: &crate::agents::AgentState,
    child_channel: Option<&crate::ids::LaneName>,
    parent: Option<&crate::agents::AgentState>,
) -> Option<String> {
    let (kind, _) = child.launcher()?;
    let sender = match parent {
        Some(parent) => crate::store::message::MessageSender::Agent {
            agent_id: None,
            kind: parent.kind.clone(),
            name: parent.name.clone(),
            profile: parent.profile.clone(),
            role: parent.role.clone(),
            channel: parent.lane_name(),
        },
        None => crate::store::message::MessageSender::Agent {
            agent_id: None,
            kind: kind.clone(),
            name: None,
            profile: None,
            role: None,
            channel: None,
        },
    };
    let peers = crate::address::addressable_agents(snapshot);
    crate::address::agent_sender_handle(&sender, &peers, child_channel)
}

fn append_turn_entry<'a>(
    paths: &crate::StatePaths,
    entry: &'a crate::transcript::TranscriptEntry,
    fallback_prompt: Option<&'a crate::transcript::TranscriptEntry>,
) -> crate::transcript::Result<&'a crate::transcript::TranscriptEntry> {
    let Some(fallback_prompt) = fallback_prompt else {
        crate::transcript::append(paths, entry)?;
        return Ok(entry);
    };
    if crate::transcript::append_answer_if_missing(paths, entry)? {
        return Ok(entry);
    }
    crate::transcript::append(paths, fallback_prompt)?;
    Ok(fallback_prompt)
}

fn replace_turn_opened_by(
    store: &Store,
    agent: &AgentDefinition,
    agent_id: &crate::ids::AgentSessionId,
    message_ids: Vec<crate::ids::MessageId>,
) {
    if let Err(err) = crate::store::agent_context::merge_turn_opened_by(
        store.runtime_paths(),
        agent.spec().kind,
        agent_id.as_str(),
        message_ids,
    ) {
        warn!(
            agent = agent.spec().kind,
            agent_id = %agent_id,
            error = %err,
            "lifecycle: failed to record turn message causality",
        );
    }
}

fn turn_opened_by(
    store: &Store,
    agent: &AgentDefinition,
    agent_id: &crate::ids::AgentSessionId,
) -> Vec<crate::ids::MessageId> {
    crate::store::agent_context::read_one(
        store.runtime_paths(),
        agent.spec().kind,
        agent_id.as_str(),
    )
    .map(|record| record.context.turn_opened_by)
    .unwrap_or_default()
}

pub(super) fn merge_turn_error_marker_and_transcript(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    context_agent_id: &str,
    marker: &crate::agents::AgentTurnError,
) -> bool {
    let updated =
        merge_turn_error_marker(store, agent, event_name, context_agent_id, marker.clone());
    if updated {
        record_turn_error_entry(
            workspace,
            store,
            agent,
            event_name,
            context_agent_id,
            marker,
        );
    }
    updated
}

pub(super) fn record_turn_error_entry(
    workspace: &ResolvedWorkspace,
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    context_agent_id: &str,
    marker: &crate::agents::AgentTurnError,
) {
    if crate::hook_drain::is_replay() {
        return;
    }
    let mut entry = crate::transcript::TranscriptEntry::new(
        marker.at,
        agent.spec().kind_id(),
        crate::ids::AgentSessionId::from(context_agent_id),
        crate::transcript::TranscriptKind::Error,
        marker
            .label
            .clone()
            .unwrap_or_else(|| "provider API error".to_owned()),
    );
    let state = agent_state(store, agent, &entry.agent_id);
    entry.channel = entry_lane_name(workspace, state.as_ref(), None);
    stamp_parent(&mut entry, state.as_ref());
    if let Err(err) = crate::transcript::append(store.paths(), &entry) {
        warn!(
            agent = agent.spec().kind,
            event = %event_name,
            session = %context_agent_id,
            error = %err,
            "lifecycle: failed to record turn-error transcript entry",
        );
    }
}

/// The lane name a hook transcript entry carries: the row's lane, none for a
/// row stored without one, and the checkout's own lane when there is no row.
pub(super) fn entry_lane_name(
    workspace: &ResolvedWorkspace,
    state: Option<&crate::agents::AgentState>,
    checkout: Option<&str>,
) -> Option<crate::ids::LaneName> {
    if let Some(state) = state {
        return state.lane_name();
    }
    let dir = checkout.map_or(workspace.worktree_root.as_path(), std::path::Path::new);
    Some(crate::worktree::own_lane(&workspace.project_root, dir).routing_name())
}

pub(super) fn agent_state(
    store: &Store,
    agent: &AgentDefinition,
    agent_id: &crate::ids::AgentSessionId,
) -> Option<crate::agents::AgentState> {
    store
        .agent_with_context(
            &agent.spec().kind_id(),
            agent_id,
            crate::RuntimeScope::Runtime,
        )
        .ok()
        .flatten()
}

fn stamp_parent(
    entry: &mut crate::transcript::TranscriptEntry,
    state: Option<&crate::agents::AgentState>,
) {
    let Some(state) = state.filter(|state| state.is_launched_child()) else {
        return;
    };
    entry.parent_agent_id.clone_from(&state.parent_agent_id);
    entry.parent_agent_kind.clone_from(&state.parent_agent_kind);
}

pub(super) fn merge_turn_error_marker(
    store: &Store,
    agent: &AgentDefinition,
    event_name: &str,
    context_agent_id: &str,
    marker: crate::agents::AgentTurnError,
) -> bool {
    let kind = agent.spec().kind;
    let class = marker.class;
    let label = marker.label.clone();
    match crate::store::agent_context::merge_turn_error(
        store.runtime_paths(),
        kind,
        context_agent_id,
        marker,
    ) {
        Ok(updated) => {
            if updated {
                // The agent's turn ended on a provider condition (rate limit,
                // overload, or other API failure) — observed, not a RimZ fault.
                // Warn once per transition; the Sentry reporting layer lifts it to a
                // warning event keyed by `class`.
                warn!(
                    target: "rimz::agent::turn_error",
                    agent = kind,
                    session = %context_agent_id,
                    tags.operation = "agent.turn_error",
                    class = ?class,
                    label = label.as_deref().unwrap_or_default(),
                    "agent turn ended on a provider error",
                );
            }
            updated
        }
        Err(err) => {
            warn!(
                agent = kind,
                session = %context_agent_id,
                event = %event_name,
                tags.operation = "agent.turn_error_merge",
                error = &err as &dyn std::error::Error,
                "lifecycle: failed to merge turn-error marker",
            );
            false
        }
    }
}
