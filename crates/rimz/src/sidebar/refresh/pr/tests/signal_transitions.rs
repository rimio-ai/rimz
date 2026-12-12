use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use serde_json::{Map, Value, json};

use super::super::*;

const PATH: &str = "/repo/worktree";
const REPO: &str = "gh:github.com:org/repo";

#[test]
fn opened_requires_a_successful_continuous_prior_without_the_same_open_pr() {
    let next = pr_cache(WorktreePrState::Open, None);
    let mut merged = pr_cache(WorktreePrState::Merged, None);
    merged.states.get_mut(PATH).unwrap().number = Some(41);
    for prior in [base_cache(), merged] {
        let signals = production_transitions(&prior, &next);
        assert_eq!(signal_names(&signals), vec!["pr.opened"]);
        assert_eq!(signals[0].1["state"], "open");
        assert_eq!(signals[0].1["number"], 42);
        assert_eq!(
            transition_argv(Path::new(PATH), signals[0].0, &signals[0].1)[6],
            "forge"
        );
    }
    // A prior without a target stamp is a first-sight failure.
    let mut first_sight_failure = base_cache();
    first_sight_failure.target_seen.clear();
    for prior in [PrStateCache::default(), first_sight_failure, next.clone()] {
        assert!(production_transitions(&prior, &next).is_empty());
    }
    assert!(failed_transitions(&base_cache(), &next).is_empty());
}

#[test]
fn behind_signals_follow_head_and_state_entries() {
    for sequence in [
        vec![("a", 1, true), ("a", 2, false), ("a", 2, false)],
        vec![("a", 1, true), ("b", 1, true)],
        vec![("a", 1, true), ("a", 0, false), ("a", 1, true)],
    ] {
        let mut prior = pr_cache(WorktreePrState::Open, None);
        for (head, behind, fires) in sequence {
            let next = open_reading(&prior, head, behind, "MERGEABLE");
            assert_eq!(
                signal_names(&production_transitions(&prior, &next)),
                if fires { vec!["pr.behind"] } else { vec![] },
                "head={head}, behind={behind}"
            );
            prior = next;
        }
    }
}

#[test]
fn conflict_signals_wait_for_settled_heads() {
    for sequence in [
        vec![
            ("a", "CONFLICTING", true),
            ("a", "UNKNOWN", false),
            ("a", "CONFLICTING", false),
        ],
        vec![
            ("a", "CONFLICTING", true),
            ("b", "UNKNOWN", false),
            ("b", "CONFLICTING", true),
        ],
    ] {
        let mut prior = pr_cache(WorktreePrState::Open, None);
        for (head, mergeable, fires) in sequence {
            let next = open_reading(&prior, head, 0, mergeable);
            assert_eq!(
                signal_names(&production_transitions(&prior, &next)),
                if fires { vec!["pr.conflicted"] } else { vec![] },
                "head={head}, mergeable={mergeable}"
            );
            prior = next;
        }
    }
}

#[test]
fn first_seen_adverse_prs_require_continuity_ownership_and_success() {
    let prior = base_cache();
    let next = open_reading(&prior, "a", 1, "CONFLICTING");
    assert_eq!(
        signal_names(&production_transitions(&prior, &next)),
        vec!["pr.opened", "pr.behind", "pr.conflicted"]
    );
    assert!(production_transitions(&PrStateCache::default(), &next).is_empty());

    assert!(failed_transitions(&prior, &next).is_empty());
    let mut unowned = next.clone();
    unowned.states.get_mut(PATH).unwrap().branch = Some("other".into());
    assert!(production_transitions(&prior, &unowned).is_empty());
    assert_eq!(
        signal_names(&production_transitions(&unowned, &next)),
        vec!["pr.opened", "pr.behind", "pr.conflicted"]
    );

    let mut merged = next.clone();
    merged.states.get_mut(PATH).unwrap().state = WorktreePrState::Merged;
    assert_eq!(
        signal_names(&production_transitions(&next, &merged)),
        vec!["pr.merged"]
    );
    assert_eq!(
        signal_names(&production_transitions(&merged, &next)),
        vec!["pr.opened", "pr.behind", "pr.conflicted"]
    );
}

#[test]
fn adverse_pr_payloads_distinguish_forge_and_local_heads() {
    let prior = pr_cache(WorktreePrState::Open, None);
    let next = open_reading(&prior, "forge-head", 3, "CONFLICTING");
    let signals = production_transitions(&prior, &next);
    assert_eq!(signal_names(&signals), vec!["pr.behind", "pr.conflicted"]);
    let expected = json!({
        "path": PATH, "branch": "feature", "repo": REPO,
        "number": 42, "url": "https://github.com/org/repo/pull/42",
        "head": "head-2", "checks_url": "https://github.com/org/repo/commit/head-2/checks",
        "state": "open", "pr_head": "forge-head", "base": "main", "behind_by": 3,
    });
    assert_eq!(Value::Object(signals[0].1.clone()), expected);
    let mut conflict = expected.as_object().unwrap().clone();
    conflict.remove("behind_by");
    assert_eq!(signals[1].1, conflict);
}

const ENQUEUED: &str = "2026-10-03T12:28:46Z";
const REMOVED: &str = "2026-10-03T12:46:03Z";

#[test]
fn queue_signals_follow_enqueue_and_removal_timestamps() {
    let failed = || removal(REMOVED, "failed_checks", Some("queue-a"));
    for sequence in [
        vec![
            (Some(ENQUEUED), None, vec!["pr.queued"]),
            (Some(ENQUEUED), None, vec![]),
            (Some("2026-10-03T13:00:00Z"), None, vec!["pr.queued"]),
        ],
        vec![
            (Some(ENQUEUED), None, vec!["pr.queued"]),
            (None, Some(failed()), vec!["pr.dequeued"]),
            (None, Some(failed()), vec![]),
            (
                Some("2026-10-03T13:00:00Z"),
                Some(failed()),
                vec!["pr.queued"],
            ),
            (
                None,
                Some(removal("2026-10-03T13:10:00Z", "manual", None)),
                vec!["pr.dequeued"],
            ),
        ],
        // A removal on a PR this room never saw queued still announces once.
        vec![
            (None, Some(failed()), vec!["pr.dequeued"]),
            (None, Some(failed()), vec![]),
        ],
        vec![
            (Some(ENQUEUED), None, vec!["pr.queued"]),
            (
                None,
                Some(removal(REMOVED, "merged", Some("queue-a"))),
                vec![],
            ),
        ],
    ] {
        let mut prior = pr_cache(WorktreePrState::Open, None);
        for (entry, removed, expected) in sequence {
            let next = queue_reading(&prior, "head-a", entry, removed.clone(), None);
            assert_eq!(
                signal_names(&production_transitions(&prior, &next)),
                expected,
                "entry={entry:?}, removal={removed:?}"
            );
            prior = next;
        }
    }
}

