//! Recipient-miss recovery for direct messages: attempt parent child resume on the three
//! recoverable target misses, retry dispatch once when the child is already bound, and record
//! the unresolved-message bounce when recovery still lands on a recoverable miss or refuses.

use super::Interaction;
use super::child_resume::{ResumeChildOutcome, resume_child};
use crate::address::TargetErr;
use crate::ids::LaneName;
use crate::message::dispatch::{DispatchErr, DispatchRequest, DispatchResult};
use crate::store::Store;
use crate::store::writer::UnresolvedMessage;
use crate::workspace::ResolvedWorkspace;

/// Outcome of recovering from a `DispatchErr::Recipient` miss.
pub enum RecoveryOutcome {
    /// Child resume, or the one retry after `AlreadyBound`, delivered or parked the message.
    Dispatched(Box<DispatchResult>),
    /// The miss (initial or after an `AlreadyBound` retry) is outside the three recoverable
    /// recipient-miss variants, so no resume or bounce ran.
    NotRecoverable(TargetErr),
    /// A recoverable miss bounced and was recorded as an unresolved message. `resume_error` is
    /// set when resuming the caller's ended child failed before queuing.
    Bounced {
        err: TargetErr,
        resume_error: Option<String>,
    },
    /// Resuming the caller's ended child was refused on an active provider limit; the bounce was
    /// recorded with this reason.
    LimitRefused(String),
    /// Dispatch failed during child resume or the `AlreadyBound` retry with a non-recipient
    /// error; no bounce was recorded.
    DispatchFailed(Box<DispatchErr>),
    /// Opening the resumed child's pane failed after its follow-up was queued and errored; no
    /// bounce was recorded.
    DeliveryFailed(anyhow::Error),
}

fn is_recoverable_miss(err: &TargetErr) -> bool {
    matches!(
        err,
        TargetErr::NoMatch { .. }
            | TargetErr::NoMatchInChannel { .. }
            | TargetErr::PaneUnbound { .. }
    )
}

