use super::scope::entry_key;
use super::*;
use std::collections::HashMap;

use rimz::ids::{AgentKind, AgentSessionId};
use rimz::transcript::{TranscriptEntry, TranscriptKind};

fn ts(raw: &str) -> jiff::Timestamp {
    raw.parse().expect("timestamp")
}

fn log_entry(
    kind: &str,
    session_id: &str,
    entry: TranscriptKind,
    text: &str,
    at: &str,
    channel: Option<&str>,
) -> TranscriptEntry {
    let mut entry = TranscriptEntry::new(
        ts(at),
        AgentKind::new_unchecked(kind),
        AgentSessionId::from(session_id),
        entry,
        text.to_owned(),
    );
    entry.channel = channel.map(rimz::ids::LaneName::dashed);
    entry
}

fn focus_key(scope: &Scope) -> AgentKey {
    scope
        .focus_keys
        .as_ref()
        .and_then(|keys| keys.iter().next().cloned())
        .expect("focus key")
}

fn snapshot(agents: Vec<rimz::agents::AgentState>) -> rimz::store::snapshot::SidebarSnapshot {
    rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        rimz::WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        agents,
        ts("2026-06-01T00:00:00Z"),
    )
}

fn context(channel: &str) -> rimz::address::AddressContext {
    rimz::address::AddressContext {
        channel: Some(channel.parse().unwrap()),
        origin: rimz::address::ChannelOrigin::Stamped,
    }
}

#[test]
fn error_entry_projects_as_agent_error_line() {
    let entry = log_entry(
        "claude",
        "receiver",
        TranscriptKind::Error,
        "API Error: Bad Request",
        "2026-06-01T00:00:00Z",
        Some("chat"),
    );
    let identities = build_identities(std::slice::from_ref(&entry));

    let chat = chat_entry_for_log_entry(&entry, &identities, false);

    assert_eq!(chat.from, "@claude");
    assert!(chat.error);
    assert_eq!(chat.text, "API Error: Bad Request");
}

#[test]
fn agent_target_prefers_live_session_over_stale_same_handle() {
    let stale = log_entry(
        "claude",
        "old-sess",
        TranscriptKind::Prompt,
        "old",
        "2026-06-01T00:00:00Z",
        Some("chat"),
    );
    let live = log_entry(
        "claude",
        "live-sess",
        TranscriptKind::Prompt,
        "live",
        "2026-06-01T00:01:00Z",
        Some("chat"),
    );
    let identities = build_identities(&[stale, live.clone()]);
    let mut agent = rimz::testkit::agent_state("claude", "live-sess", live.at);
    agent.channel = Some("chat".to_owned());
    let snapshot = snapshot(vec![agent]);
    let scope = resolve_scope(
        Some("@claude"),
        None,
        &context("chat"),
        &identities,
        None,
        &snapshot,
    )
    .expect("live session resolves");

    assert_eq!(focus_key(&scope), entry_key(&live));
}

#[test]
fn agent_target_uses_latest_when_no_match_is_live() {
    let old = log_entry(
        "claude",
        "old-sess",
        TranscriptKind::Prompt,
        "old",
        "2026-06-01T00:00:00Z",
        Some("chat"),
    );
    let latest = log_entry(
        "claude",
        "latest-sess",
        TranscriptKind::Prompt,
        "latest",
        "2026-06-01T00:02:00Z",
        Some("chat"),
    );
    let identities = build_identities(&[old, latest.clone()]);

    let scope = resolve_scope(
        Some("@claude"),
        None,
        &context("chat"),
        &identities,
        None,
        &snapshot(vec![]),
    )
    .expect("latest session resolves");

    assert_eq!(focus_key(&scope), entry_key(&latest));
}

#[test]
fn exact_session_id_resolves_outside_the_current_channel() {
    let exact = log_entry(
        "claude",
        "sess-exact",
        TranscriptKind::Prompt,
        "hello",
        "2026-06-01T00:00:00Z",
        Some("other"),
    );
    let identities = build_identities(std::slice::from_ref(&exact));

    let scope = resolve_scope(
        Some("sess-exact"),
        None,
        &context("current"),
        &identities,
        None,
        &snapshot(vec![]),
    )
    .expect("exact session resolves across channels");

    assert_eq!(scope.channel.as_deref(), Some("other"));
    assert_eq!(focus_key(&scope), entry_key(&exact));
    assert!(entry_in_scope(&exact, &scope, &identities));
}