#[test]
fn rearming_a_removed_pr_clears_the_queue_fact_until_it_is_queued_again() {
    let failed = || removal(REMOVED, "failed_checks", Some("queue-a"));
    let dequeued = Some(PrQueueFact::Dequeued {
        at: REMOVED.into(),
        reason: Some("failed_checks".into()),
        commit: Some("queue-a".into()),
    });
    let mut prior = pr_cache(WorktreePrState::Open, None);
    for (head, entry, removed, request, queue, names) in [
        (
            "head-a",
            Some(ENQUEUED),
            None,
            None,
            Some(PrQueueFact::Queued {
                at: ENQUEUED.into(),
            }),
            vec!["pr.queued"],
        ),
        (
            "head-a",
            None,
            Some(failed()),
            None,
            dequeued.clone(),
            vec!["pr.dequeued"],
        ),
        ("head-b", None, Some(failed()), None, dequeued, vec![]),
        (
            "head-b",
            None,
            Some(failed()),
            Some("2026-10-03T12:46:04Z"),
            None,
            vec![],
        ),
        (
            "head-b",
            Some("2026-10-03T13:00:00Z"),
            Some(failed()),
            None,
            Some(PrQueueFact::Queued {
                at: "2026-10-03T13:00:00Z".into(),
            }),
            vec!["pr.queued"],
        ),
    ] {
        let next = queue_reading(&prior, head, entry, removed, request);
        assert_eq!(
            next.states[PATH].queue(),
            queue.as_ref(),
            "head={head}, request={request:?}"
        );
        assert_eq!(signal_names(&production_transitions(&prior, &next)), names);
        prior = next;
    }
}

#[test]
fn withdrawing_a_rearm_announces_the_original_removal_again() {
    let prior = pr_cache(WorktreePrState::Open, None);
    let failed = || Some(removal(REMOVED, "failed_checks", None));
    let removed = queue_reading(&prior, "head-a", None, failed(), None);
    let armed = queue_reading(
        &removed,
        "head-b",
        None,
        failed(),
        Some("2026-10-03T12:46:04Z"),
    );
    assert_eq!(armed.states[PATH].queue(), None);
    assert!(production_transitions(&removed, &armed).is_empty());

    let withdrawn = queue_reading(&armed, "head-b", None, failed(), None);
    assert_eq!(withdrawn.states[PATH].queue(), removed.states[PATH].queue());
    let signals = production_transitions(&armed, &withdrawn);
    assert_eq!(signal_names(&signals), vec!["pr.dequeued"]);
    assert_eq!(signals[0].1["dequeued_at"], REMOVED);
}

#[test]
fn a_first_reading_of_a_rearmed_removal_does_not_announce_dequeued() {
    let prior = base_cache();
    let next = queue_reading(
        &prior,
        "head-b",
        None,
        Some(removal(REMOVED, "failed_checks", None)),
        Some("2026-10-03T12:46:04Z"),
    );
    assert_eq!(next.states[PATH].queue(), None);
    assert_eq!(
        signal_names(&production_transitions(&prior, &next)),
        vec!["pr.opened"]
    );
}

#[test]
fn a_new_push_does_not_repeat_a_standing_queue_signal() {
    let prior = pr_cache(WorktreePrState::Open, None);
    for (entry, removed) in [
        (Some(ENQUEUED), None),
        (None, Some(removal(REMOVED, "failed_checks", None))),
    ] {
        let seen = queue_reading(&prior, "head-a", entry, removed.clone(), None);
        let pushed = queue_reading(&seen, "head-b", entry, removed, None);
        assert!(production_transitions(&seen, &pushed).is_empty());
    }
}

#[test]
fn queued_pr_that_merges_emits_only_merged() {
    let open = pr_cache(WorktreePrState::Open, None);
    let queued = queue_reading(&open, "head-a", Some(ENQUEUED), None, None);
    for state in [WorktreePrState::Merged, WorktreePrState::Closed] {
        let mut terminal = queued.clone();
        terminal.states.get_mut(PATH).unwrap().state = state;
        assert_eq!(
            signal_names(&production_transitions(&queued, &terminal)),
            vec![if state == WorktreePrState::Merged {
                "pr.merged"
            } else {
                "pr.closed"
            }]
        );
    }
    // GitHub can show the removal a poll before the PR reads merged.
    let removed = queue_reading(
        &queued,
        "head-a",
        None,
        Some(removal(REMOVED, "merged", None)),
        None,
    );
    assert!(production_transitions(&queued, &removed).is_empty());
    assert_eq!(
        signal_names(&production_transitions(
            &removed,
            &pr_cache(WorktreePrState::Merged, None)
        )),
        vec!["pr.merged"]
    );
}

#[test]
fn queue_signals_require_continuity_ownership_and_success() {
    let prior = base_cache();
    for (entry, removed, name) in [
        (Some(ENQUEUED), None, "pr.queued"),
        (
            None,
            Some(removal(REMOVED, "failed_checks", None)),
            "pr.dequeued",
        ),
    ] {
        let next = queue_reading(&prior, "head-a", entry, removed, None);
        assert_eq!(
            signal_names(&production_transitions(&prior, &next)),
            vec!["pr.opened", name]
        );
        assert!(production_transitions(&PrStateCache::default(), &next).is_empty());

        assert!(failed_transitions(&prior, &next).is_empty());

        // A failed probe carries the last good link; the next good poll does not repeat it.
        let carried = next.clone();
        assert!(failed_transitions(&next, &carried).is_empty());
        assert!(production_transitions(&carried, &next).is_empty());

        let mut changed_branch = next.clone();
        changed_branch.target_seen.get_mut(PATH).unwrap().branch = "other".to_owned();
        changed_branch.states.get_mut(PATH).unwrap().branch = Some("other".to_owned());
        assert!(production_transitions(&prior, &changed_branch).is_empty());

        let mut unowned = next.clone();
        unowned.states.get_mut(PATH).unwrap().branch = Some("other".into());
        assert!(production_transitions(&prior, &unowned).is_empty());
    }
}

#[test]
fn queue_payloads_keep_the_pr_head_apart_from_the_queue_timestamp() {
    let prior = pr_cache(WorktreePrState::Open, None);
    let context = json!({
        "path": PATH, "branch": "feature", "repo": REPO,
        "number": 42, "url": "https://github.com/org/repo/pull/42",
        "head": "head-2", "checks_url": "https://github.com/org/repo/commit/head-2/checks",
        "state": "open", "pr_head": "forge-head", "base": "main",
    });
    let expect = |extra: Value| {
        let mut payload = context.as_object().unwrap().clone();
        payload.extend(extra.as_object().unwrap().clone());
        payload
    };

    let queued = queue_reading(&prior, "forge-head", Some(ENQUEUED), None, None);
    let signals = production_transitions(&prior, &queued);
    assert_eq!(signal_names(&signals), vec!["pr.queued"]);
    assert_eq!(signals[0].1, expect(json!({"queued_at": ENQUEUED})));

    let failed = queue_reading(
        &queued,
        "forge-head",
        None,
        Some(removal(REMOVED, "failed_checks", Some("queue-a"))),
        None,
    );
    let signals = production_transitions(&queued, &failed);
    assert_eq!(signal_names(&signals), vec!["pr.dequeued"]);
    assert_eq!(
        signals[0].1,
        expect(json!({
            "dequeued_at": REMOVED, "reason": "failed_checks",
            "queue_checks_url": "https://github.com/org/repo/commit/queue-a/checks",
        }))
    );

    let manual = queue_reading(
        &queued,
        "forge-head",
        None,
        Some(removal(REMOVED, "manual", None)),
        None,
    );
    assert_eq!(
        production_transitions(&queued, &manual)[0].1,
        expect(json!({"dequeued_at": REMOVED, "reason": "manual"}))
    );
    let no_remote = super::super::transitions::transitions(
        &queued,
        &failed,
        &BTreeMap::new(),
        &BTreeSet::new(),
    )
    .remove(0);
    assert!(!no_remote.1.contains_key("queue_checks_url"));
}

fn removal(at: &str, reason: &str, commit: Option<&str>) -> Value {
    json!({"createdAt": at, "reason": reason, "beforeCommit": commit.map(|oid| json!({"oid": oid}))})
}

