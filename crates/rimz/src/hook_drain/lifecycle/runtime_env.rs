//! Stage-notice Environment context attached in the hook drainer for a launch stamped with the
//! runtime switch.
//!
//! First-prompt Environment context is built directly by the hook frontend (`cli/hooks.rs`) so it
//! never races the drainer's reply wait. The drainer attaches here only when a prompt carries a
//! delivered stage notice, without touching the first-prompt claim marker. Both paths sample git
//! state at the resolved worktree root and the team memory listing at
//! `scratch::nearest_team_checkout` from the hook frame's working directory.

use super::*;
use crate::harness::runtime_env::sample;
use crate::store::message::{HarnessNotice, MessageSender, PromptSection};

/// Attach the sampled Environment block to a root agent's stage-notice prompt-submit reply.
/// Enrichment: every miss leaves the reply as it was.
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_runtime_env(
    workspace: &ResolvedWorkspace,
    hook_cwd: &Path,
    store: &Store,
    agent: &AgentDefinition,
    decoded: &mut HookOutput,
    recorded: &RecordedLifecycle,
    sections: &[PromptSection<'_>],
    ingress_owner: crate::agents::HookIngressOwner,
) {
    let observation = &recorded.observation;
    if !carries_stage_notice(sections)
        || !matches!(observation.signal, LifecycleSignal::TurnStarted { .. })
        || observation.parent_agent_id.is_some()
        || ingress_owner.kind == crate::pane::RuntimeOwnerKind::Daemon
    {
        return;
    }
    let Some(session) = observation.agent_id.as_ref() else {
        return;
    };
    let switch = agent_identity_env(
        observation.agent_pid,
        crate::harness::launch::ENV_RUNTIME_ENV,
        validate_non_empty_identity_env,
    );
    if switch.as_deref() != Some("1") {
        return;
    }
    let seat = agent_state(store, agent, session).filter(crate::agents::AgentState::is_team_seat);
    let team = seat.as_ref().and_then(|state| state.team.as_deref());
    let role = seat.as_ref().and_then(|state| state.role.as_deref());
    let profiles: Vec<Option<String>> = match seat.as_ref() {
        Some(seat) => store
            .audit_rows()
            .ok()
            .map(|rows| {
                rows.iter()
                    .filter(|peer| {
                        peer.ended_at.is_none() && peer.team_instance() == seat.team_instance()
                    })
                    .map(|peer| peer.profile.clone())
                    .collect()
            })
            .filter(|profiles: &Vec<Option<String>>| !profiles.is_empty())
            .unwrap_or_else(|| vec![seat.profile.clone()]),
        None => Vec::new(),
    };
    if let Some(block) = sample(
        workspace,
        hook_cwd,
        team,
        role,
        profiles.iter().map(Option::as_deref),
    ) {
        agent.attach_prompt_context(decoded, &block);
    }
}

fn carries_stage_notice(sections: &[PromptSection<'_>]) -> bool {
    sections.iter().any(|section| {
        section.record.is_some_and(|record| {
            matches!(
                record.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::Stage
                }
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::message::MessageRecord;
    use crate::transcript::SectionOrigin;

    #[test]
    fn only_a_delivered_stage_notice_counts() {
        let state =
            crate::agents::AgentState::stub("claude", "sess", crate::agents::AgentStatus::Idle);
        let record = |sender| {
            MessageRecord::new(
                crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/p")),
                &state,
                "The team moved to Review.".to_owned(),
                crate::store::message::DeliveryGate::Done,
            )
            .with_sender(sender)
        };
        let stage = record(MessageSender::Harness {
            notice: HarnessNotice::Stage,
        });
        let system = record(MessageSender::System);
        let section = |record| PromptSection {
            text: "text".to_owned(),
            origin: SectionOrigin::Human,
            record,
        };
        assert!(!carries_stage_notice(&[
            section(None),
            section(Some(&system))
        ]));
        assert!(carries_stage_notice(&[
            section(None),
            section(Some(&stage))
        ]));
    }
}