#[test]
fn channel_and_all_targets_keep_channel_scope() {
    let identities = HashMap::new();

    let channel = resolve_scope(
        Some("#docs"),
        None,
        &context("main"),
        &identities,
        None,
        &snapshot(vec![]),
    )
    .expect("channel scope");
    assert_eq!(channel.channel.as_deref(), Some("docs"));
    assert_eq!(channel.channel.as_deref(), Some("docs"));
    assert!(channel.focus_keys.is_none());

    let all = resolve_scope(
        Some("@all#docs"),
        None,
        &context("main"),
        &identities,
        None,
        &snapshot(vec![]),
    )
    .expect("all channel scope");
    assert_eq!(all.channel.as_deref(), Some("docs"));
    assert_eq!(all.channel.as_deref(), Some("docs"));
    assert!(all.focus_keys.is_none());
}

#[test]
fn degenerate_agent_targets_use_resolver_errors() {
    let other = log_entry(
        "claude",
        "closed-other",
        TranscriptKind::Prompt,
        "in other",
        "2026-06-01T00:00:00Z",
        Some("other"),
    );
    let identities = build_identities(&[other]);

    for caller_channel in ["main", "other"] {
        for raw in ["", "@", "@#other", "foo:bar"] {
            let err = resolve_scope(
                Some(raw),
                None,
                &context(caller_channel),
                &identities,
                None,
                &snapshot(vec![]),
            )
            .expect_err("degenerate target should not match any historical identity");
            let expected = if raw == "foo:bar" {
                matches!(
                    err.downcast_ref::<rimz::address::TargetErr>(),
                    Some(rimz::address::TargetErr::InvalidPaneId(_))
                )
            } else {
                matches!(
                    err.downcast_ref::<rimz::address::TargetErr>(),
                    Some(rimz::address::TargetErr::NoMatch { .. })
                )
            };
            assert!(expected, "caller={caller_channel} raw={raw:?}: {err}");
        }
    }
}

#[test]
fn failed_swap_holder_in_another_channel_falls_back_to_history() {
    let mut swapped_log = log_entry(
        "claude",
        "swapped-sess",
        TranscriptKind::Prompt,
        "before swap",
        "2026-06-01T00:00:00Z",
        Some("b"),
    );
    swapped_log.name = Some("swapped".to_owned());
    let mut live_failed_log = log_entry(
        "claude",
        "live-failed-sess",
        TranscriptKind::Prompt,
        "errored live turn",
        "2026-06-01T00:01:00Z",
        Some("b"),
    );
    live_failed_log.name = Some("errored-live".to_owned());
    let identities = build_identities(&[swapped_log.clone(), live_failed_log]);

    let lane_b =
        rimz::worktree::own_lane(std::path::Path::new("/repo"), std::path::Path::new("/repo"))
            .adopt(Some("b"));
    let mut swap_holder =
        rimz::testkit::agent_state("claude", "launch_failed", ts("2026-06-01T00:02:00Z"));
    swap_holder.name = Some("swapped".to_owned());
    swap_holder.epoch = 1;
    swap_holder.launch_bound = true;
    swap_holder.status = rimz::agents::AgentStatus::Failed;
    swap_holder.lane = Some(lane_b.clone());
    swap_holder.channel = Some("b".to_owned());
    assert!(swap_holder.session_over() && swap_holder.ended_at.is_none());

    let mut live_failed =
        rimz::testkit::agent_state("claude", "live-failed-sess", ts("2026-06-01T00:01:00Z"));
    live_failed.name = Some("errored-live".to_owned());
    live_failed.status = rimz::agents::AgentStatus::Failed;
    live_failed.lane = Some(lane_b);
    live_failed.channel = Some("b".to_owned());
    assert!(!live_failed.session_over());

    let live_snapshot = snapshot(vec![swap_holder, live_failed]);

    let resolved = resolve_scope(
        Some("@swapped"),
        None,
        &context("a"),
        &identities,
        None,
        &live_snapshot,
    )
    .expect("failed swap holder in another channel should fall back to history");
    assert_eq!(resolved.channel.as_deref(), Some("b"));
    assert_eq!(focus_key(&resolved), entry_key(&swapped_log));

    let live_miss = resolve_scope(
        Some("@errored-live"),
        None,
        &context("a"),
        &identities,
        None,
        &live_snapshot,
    )
    .expect_err("live registered session with Failed status must keep live correction");
    assert!(
        matches!(
            live_miss.downcast_ref::<rimz::address::TargetErr>(),
            Some(rimz::address::TargetErr::NoMatchInChannel {
                correction_channel: Some(channel),
                ..
            }) if channel == "b"
        ),
        "{live_miss}"
    );
}