fn queue_reading(
    prior: &PrStateCache,
    head: &str,
    entry: Option<&str>,
    removal: Option<Value>,
    request: Option<&str>,
) -> PrStateCache {
    let group = super::repo_group(vec![super::target(PATH, "feature")]);
    let plan = plan_github_queries(&group).remove(0);
    let raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
        "facts0": {"nodes": [{"number": 42, "headRefOid": head, "mergeable": "MERGEABLE", "isCrossRepository": false,
            "baseRef": {"name": "main", "compare": {"behindBy": 0}},
            "mergeQueueEntry": entry.map(|at| json!({"enqueuedAt": at})),
            "autoMergeRequest": request.map(|at| json!({"enabledAt": at})),
            "timelineItems": {"nodes": removal.into_iter().collect::<Vec<_>>()}}]}
    }}});
    let response = forge::parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    let mut cache = base_cache();
    cache.states = project_github_group(&group, &[(plan, response)], &prior.states).0;
    cache
}

fn open_reading(prior: &PrStateCache, head: &str, behind: u64, mergeable: &str) -> PrStateCache {
    let group = super::repo_group(vec![super::target(PATH, "feature")]);
    let plan = plan_github_queries(&group).remove(0);
    let raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
        "facts0": {"nodes": [{"number": 42, "headRefOid": head, "mergeable": mergeable, "isCrossRepository": false,
            "baseRef": {"name": "main", "compare": {"behindBy": behind}}}]}
    }}});
    let response = forge::parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    let mut cache = base_cache();
    cache.states = project_github_group(&group, &[(plan, response)], &prior.states).0;
    cache
}

#[test]
fn open_pr_emits_only_its_terminal_transition() {
    for (state, expected_name) in [
        (WorktreePrState::Merged, "pr.merged"),
        (WorktreePrState::Closed, "pr.closed"),
    ] {
        let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
        let next = pr_cache(state, Some(WorktreeCi::Pending));

        let signals = production_transitions(&prior, &next);
        let (name, payload) = &signals[0];

        assert_eq!(signal_names(&signals), vec![expected_name]);
        assert_eq!(transition_argv(Path::new(PATH), name, payload)[6], "forge");
        assert_eq!(
            Value::Object(payload.clone()),
            json!({
                "path": PATH,
                "branch": "feature",
                "repo": REPO,
                "number": 42,
                "url": "https://github.com/org/repo/pull/42",
                "head": "head-2",
                "checks_url": "https://github.com/org/repo/commit/head-2/checks",
                "state": if state == WorktreePrState::Merged { "merged" } else { "closed" },
            })
        );
    }
}

#[test]
fn pending_ci_emits_passed_and_failed_signals() {
    for (ci, name) in [
        (WorktreeCi::Passing, "ci.passed"),
        (WorktreeCi::Failing, "ci.failed"),
    ] {
        let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
        let next = pr_cache(WorktreePrState::Open, Some(ci));

        let signals = production_transitions(&prior, &next);
        let (_, payload) = &signals[0];

        assert_eq!(signal_names(&signals), vec![name]);
        assert!(!payload.contains_key("conclusion"));
        assert_eq!(payload["head"], "ci-2");
    }
}

#[test]
fn changed_final_ci_on_a_new_head_emits_again() {
    let mut prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Passing));
    prior.head_seen.insert(PATH.to_owned(), "head-1".to_owned());
    prior.states.get_mut(PATH).unwrap().ci_sha = Some("ci-1".to_owned());
    let next = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Failing));

    let signals = production_transitions(&prior, &next);
    let (_, payload) = &signals[0];

    assert_eq!(signal_names(&signals), vec!["ci.failed"]);
    assert!(!payload.contains_key("conclusion"));
    assert_eq!(payload["head"], "ci-2");
}

#[test]
fn terminal_pr_and_finished_ci_emit_both_transitions() {
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let next = pr_cache(WorktreePrState::Merged, Some(WorktreeCi::Passing));

    let signals = production_transitions(&prior, &next);

    assert_eq!(signal_names(&signals), vec!["pr.merged", "ci.passed"]);
    assert_eq!(signals[0].1["head"], "head-2");
    assert_eq!(signals[1].1["head"], "ci-2");
    assert_eq!(
        signals[0].1["checks_url"],
        "https://github.com/org/repo/commit/head-2/checks"
    );
    assert_eq!(
        signals[1].1["checks_url"],
        "https://github.com/org/repo/commit/ci-2/checks"
    );
}

#[test]
fn github_open_ci_signals_name_the_rollups_commit_not_the_local_head() {
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let group = super::repo_group(vec![super::target(PATH, "feature")]);
    let plan = plan_github_queries(&group).remove(0);
    let raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "OPEN",
            "statusCheckRollup": {"state": "FAILURE", "commit": {"oid": "pushed"}}}]},
        "facts0": null
    }}});
    let response = forge::parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    let mut next = base_cache();
    next.states = project_github_group(&group, &[(plan, response)], &prior.states).0;

    let signals = production_transitions(&prior, &next);
    assert_eq!(signal_names(&signals), vec!["ci.failed"]);
    assert_eq!(signals[0].1["head"], "pushed");
    assert_eq!(
        signals[0].1["checks_url"],
        "https://github.com/org/repo/commit/pushed/checks"
    );
    assert_eq!(next.head_seen[PATH], "head-2");
}

#[test]
fn github_open_ci_without_a_rollup_commit_omits_head_and_checks_url() {
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let group = super::repo_group(vec![super::target(PATH, "feature")]);
    for commit in [Value::Null, json!({"oid": "  "})] {
        let plan = plan_github_queries(&group).remove(0);
        let raw = json!({"data": {"repository": {
            "pr0": {"nodes": [{"number": 42, "state": "OPEN",
                "statusCheckRollup": {"state": "FAILURE", "commit": commit}}]},
            "facts0": {"nodes": [{"number": 42, "headRefOid": "forge-head",
                "mergeable": "MERGEABLE", "isCrossRepository": false}]}
        }}});
        let response = forge::parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
        let mut next = base_cache();
        next.states = project_github_group(&group, &[(plan, response)], &prior.states).0;

        let signals = production_transitions(&prior, &next);
        assert_eq!(signal_names(&signals), vec!["ci.failed"]);
        assert!(!signals[0].1.contains_key("head"));
        assert!(!signals[0].1.contains_key("checks_url"));
    }
}

#[test]
fn github_merged_ci_keeps_the_commit_of_the_rollup_that_answered() {
    let group = super::repo_group(vec![super::target(PATH, "feature")]);
    for (merge_rollup, ci, sha) in [
        (json!({"state": "SUCCESS"}), WorktreeCi::Passing, "merged"),
        (Value::Null, WorktreeCi::Failing, "pushed"),
    ] {
        let plan = plan_github_queries(&group).remove(0);
        let raw = json!({"data": {"repository": {
            "pr0": {"nodes": [{"number": 42, "state": "MERGED",
                "statusCheckRollup": {"state": "FAILURE", "commit": {"oid": "pushed"}},
                "mergeCommit": {"oid": "merged", "statusCheckRollup": merge_rollup}}]},
            "facts0": null
        }}});
        let response = forge::parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
        let (states, _, _) = project_github_group(&group, &[(plan, response)], &BTreeMap::new());
        assert_eq!(states[PATH].ci, Some(ci));
        assert_eq!(states[PATH].ci_sha.as_deref(), Some(sha));
        assert_eq!(states[PATH].merge_sha.as_deref(), Some("merged"));
    }
}