/// Recover from a recipient miss returned by [`crate::message::dispatch::dispatch`].
///
/// Only `TargetErr::NoMatch`, `TargetErr::NoMatchInChannel`, and `TargetErr::PaneUnbound` enter
/// child resume and unresolved-message bounce recording; every other recipient error returns
/// [`RecoveryOutcome::NotRecoverable`] untouched, both on entry and after an `AlreadyBound`
/// retry. Bounce events record the request's resolved `target` and `text.len()`.
pub fn recover_recipient_miss(
    workspace: &ResolvedWorkspace,
    store: &Store,
    err: TargetErr,
    mut build_request: impl FnMut() -> DispatchRequest,
    interaction: &mut impl Interaction,
) -> crate::store::Result<RecoveryOutcome> {
    if !is_recoverable_miss(&err) {
        return Ok(RecoveryOutcome::NotRecoverable(err));
    }
    let request = build_request();
    let target = request.target.clone();
    let scope = request.target_scope.clone();
    let address_context = request.current_channel.clone();
    let sender = request.sender.clone();
    let text_len = request.text.len();
    let record_bounce = |reason: &str| {
        // A caller with no current channel is at trunk, so its bounce is trunk's.
        let trunk = LaneName::trunk();
        store.record_unresolved_message(UnresolvedMessage {
            workspace_id: workspace.workspace_id.clone(),
            session_name: &workspace.session_name,
            address: &target,
            channel: address_context.channel.as_ref().or(Some(&trunk)),
            sender: &sender,
            text_len,
            reason,
        })
    };
    match resume_child(
        workspace,
        store,
        &target,
        scope.as_deref(),
        &address_context,
        request,
        interaction,
    ) {
        Ok(ResumeChildOutcome::Dispatched(result)) => {
            Ok(RecoveryOutcome::Dispatched(Box::new(result)))
        }
        Ok(ResumeChildOutcome::AlreadyBound) => {
            match crate::message::dispatch::dispatch(workspace, store, build_request()) {
                Ok(result) => Ok(RecoveryOutcome::Dispatched(Box::new(result))),
                Err(DispatchErr::Recipient(retry_err)) if is_recoverable_miss(&retry_err) => {
                    record_bounce("receiver not found")?;
                    Ok(RecoveryOutcome::Bounced {
                        err: retry_err,
                        resume_error: None,
                    })
                }
                Err(DispatchErr::Recipient(retry_err)) => {
                    Ok(RecoveryOutcome::NotRecoverable(retry_err))
                }
                Err(err) => Ok(RecoveryOutcome::DispatchFailed(Box::new(err))),
            }
        }
        Ok(ResumeChildOutcome::DispatchFailed(error)) => {
            Ok(RecoveryOutcome::DispatchFailed(Box::new(error)))
        }
        Ok(ResumeChildOutcome::DeliveryFailed(error)) => Ok(RecoveryOutcome::DeliveryFailed(error)),
        Ok(ResumeChildOutcome::LimitRefusal(reason)) => {
            record_bounce(&reason)?;
            Ok(RecoveryOutcome::LimitRefused(reason))
        }
        Ok(ResumeChildOutcome::NotApplicable) => {
            record_bounce("receiver not found")?;
            Ok(RecoveryOutcome::Bounced {
                err,
                resume_error: None,
            })
        }
        Err(resume_err) => {
            let reason = format!("{resume_err:#}");
            record_bounce(&reason)?;
            Ok(RecoveryOutcome::Bounced {
                err,
                resume_error: Some(reason),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::{AddressContext, ChannelOrigin};
    use crate::ids::{MuxName, PaneId};
    use crate::launcher::Unattended;
    use crate::message::dispatch::DispatchMode;
    use crate::store::message::{DeliveryGate, MessageSender, Premise};

    fn test_room() -> (tempfile::TempDir, ResolvedWorkspace, Store) {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
        let store = Store::open(
            crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
            crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        )
        .unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id,
            project_root: dir.path().into(),
            cwd_project_root: None,
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: dir.path().into(),
            worktree_branch: None,
            session_name: "room".into(),
            mux_hint: None,
        };
        (dir, workspace, store)
    }

    fn test_request(target: &str, text: &str, channel: Option<LaneName>) -> DispatchRequest {
        DispatchRequest {
            target: target.to_owned(),
            text: text.to_owned(),
            target_scope: None,
            current_channel: AddressContext {
                channel,
                origin: ChannelOrigin::Stamped,
            },
            caller: None,
            sender: MessageSender::Human,
            automated: false,
            allow_fanout: false,
            mux: None,
            force: false,
            auto_compact: None,
            mode: DispatchMode::Boundary {
                gate: DeliveryGate::Done,
                not_before: None,
                after: Vec::new(),
                when: Vec::new(),
            },
            resuming_recipient: None,
            reply_wanted: false,
            premises: Premise::NONE,
            about_run: None,
            selected: Vec::new(),
        }
    }

    #[test]
    fn non_recoverable_recipient_errors_skip_resume_and_bounce() {
        let cases = [
            TargetErr::Ambiguous {
                target: "@coder".into(),
                candidates: "@coder#a, @coder#b".into(),
            },
            TargetErr::NoTeamCohort {
                target: "@leader".into(),
                scope: "in #feat".into(),
                fix: "start a team".into(),
            },
            TargetErr::ChannelMismatch {
                target: "@coder#a".into(),
                channel: "a".into(),
                flag: "b".into(),
            },
            TargetErr::InvalidChannel {
                target: "@coder#a#b".into(),
                channel: "a#b".into(),
            },
            TargetErr::MissingSigil {
                target: "coder".into(),
            },
            TargetErr::InvalidPaneId("bad:pane".into()),
        ];
        for err in cases {
            let (_dir, workspace, store) = test_room();
            let mut built = 0usize;
            let outcome = recover_recipient_miss(
                &workspace,
                &store,
                err.clone(),
                || {
                    built += 1;
                    test_request("@coder", "hello", None)
                },
                &mut Unattended,
            )
            .unwrap();
            assert!(
                matches!(outcome, RecoveryOutcome::NotRecoverable(returned) if returned == err),
                "expected NotRecoverable({err:?})"
            );
            assert_eq!(built, 0, "request builder must not run for {err:?}");
            let events = crate::store::event_log::read_all(&store.paths().events_log).unwrap();
            assert!(
                events.is_empty(),
                "non-recoverable {err:?} must write no bounce; events: {events:?}"
            );
        }
    }

    #[test]
    fn recoverable_misses_record_bounce_with_request_target_channel_and_text_len() {
        let cases = [
            (
                TargetErr::NoMatch {
                    target: "@sess-1".into(),
                    suggestion: String::new(),
                },
                "@sess-1",
                "ping",
                None,
                "root",
            ),
            (
                TargetErr::NoMatchInChannel {
                    target: "@ghost".into(),
                    channel: "feat".into(),
                    origin_note: "",
                    elsewhere: "@ghost is in #root".into(),
                    correction_channel: Some("root".into()),
                    channel_flag: false,
                },
                "@ghost",
                "hello world",
                Some(LaneName::dashed("feat")),
                "feat",
            ),
            (
                TargetErr::PaneUnbound {
                    pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_9"),
                },
                "zellij:terminal_9",
                "hi",
                None,
                "root",
            ),
        ];
        for (err, target, text, channel, expected_channel) in cases {
            let (_dir, workspace, store) = test_room();
            let outcome = recover_recipient_miss(
                &workspace,
                &store,
                err.clone(),
                || test_request(target, text, channel.clone()),
                &mut Unattended,
            )
            .unwrap();
            assert!(
                matches!(
                    outcome,
                    RecoveryOutcome::Bounced {
                        err: returned,
                        resume_error: None,
                    } if returned == err
                ),
                "expected Bounced for {err:?}"
            );
            let events = crate::store::event_log::read_all(&store.paths().events_log).unwrap();
            assert_eq!(events.len(), 1, "expected one bounce in {events:?}");
            assert_eq!(events[0].method, "message.errored");
            let params = events[0].params_value();
            assert_eq!(params["address"], serde_json::json!(target), "{params}");
            assert_eq!(
                params["channel"],
                serde_json::json!(expected_channel),
                "{params}"
            );
            assert_eq!(
                params["text_len"],
                serde_json::json!(text.len()),
                "{params}"
            );
            assert_eq!(
                params["reason"],
                serde_json::json!("receiver not found"),
                "{params}"
            );
        }
    }
}