#[test]
fn first_sight_reset_and_failed_probe_carry_forward_emit_nothing() {
    let next = pr_cache(WorktreePrState::Merged, Some(WorktreeCi::Passing));
    assert!(production_transitions(&PrStateCache::default(), &next).is_empty());

    let mut reset = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    reset.target_seen.clear();
    assert!(production_transitions(&reset, &next).is_empty());

    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    assert!(failed_transitions(&prior, &prior.clone()).is_empty());
    assert!(failed_transitions(&prior, &next).is_empty());
}

#[test]
fn transitions_require_branch_and_incarnation_continuity() {
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));

    let mut changed_branch = pr_cache(WorktreePrState::Merged, Some(WorktreeCi::Passing));
    changed_branch.target_seen.get_mut(PATH).unwrap().branch = "other".to_owned();
    changed_branch.states.get_mut(PATH).unwrap().branch = Some("other".to_owned());
    assert!(
        production_transitions(&prior, &changed_branch).is_empty(),
        "branch reuse must not replay the old worktree's terminal state"
    );

    let mut changed_incarnation = pr_cache(WorktreePrState::Merged, Some(WorktreeCi::Passing));
    let incarnation = jiff::Timestamp::from_second(2_000).unwrap();
    changed_incarnation
        .target_seen
        .get_mut(PATH)
        .unwrap()
        .incarnation = Some(incarnation);
    changed_incarnation
        .states
        .get_mut(PATH)
        .unwrap()
        .incarnation = Some(incarnation);
    assert!(
        production_transitions(&prior, &changed_incarnation).is_empty(),
        "path reuse must not replay the prior incarnation's terminal state"
    );
}

#[test]
fn branch_only_ci_uses_cached_target_continuity() {
    let mut prior = base_cache();
    prior.branch_ci.insert(PATH.to_owned(), WorktreeCi::Pending);
    let mut next = base_cache();
    next.branch_ci.insert(PATH.to_owned(), WorktreeCi::Passing);

    let signals = production_transitions(&prior, &next);
    let (_, payload) = &signals[0];

    assert_eq!(signal_names(&signals), vec!["ci.passed"]);
    assert_eq!(
        Value::Object(payload.clone()),
        json!({
            "path": PATH,
            "branch": "feature",
            "repo": REPO,
            "head": "head-2",
            "checks_url": "https://github.com/org/repo/commit/head-2/checks",
        })
    );

    next.target_seen.get_mut(PATH).unwrap().branch = "other".to_owned();
    assert!(production_transitions(&prior, &next).is_empty());
}

#[test]
fn tracked_none_to_final_ci_emits_but_identical_final_ci_does_not() {
    let prior = base_cache();
    let mut next = base_cache();
    next.branch_ci.insert(PATH.to_owned(), WorktreeCi::Failing);
    assert_eq!(
        signal_names(&production_transitions(&prior, &next)),
        vec!["ci.failed"]
    );

    assert!(production_transitions(&next, &next).is_empty());
    let mut new_head = next.clone();
    new_head
        .head_seen
        .insert(PATH.to_owned(), "head-3".to_owned());
    assert!(production_transitions(&next, &new_head).is_empty());
}

#[test]
fn inherited_head_suppresses_only_non_trunk_branch_ci() {
    let prior = base_cache();
    let mut next = base_cache();
    next.branch_ci.insert(PATH.to_owned(), WorktreeCi::Failing);
    let mut target = super::target(PATH, "feature");
    let signals = |target| {
        super::super::transitions::transitions(
            &prior,
            &next,
            &group_targets(vec![target]),
            &BTreeSet::new(),
        )
    };
    assert_eq!(signal_names(&signals(target.clone())), vec!["ci.failed"]);
    target.inherited_head = true;
    target.trunk = true;
    assert_eq!(signal_names(&signals(target.clone())), vec!["ci.failed"]);
    target.trunk = false;
    for ci in [WorktreeCi::Passing, WorktreeCi::Failing] {
        let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
        let next = pr_cache(WorktreePrState::Open, Some(ci));
        assert_eq!(
            super::super::transitions::transitions(
                &prior,
                &next,
                &group_targets(vec![target.clone()]),
                &BTreeSet::new(),
            )
            .len(),
            1,
        );
    }
    assert!(
        signals(target).is_empty(),
        "inherited branch verdict must not wake tasks"
    );
    assert_eq!(next.branch_ci[PATH], WorktreeCi::Failing);
}

#[test]
fn checks_urls_use_remote_slug_and_the_verdict_commit() {
    for (remote, expected) in [
        (
            "git@github.com:actual/project.git",
            "https://github.com/actual/project/commit/head-2/checks",
        ),
        (
            "git@gitea.example.test:actual/project.git",
            "https://gitea.example.test/actual/project/commit/head-2",
        ),
    ] {
        let mut target = super::target(PATH, "feature");
        target.remote = forge::RemoteRepo::parse(remote).unwrap();
        let groups = group_targets(vec![super::target("/another/path", "other"), target]);
        for with_pr in [true, false] {
            let (prior, mut next) = if with_pr {
                (
                    pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending)),
                    pr_cache(WorktreePrState::Open, Some(WorktreeCi::Failing)),
                )
            } else {
                let mut next = base_cache();
                next.branch_ci.insert(PATH.to_owned(), WorktreeCi::Failing);
                (base_cache(), next)
            };
            let signals =
                super::super::transitions::transitions(&prior, &next, &groups, &BTreeSet::new());
            let (_, payload) = &signals[0];
            let expected = if with_pr {
                expected.replace("head-2", "ci-2")
            } else {
                expected.to_owned()
            };
            assert_eq!(payload["checks_url"], expected);
            assert_eq!(payload["repo"], REPO);
            for head in [None, Some("")] {
                if with_pr {
                    next.states.get_mut(PATH).unwrap().ci_sha = head.map(str::to_owned);
                } else {
                    next.head_seen.remove(PATH);
                    if let Some(head) = head {
                        next.head_seen.insert(PATH.to_owned(), head.to_owned());
                    }
                }
                let signals = super::super::transitions::transitions(
                    &prior,
                    &next,
                    &groups,
                    &BTreeSet::new(),
                );
                let (_, payload) = &signals[0];
                assert!(!payload.contains_key("checks_url"));
            }
        }
    }
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let next = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Failing));
    let signals =
        super::super::transitions::transitions(&prior, &next, &BTreeMap::new(), &BTreeSet::new());
    let (_, payload) = &signals[0];
    assert!(!payload.contains_key("checks_url"));
}

#[test]
fn target_stamps_round_trip_with_the_cache() {
    let cache = base_cache();
    let encoded = serde_json::to_vec(&cache).unwrap();
    let decoded: PrStateCache = serde_json::from_slice(&encoded).unwrap();

    assert_eq!(decoded.target_seen, cache.target_seen);
}

#[test]
fn forge_signal_argv_keeps_root_name_and_payload_as_distinct_values() {
    let prior = pr_cache(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let next = pr_cache(WorktreePrState::Closed, Some(WorktreeCi::Pending));
    let (name, expected_payload) = production_transitions(&prior, &next).remove(0);

    let args = transition_argv(Path::new("/project with spaces"), name, &expected_payload);

    assert_eq!(
        &args[..8],
        &[
            OsString::from("--root"),
            OsString::from("/project with spaces"),
            OsString::from("events"),
            OsString::from("emit"),
            OsString::from("pr.closed"),
            OsString::from("--source"),
            OsString::from("forge"),
            OsString::from("--json"),
        ]
    );
    let payload: Map<String, Value> =
        serde_json::from_str(args[8].to_str().unwrap()).expect("JSON payload argument");
    assert_eq!(payload, expected_payload);
}

const GT_REPO: &str = "gt:gitea.example.test:org/repo";
const GT_ORIGIN: &str = "git@gitea.example.test:org/repo.git";
const MERGED_DETAIL: &str =
    r#"{"state":"closed","merged":true,"merge_commit_sha":"merge","head":{"sha":"head"}}"#;

#[test]
fn a_failed_gt_target_leaves_its_siblings_signals_and_republishes_its_prior() {
    let (a, b) = (
        super::gt_target("/repo/a", "a"),
        super::gt_target("/repo/b", "b"),
    );
    let mut prior = gt_cache(&[&a, &b]);
    for (target, number, ci) in [(&a, 1, Some(WorktreeCi::Pending)), (&b, 2, None)] {
        let mut link = target.pr_link(
            WorktreePrState::Open,
            number,
            PrIdentity::default(),
            ci,
            None,
            None,
        );
        link.ci_sha = ci.map(|_| "a-ci".to_owned());
        prior.states.insert(target.path.clone(), link);
    }
    let mut calls = Vec::new();
    let (next, signals) = gt_pass(&prior, vec![a.clone(), b.clone()], |args| {
        calls.push(args.join(" "));
        match args {
            ["pr", "list", "--state", "open", ..] => Some("[]".to_owned()),
            [
                "api",
                "repos/org/repo/pulls/2",
                "-R",
                GT_ORIGIN,
                "--no-input",
            ] => Some(MERGED_DETAIL.to_owned()),
            ["api", status, "-R", GT_ORIGIN, "--no-input"] if status.ends_with("/status") => {
                Some(r#"{"state":"success"}"#.to_owned())
            }
            _ => None,
        }
    });

    assert_eq!(signal_names(&signals), vec!["pr.merged", "ci.passed"]);
    assert!(
        signals
            .iter()
            .all(|(_, payload)| payload["path"] == "/repo/b")
    );
    assert_eq!(next.states[&a.path], prior.states[&a.path]);
    assert_eq!(next.branch_ci.get(&a.path), None);
    assert_eq!(next.target_seen.get(&a.path), Some(&a.stamp()));
    assert_eq!(next.head_seen[&a.path], "sha");
    assert_eq!(next.path_repos[&a.path], GT_REPO);
    assert_eq!(next.states[&b.path].state, WorktreePrState::Merged);
    let repo = &next.repos[GT_REPO];
    assert_eq!((repo.ok, repo.consecutive_failures), (false, 1));
    let count = |call: &str| calls.iter().filter(|seen| *seen == call).count();
    assert_eq!(
        count(&format!(
            "api repos/org/repo/pulls/1 -R {GT_ORIGIN} --no-input"
        )),
        1
    );
    assert_eq!(
        count(&format!(
            "api repos/org/repo/commits/a/status -R {GT_ORIGIN} --no-input"
        )),
        0
    );
    assert_eq!(
        count(&format!(
            "api repos/org/repo/commits/merge/status -R {GT_ORIGIN} --no-input"
        )),
        1
    );
}

#[test]
fn a_sibling_failure_does_not_hide_the_next_passes_opened_pr() {
    let (a, b) = (
        super::gt_target("/repo/a", "a"),
        super::gt_target("/repo/b", "b"),
    );
    let mut prior = gt_cache(&[&a, &b]);
    prior.states.insert(
        a.path.clone(),
        a.pr_link(
            WorktreePrState::Open,
            1,
            PrIdentity::default(),
            None,
            None,
            None,
        ),
    );
    let targets = vec![a.clone(), b.clone()];
    let (failed, signals) = gt_pass(&prior, targets.clone(), |args| match args {
        ["pr", "list", "--state", "open", ..] => Some("[]".to_owned()),
        ["api", status, "-R", GT_ORIGIN, "--no-input"] if status.ends_with("/status") => {
            Some(r#"{"state":"pending"}"#.into())
        }
        _ => None,
    });
    assert!(signals.is_empty());
    assert!(!failed.repos[GT_REPO].ok);

    let (_, signals) = gt_pass(&failed, targets, |args| {
        match args {
        ["pr", "list", "--state", "open", ..] => Some(
            r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"a","head_repo":"org/repo","number":1,"state":"open"},{"base":"main","created_at":"2026-09-25T08:00:00Z","head":"b","head_repo":"org/repo","number":2,"state":"open"}]"#
                .to_owned(),
        ),
        ["api", status, "-R", GT_ORIGIN, "--no-input"] if status.ends_with("/status") => {
            Some(r#"{"state":"pending"}"#.into())
        }
        _ => None,
    }
    });
    assert_eq!(signal_names(&signals), vec!["pr.opened"]);
    assert_eq!(signals[0].1["path"], "/repo/b");
}

#[test]
fn continuity_spans_a_failed_pass_only_under_the_same_identity() {
    let open_a = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"a","head_repo":"org/repo","number":1,"state":"open"}]"#;
    let sequences: [&[GtPassSpec]; 4] = [
        // First-sight failure, then a success: the success is first sight.
        &[
            ("a", None, None, "success", &[]),
            ("a", Some("[]"), None, "success", &[]),
        ],
        // Read without a PR, failed, read open: the open PR is announced.
        &[
            ("a", Some("[]"), None, "pending", &[]),
            ("a", None, None, "pending", &[]),
            ("a", Some(open_a), None, "pending", &["pr.opened"]),
        ],
        // Read open, failed, read merged: the merge is announced.
        &[
            ("a", Some(open_a), None, "pending", &[]),
            ("a", None, None, "pending", &[]),
            (
                "a",
                Some("[]"),
                Some(MERGED_DETAIL),
                "success",
                &["pr.merged", "ci.passed"],
            ),
        ],
        // A failure under a changed identity, then a success: first sight.
        &[
            ("a", Some(open_a), None, "pending", &[]),
            ("b", None, None, "success", &[]),
            ("b", Some("[]"), None, "success", &[]),
        ],
    ];
    for (index, sequence) in sequences.into_iter().enumerate() {
        let mut prior = PrStateCache::default();
        for (pass, (branch, open, detail, status, expected)) in sequence.iter().enumerate() {
            let target = super::gt_target("/repo/a", branch);
            let (next, signals) = gt_pass(&prior, vec![target.clone()], |args| match args {
                ["pr", "list", "--state", "open", ..] => open.map(str::to_owned),
                [
                    "api",
                    "repos/org/repo/pulls/1",
                    "-R",
                    GT_ORIGIN,
                    "--no-input",
                ] => detail.map(str::to_owned),
                ["api", endpoint, "-R", GT_ORIGIN, "--no-input"]
                    if endpoint.ends_with("/status") =>
                {
                    Some(json!({"state": status}).to_string())
                }
                _ => None,
            });
            assert_eq!(
                signal_names(&signals),
                expected.to_vec(),
                "sequence {index}, pass {pass}"
            );
            if open.is_none() {
                assert_eq!(
                    next.target_seen.get(&target.path),
                    prior
                        .target_seen
                        .get(&target.path)
                        .filter(|stamp| **stamp == target.stamp()),
                    "sequence {index}, pass {pass}: a failure keeps only a same-identity stamp"
                );
            }
            prior = next;
        }
    }
}

const BRANCH: &str = "feat/x";

fn branch_target(trunk: bool) -> Target {
    let mut target = super::target(&format!("\0{BRANCH}"), BRANCH);
    target.branch_only = true;
    target.head_sha = None;
    target.trunk_row = trunk;
    target
}

fn with_row(mut cache: PrStateCache, pr: Option<PrLink>, ci: Option<WorktreeCi>) -> PrStateCache {
    let row = BranchRow {
        pr,
        ci,
        ci_sha: ci.map(|_| REMOTE_HEAD.to_owned()),
        unread: false,
    };
    cache
        .branches
        .entry(REPO.to_owned())
        .or_default()
        .insert(BRANCH.to_owned(), row);
    cache
}

fn branch_link(state: WorktreePrState, ci: Option<WorktreeCi>) -> PrLink {
    let mut link = branch_target(false).pr_link(state, 7, PrIdentity::default(), ci, None, None);
    link.ci_sha = ci.map(|_| "branch-ci".to_owned());
    link
}

fn branch_transitions(
    prior: &PrStateCache,
    next: &PrStateCache,
    trunk: bool,
) -> Vec<(&'static str, Map<String, Value>)> {
    branch_transitions_failing(prior, next, trunk, &[])
}

fn branch_transitions_failing(
    prior: &PrStateCache,
    next: &PrStateCache,
    trunk: bool,
    failed: &[&str],
) -> Vec<(&'static str, Map<String, Value>)> {
    let groups = group_targets(vec![super::target(PATH, "feature"), branch_target(trunk)]);
    let failed = failed.iter().map(|path| (*path).to_owned()).collect();
    super::super::transitions::transitions(prior, next, &groups, &failed)
}

/// The commit the forge's branch head sits at, which every `with_row` CI is read at.
const REMOTE_HEAD: &str = "remote-head";
const ON_BRANCH: &str = "/repo/on-branch";

/// `cache` with a checkout on `BRANCH` that read `link` and, without one, `ci` at its local
/// `head`.
fn on_branch(
    mut cache: PrStateCache,
    link: Option<PrLink>,
    ci: Option<WorktreeCi>,
    head: &str,
) -> PrStateCache {
    cache
        .path_repos
        .insert(ON_BRANCH.to_owned(), REPO.to_owned());
    cache
        .head_seen
        .insert(ON_BRANCH.to_owned(), head.to_owned());
    cache.target_seen.insert(
        ON_BRANCH.to_owned(),
        TargetStamp {
            branch: BRANCH.to_owned(),
            incarnation: None,
        },
    );
    if let Some(link) = link {
        cache.states.insert(ON_BRANCH.to_owned(), link);
    }
    if let Some(ci) = ci {
        cache.branch_ci.insert(ON_BRANCH.to_owned(), ci);
    }
    cache
}

/// Each signal's name and whether it came from the checkout (`path`) or the branch row.
type Sources = Vec<(&'static str, bool)>;

fn sources(signals: &[(&'static str, Map<String, Value>)]) -> Sources {
    signals
        .iter()
        .map(|(name, payload)| (*name, payload.contains_key("path")))
        .collect()
}

#[test]
fn branch_rows_emit_their_own_changes_without_a_path() {
    let pending = with_row(base_cache(), None, Some(WorktreeCi::Pending));
    let passed = with_row(base_cache(), None, Some(WorktreeCi::Passing));
    let signals = branch_transitions(&pending, &passed, false);
    assert_eq!(signal_names(&signals), vec!["ci.passed"]);
    assert_eq!(
        Value::Object(signals[0].1.clone()),
        json!({"branch": BRANCH, "repo": REPO})
    );

    let open = |ci| {
        with_row(
            base_cache(),
            Some(branch_link(WorktreePrState::Open, ci)),
            None,
        )
    };
    let signals = branch_transitions(
        &open(Some(WorktreeCi::Pending)),
        &open(Some(WorktreeCi::Failing)),
        false,
    );
    assert_eq!(signal_names(&signals), vec!["ci.failed"]);
    assert_eq!(
        Value::Object(signals[0].1.clone()),
        json!({
            "branch": BRANCH, "repo": REPO, "number": 7,
            "url": "https://github.com/org/repo/pull/7", "head": "branch-ci",
            "checks_url": "https://github.com/org/repo/commit/branch-ci/checks",
        })
    );
    let merged = with_row(
        base_cache(),
        Some(branch_link(
            WorktreePrState::Merged,
            Some(WorktreeCi::Pending),
        )),
        None,
    );
    let signals = branch_transitions(&open(Some(WorktreeCi::Pending)), &merged, false);
    assert_eq!(signal_names(&signals), vec!["pr.merged"]);
    assert!(!signals[0].1.contains_key("path"));
    assert_eq!(
        signal_names(&branch_transitions(&passed, &open(None), false)),
        vec!["pr.opened"]
    );

    // A first reading, and a prior row that only a failed lookup wrote, emit nothing.
    let mut failed_first = pending.clone();
    failed_first
        .branches
        .get_mut(REPO)
        .unwrap()
        .get_mut(BRANCH)
        .unwrap()
        .unread = true;
    for prior in [base_cache(), failed_first, passed.clone()] {
        assert!(branch_transitions(&prior, &passed, false).is_empty());
    }
}

/// A branch row's CI change fires once: from the row, unless a checkout on the branch emits
/// the same verdict at the same commit in this pass.
#[test]
fn a_branch_rows_ci_change_fires_once_whatever_checkout_sits_on_it() {
    let row = |ci| with_row(base_cache(), None, Some(ci));
    let (pending, passing) = (WorktreeCi::Pending, WorktreeCi::Passing);
    // The case, the checkout's CI before and after, its local head, the checkouts whose
    // reading failed, and each expected signal's source.
    type Case = (
        &'static str,
        Option<WorktreeCi>,
        WorktreeCi,
        &'static str,
        &'static [&'static str],
        Sources,
    );
    let cases: [Case; 4] = [
        // The root on a stale `main`: its local head's CI does not move.
        (
            "stale",
            Some(passing),
            passing,
            "local-head",
            &[],
            vec![("ci.passed", false)],
        ),
        // The checkout reads the same change at the same commit: it alone fires.
        (
            "agreeing",
            Some(pending),
            passing,
            REMOTE_HEAD,
            &[],
            vec![("ci.passed", true)],
        ),
        // The checkout's own change at another commit is its own signal.
        (
            "other commit",
            Some(pending),
            passing,
            "local-head",
            &[],
            vec![("ci.passed", true), ("ci.passed", false)],
        ),
        // A checkout whose reading failed this pass emits nothing, so it shadows nothing.
        (
            "failed",
            Some(pending),
            passing,
            REMOTE_HEAD,
            &[ON_BRANCH],
            vec![("ci.passed", false)],
        ),
    ];
    for (case, prior_ci, next_ci, head, failed, expected) in cases {
        let signals = branch_transitions_failing(
            &on_branch(row(pending), None, prior_ci, head),
            &on_branch(row(passing), None, Some(next_ci), head),
            false,
            failed,
        );
        assert_eq!(sources(&signals), expected, "{case}: {signals:?}");
    }

    // A checkout of another repository's branch of the same name is not the same change.
    let fork = |ci| {
        let mut cache = on_branch(row(ci), None, Some(ci), REMOTE_HEAD);
        cache
            .path_repos
            .insert(ON_BRANCH.to_owned(), "gh:github.com:org/fork".to_owned());
        cache
    };
    assert_eq!(
        sources(&branch_transitions(&fork(pending), &fork(passing), false)),
        vec![("ci.passed", true), ("ci.passed", false)]
    );

    // A row whose head commit is unknown (written by an older RimZ) proves no shadow: a double
    // signal is the lesser fault than a missed one.
    let unknown = |ci| {
        let mut cache = row(ci);
        cache
            .branches
            .get_mut(REPO)
            .unwrap()
            .get_mut(BRANCH)
            .unwrap()
            .ci_sha = None;
        on_branch(cache, None, Some(ci), REMOTE_HEAD)
    };
    assert_eq!(
        sources(&branch_transitions(
            &unknown(pending),
            &unknown(passing),
            false
        )),
        vec![("ci.passed", true), ("ci.passed", false)]
    );
}

/// The pull request variants: a checkout shadows the row's PR signal only when it emits it for
/// the same pull request, and the row's PR CI only at the same commit.
#[test]
fn a_branch_rows_pr_change_fires_once_whatever_checkout_sits_on_it() {
    let open = branch_link(WorktreePrState::Open, Some(WorktreeCi::Pending));
    let merged = branch_link(WorktreePrState::Merged, Some(WorktreeCi::Pending));
    let row = |link: &PrLink| with_row(base_cache(), Some(link.clone()), None);
    let mut other = merged.clone();
    other.number = Some(8);
    // The case, the checkout's link before and after, the checkouts whose reading failed, and
    // each expected signal's source.
    type Case<'a> = (
        &'static str,
        Option<&'a PrLink>,
        Option<&'a PrLink>,
        &'static [&'static str],
        Sources,
    );
    let cases: [Case; 4] = [
        ("stale", None, None, &[], vec![("pr.merged", false)]),
        (
            "agreeing",
            Some(&open),
            Some(&merged),
            &[],
            vec![("pr.merged", true)],
        ),
        (
            "failed",
            Some(&open),
            Some(&merged),
            &[ON_BRANCH],
            vec![("pr.merged", false)],
        ),
        (
            "other pull request",
            Some(&open),
            Some(&other),
            &[],
            vec![("pr.merged", true), ("pr.merged", false)],
        ),
    ];
    for (case, prior_link, next_link, failed, expected) in cases {
        let signals = branch_transitions_failing(
            &on_branch(row(&open), prior_link.cloned(), None, "local-head"),
            &on_branch(row(&merged), next_link.cloned(), None, "local-head"),
            false,
            failed,
        );
        assert_eq!(sources(&signals), expected, "{case}: {signals:?}");
    }

    // The pull request's CI: shadowed at the same commit, its own signal at another.
    let failing = branch_link(WorktreePrState::Open, Some(WorktreeCi::Failing));
    let mut elsewhere = failing.clone();
    elsewhere.ci_sha = Some("older-push".to_owned());
    for (case, checkout, expected) in [
        ("agreeing", &failing, vec![("ci.failed", true)]),
        (
            "other commit",
            &elsewhere,
            vec![("ci.failed", true), ("ci.failed", false)],
        ),
    ] {
        let signals = branch_transitions(
            &on_branch(row(&open), Some(open.clone()), None, "local-head"),
            &on_branch(row(&failing), Some(checkout.clone()), None, "local-head"),
            false,
        );
        assert_eq!(sources(&signals), expected, "{case}: {signals:?}");
    }
}

#[test]
fn a_trunk_branch_row_emits_ci_signals_only() {
    let prior = with_row(
        base_cache(),
        Some(branch_link(
            WorktreePrState::Open,
            Some(WorktreeCi::Pending),
        )),
        None,
    );
    let next = with_row(
        base_cache(),
        Some(branch_link(
            WorktreePrState::Merged,
            Some(WorktreeCi::Passing),
        )),
        None,
    );
    assert_eq!(
        signal_names(&branch_transitions(&prior, &next, false)),
        vec!["pr.merged", "ci.passed"]
    );
    assert_eq!(
        signal_names(&branch_transitions(&prior, &next, true)),
        vec!["ci.passed"]
    );
}

#[test]
fn a_branch_row_reads_once_per_pass_and_signals_only_after_a_successful_reading() {
    let mut target = super::gt_target("\0featx", "featx");
    target.branch_only = true;
    target.head_sha = None;
    let sequence: [(Option<&str>, &str, &[&str]); 4] = [
        (None, "success", &[]),
        (Some("[]"), "pending", &[]),
        (None, "success", &[]),
        (Some("[]"), "success", &["ci.passed"]),
    ];
    let mut prior = PrStateCache::default();
    for (pass, (open, status, expected)) in sequence.into_iter().enumerate() {
        let mut calls = Vec::new();
        let (next, signals) = gt_pass(&prior, vec![target.clone()], |args| {
            calls.push(args.join(" "));
            match args {
                ["pr", "list", ..] => open.map(str::to_owned),
                ["api", endpoint, "-R", GT_ORIGIN, "--no-input"]
                    if endpoint.ends_with("/status") =>
                {
                    Some(json!({"state": status}).to_string())
                }
                _ => None,
            }
        });
        assert_eq!(signal_names(&signals), expected.to_vec(), "pass {pass}");
        assert!(
            signals
                .iter()
                .all(|(_, payload)| !payload.contains_key("path"))
        );
        let statuses = calls.iter().filter(|call| call.contains("/status")).count();
        assert_eq!(
            statuses,
            usize::from(open.is_some()),
            "pass {pass}: {calls:?}"
        );
        assert_eq!(
            next.branches[GT_REPO]["featx"].unread,
            pass == 0,
            "pass {pass}: only a failed first lookup leaves the row unread"
        );
        prior = next;
    }
}

/// A branch row's CI read that errors is no reading: the row keeps its last successful one
/// (or stays unread before any), so the next good read emits only a change since then.
#[test]
fn a_branch_rows_failed_ci_read_is_no_reading() {
    let mut target = super::gt_target("\0featx", "featx");
    target.branch_only = true;
    target.head_sha = None;
    // Each pass's combined status (`None`: the read errors), its signals, and whether the
    // row is still unread.
    let sequence: [(Option<&str>, &[&str], bool); 5] = [
        (None, &[], true),
        (Some("success"), &[], false),
        (None, &[], false),
        (Some("success"), &[], false),
        (Some("failure"), &["ci.failed"], false),
    ];
    let mut prior = PrStateCache::default();
    for (pass, (status, expected, unread)) in sequence.into_iter().enumerate() {
        let mut statuses = 0;
        let (next, signals) = gt_pass(&prior, vec![target.clone()], |args| match args {
            ["pr", "list", ..] => Some("[]".to_owned()),
            ["api", endpoint, "-R", GT_ORIGIN, "--no-input"] if endpoint.ends_with("/status") => {
                statuses += 1;
                status.map(|state| json!({"state": state, "sha": "featx-head"}).to_string())
            }
            _ => None,
        });
        assert_eq!(statuses, 1, "pass {pass}");
        assert_eq!(signal_names(&signals), expected.to_vec(), "pass {pass}");
        let row = &next.branches[GT_REPO]["featx"];
        assert_eq!(row.unread, unread, "pass {pass}: {row:?}");
        assert_eq!(
            row.ci_sha.as_deref(),
            (pass > 0).then_some("featx-head"),
            "pass {pass}: {row:?}"
        );
        prior = next;
    }
}

/// A branch a signal task demands costs the same `gt` reads, endpoint by endpoint, as one a
/// condition demands, and both demanding it cost one read.
#[test]
fn signal_and_condition_demand_read_a_branch_alike_through_the_poll() {
    use crate::config::{TaskEntry, Tasks};

    let root = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(root.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "base",
    ]);
    git(&[
        "remote",
        "add",
        "origin",
        "git@gitea.example.test:org/repo.git",
    ]);
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let catalog = crate::StatePaths::class_path(
        &state.root,
        crate::disk::paths::Class::Records,
        "loop-instances.json",
    );
    std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
    let task = |signal: Option<&str>, when: Option<&str>| TaskEntry {
        root: root.path().to_owned(),
        signal: signal.map(str::to_owned),
        matches: signal.map(|_| BTreeMap::from([("branch".to_owned(), BRANCH.to_owned())])),
        // A row on a signal is a team binding's, the one writer of such a row.
        team: signal.map(|_| "binding#root".parse().unwrap()),
        when: when.map(|when| vec![when.to_owned()]),
        dir: when.map(|_| root.path().to_owned()),
        repeat: signal.is_some(),
        args: when.map(|_| vec!["true".to_owned()]).unwrap_or_default(),
        timeout: when.map(|_| "1m".to_owned()),
        ..TaskEntry::default()
    };
    let signal = ("signal".to_owned(), task(Some("ci.passed"), None));
    let condition = (
        "condition".to_owned(),
        task(None, Some(&format!("ci[{BRANCH}]=passed"))),
    );
    let mut reads = Vec::new();
    for tasks in [
        vec![signal.clone()],
        vec![condition.clone()],
        vec![signal, condition],
        Vec::new(),
    ] {
        std::fs::write(
            &catalog,
            serde_json::to_vec(&Tasks(BTreeMap::from_iter(tasks))).unwrap(),
        )
        .unwrap();
        let demand = crate::harness::schedule::probe::probe_demand(&runtime, Some(root.path()));
        let needed = vec![root.path().display().to_string()];
        let mut producer = super::super::super::ProducerRefreshState::default();
        let targets = build_targets(&demand, &needed, &DiffStatsCache::default(), &mut producer);
        let groups = group_targets(targets.targets);
        let (repo, group) = groups.first_key_value().unwrap();
        let mut calls = BTreeMap::<String, usize>::new();
        probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, _, args| {
            let (endpoint, answer) = match args {
                ["pr", "list", ..] => ("pr list", "[]".to_owned()),
                ["api", endpoint, "-R", GT_ORIGIN, "--no-input"]
                    if endpoint.ends_with("/status") =>
                {
                    (
                        "status",
                        json!({"state": "success", "sha": "head"}).to_string(),
                    )
                }
                _ => ("other", String::new()),
            };
            *calls.entry(endpoint.to_owned()).or_default() += 1;
            (endpoint != "other")
                .then_some(answer)
                .ok_or(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
        reads.push(calls);
    }
    assert_eq!(reads[0], reads[1], "a signal's branch costs a condition's");
    assert_eq!(
        reads[1], reads[2],
        "both demanding one branch cost one read"
    );
    let mut without = reads[3].clone();
    for endpoint in ["pr list", "status"] {
        *without.entry(endpoint.to_owned()).or_default() += 1;
    }
    assert_eq!(
        reads[0], without,
        "the demanded branch adds one all-states PR list and one status read to the room's own: \
         {reads:?}"
    );
}

/// One pass's target branch, open list (`None` fails it), PR detail, combined
/// status, and the signals it emits.
type GtPassSpec<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    &'a [&'a str],
);
type Signals = Vec<(&'static str, Map<String, Value>)>;

/// One Gitea pass over `targets` through the production probe, apply, and
/// transition steps, with `command` answering for `gt`.
fn gt_pass(
    prior: &PrStateCache,
    targets: Vec<Target>,
    mut command: impl FnMut(&[&str]) -> Option<String>,
) -> (PrStateCache, Signals) {
    let groups = group_targets(targets);
    let (repo, group) = groups.first_key_value().unwrap();
    let result = probe_gt_repo_group_with(repo, group, &prior.states, |_, program, args| {
        assert_eq!(program, "gt");
        command(args).ok_or(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    let failed = result.failed.clone();
    let mut next = prior.clone();
    apply_repo_probe(&mut next, prior, result, 3_000);
    let signals = super::super::transitions::transitions(prior, &next, &groups, &failed);
    (next, signals)
}

/// A cache in which every target was last read successfully, without a link.
fn gt_cache(targets: &[&Target]) -> PrStateCache {
    let mut cache = PrStateCache::default();
    cache.repos.insert(
        GT_REPO.to_owned(),
        RepoProbe {
            refreshed_at_ms: 2_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    for target in targets {
        cache
            .head_seen
            .insert(target.path.clone(), target.head_sha.clone().unwrap());
        cache
            .path_repos
            .insert(target.path.clone(), GT_REPO.to_owned());
        cache
            .target_seen
            .insert(target.path.clone(), target.stamp());
    }
    cache
}

fn production_transitions(
    prior: &PrStateCache,
    next: &PrStateCache,
) -> Vec<(&'static str, Map<String, Value>)> {
    let groups = group_targets(vec![super::target(PATH, "feature")]);
    super::super::transitions::transitions(prior, next, &groups, &BTreeSet::new())
}

/// Transitions for a pass in which the target's reading failed.
fn failed_transitions(
    prior: &PrStateCache,
    next: &PrStateCache,
) -> Vec<(&'static str, Map<String, Value>)> {
    let groups = group_targets(vec![super::target(PATH, "feature")]);
    let failed = BTreeSet::from([PATH.to_owned()]);
    super::super::transitions::transitions(prior, next, &groups, &failed)
}

fn signal_names(signals: &[(&'static str, Map<String, Value>)]) -> Vec<&'static str> {
    signals.iter().map(|(name, _)| *name).collect()
}

fn pr_cache(state: WorktreePrState, ci: Option<WorktreeCi>) -> PrStateCache {
    let mut cache = base_cache();
    cache.states.insert(
        PATH.to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("feature".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state,
            number: Some(42),
            url: Some("https://github.com/org/repo/pull/42".to_owned()),
            ci,
            ci_sha: ci.map(|_| "ci-2".to_owned()),
            merge_sha: (state == WorktreePrState::Merged).then(|| "merge-42".to_owned()),
        },
    );
    cache
}

fn base_cache() -> PrStateCache {
    PrStateCache {
        repos: BTreeMap::from([(
            REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 2_000,
                ok: true,
                consecutive_failures: 0,
                ..RepoProbe::default()
            },
        )]),
        head_seen: BTreeMap::from([(PATH.to_owned(), "head-2".to_owned())]),
        path_repos: BTreeMap::from([(PATH.to_owned(), REPO.to_owned())]),
        target_seen: BTreeMap::from([(
            PATH.to_owned(),
            TargetStamp {
                branch: "feature".to_owned(),
                incarnation: None,
            },
        )]),
        ..PrStateCache::default()
    }
}

#[test]
fn gt_open_pr_populates_base_and_fires_no_extra_transitions() {
    let target = super::gt_target(PATH, "feature");
    let open_json = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"open"}]"#;
    let status_json = r#"{"state":"success","sha":"head-2"}"#;

    // Prior cache has an already-open Gitea PR without OpenPrFacts (older shape).
    let mut prior = gt_cache(&[&target]);
    prior.states.insert(
        PATH.to_owned(),
        target.pr_link(
            WorktreePrState::Open,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("head-2".into()),
            None,
        ),
    );
    let (next, signals) = gt_pass(&prior, vec![target.clone()], |args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Some(open_json.to_owned());
        }
        Some(status_json.to_owned())
    });

    let link = &next.states[PATH];
    let open = link
        .open
        .as_ref()
        .expect("open Gitea PR carries OpenPrFacts");
    assert_eq!(open.base.as_deref(), Some("main"));
    assert!(open.head.is_empty(), "Gitea head stays empty");
    assert_eq!(open.behind_by, None);
    assert_eq!(open.mergeability, None);
    assert!(!open.auto_merge);
    assert_eq!(open.review, None);
    assert_eq!(open.queue, None);
    assert_eq!(link.current_mergeability(), None);
    assert_eq!(link.queue(), None);
    assert!(
        signals.is_empty(),
        "populating Gitea OpenPrFacts.base must fire no transition: {signals:?}"
    );
}
