use std::process::Command;
use std::sync::Arc;

use super::*;
use crate::sidebar::refresh::git_stats::{DiffStatsCache, DiffStatsCacheEntry};

mod signal_transitions;

fn produce_pr_states_with(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    pass: super::super::RefreshPass,
    state: &mut super::super::ProducerRefreshState,
    probe_group: impl Fn(&str, &RepoGroup, &BTreeMap<String, PrLink>) -> RepoGroupProbe
    + Send
    + Sync
    + 'static,
) -> PrStateCache {
    let probe_demand =
        crate::harness::schedule::probe::probe_demand(runtime, snapshot.project_root.as_deref());
    super::produce_pr_states_with(snapshot, runtime, pass, state, probe_demand, probe_group)
}

#[test]
fn stack_attachment_is_shared_and_carries_on_failure() {
    for cli in [ForgeCli::Gh, ForgeCli::Gt] {
        let mut own = target("/repo/own", "own");
        own.forge_cli = cli;
        own.trunk_ref = Some("origin/develop".to_owned());
        let terminal = target("/repo/closed", "closed");
        let group = repo_group(vec![own.clone(), terminal.clone()]);
        let raw = r#"[{"base":"develop","created_at":"2026-09-25T07:58:38Z","head":"lower","head_repo":"org/repo","number":522,"state":"open"},{"base":"lower","created_at":"2026-09-25T08:00:00Z","head":"own","head_repo":"org/repo","number":530,"state":"open"},{"base":"main","created_at":"2026-09-25T07:50:00Z","head":"develop","head_repo":"org/repo","number":500,"state":"open"}]"#;
        let closed = terminal.pr_link(
            WorktreePrState::Closed,
            500,
            PrIdentity::default(),
            None,
            None,
            None,
        );
        let (open, states) = match cli {
            ForgeCli::Gt => {
                let open = forge::parse_gt_open_prs(raw, "org/repo").unwrap();
                let states = assign_states(
                    &group.targets,
                    &forge::parse_gt_pr_list_links(raw, Some("org/repo")).unwrap(),
                    &open,
                    &BTreeMap::from([(terminal.path.clone(), closed)]),
                )
                .states;
                (open, states)
            }
            ForgeCli::Gh => {
                let response = forge::parse_github_bulk_response(true, r#"{"data":{"repository":{"facts0":{"nodes":[]},"facts1":{"nodes":[]},"open":{"nodes":[{"number":522,"headRefName":"lower","baseRefName":"develop","isCrossRepository":false},{"number":530,"headRefName":"own","baseRefName":"lower","isCrossRepository":false},{"number":500,"headRefName":"develop","baseRefName":"main","isCrossRepository":false}]},"pr0":{"nodes":[{"number":530,"state":"OPEN"}]},"pr1":{"nodes":[{"number":500,"state":"CLOSED"}]}}}}"#, 2, 0).unwrap();
                let open = response.open.clone().unwrap_or_default();
                let plan = GhQueryPlan {
                    query: String::new(),
                    include_open: true,
                    pr_targets: vec![0, 1],
                    oids: Vec::new(),
                };
                (
                    open,
                    project_github_group(&group, &[(plan, response)], &BTreeMap::new()).0,
                )
            }
        };
        let mut result = RepoGroupProbe {
            open: Some(open),
            repo_key: own.repo_key.clone(),
            targets: group.targets.clone(),
            states,
            branch_ci: BTreeMap::new(),
            branch_ci_sha: BTreeMap::new(),
            branch_heads: BTreeMap::new(),
            unread_ci: BTreeSet::new(),
            failed: BTreeSet::new(),
            failure_reason: None,
        };
        attach_stacks(&mut result);
        assert_eq!(
            result.states[&own.path]
                .stack
                .below
                .iter()
                .map(|p| p.number)
                .collect::<Vec<_>>(),
            [522]
        );
        assert_eq!(
            result.states[&own.path].stack.below[0].url,
            own.remote.pr_web_url(522)
        );
        assert!(result.states[&terminal.path].stack.is_empty());
        let mut failed = failed_repo_group_probe(&own.repo_key, &group, ProbeFailureReason::Error);
        attach_stacks(&mut failed);
        let prior = PrStateCache {
            states: result.states.clone(),
            ..PrStateCache::default()
        };
        let mut cache = prior.clone();
        apply_repo_probe(&mut cache, &prior, failed, 2_000);
        assert_eq!(
            cache.states[&own.path].stack,
            result.states[&own.path].stack
        );
        result.states.get_mut(&own.path).unwrap().state = WorktreePrState::Merged;
        attach_stacks(&mut result);
        assert!(result.states[&own.path].stack.is_empty());
    }
}

#[test]
fn stack_cache_loads_legacy_and_omits_empty_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pr-state.json");
    std::fs::write(
        &path,
        r#"{"states":{"/repo/a":{"state":"open","number":91}}}"#,
    )
    .unwrap();
    let mut cache = (*read_pr_state_cache(&path)).clone();
    let link = cache.states.remove("/repo/a").unwrap();
    assert!(link.stack.is_empty());
    assert!(serde_json::to_value(&link).unwrap().get("stack").is_none());
    let mut link = link;
    link.stack.below.push(crate::store::snapshot::StackPr {
        number: 90,
        url: None,
    });
    let loaded: PrLink = serde_json::from_value(serde_json::to_value(&link).unwrap()).unwrap();
    assert_eq!(loaded.stack.below[0].number, 90);
}

#[test]
fn failure_ttl_escalates_to_success_ttl_cap() {
    assert_eq!(pr_state_failure_ttl(0, PR_STATE_TTL), PR_STATE_RETRY_TTL);
    assert_eq!(pr_state_failure_ttl(1, PR_STATE_TTL), PR_STATE_RETRY_TTL);
    assert_eq!(
        pr_state_failure_ttl(2, PR_STATE_TTL),
        Duration::from_secs(60)
    );
    assert_eq!(
        pr_state_failure_ttl(3, PR_STATE_TTL),
        Duration::from_secs(120)
    );
    assert_eq!(
        pr_state_failure_ttl(4, PR_STATE_TTL),
        Duration::from_secs(240)
    );
    assert_eq!(pr_state_failure_ttl(5, PR_STATE_TTL), PR_STATE_TTL);
    assert_eq!(pr_state_failure_ttl(u32::MAX, PR_STATE_TTL), PR_STATE_TTL);
    assert_eq!(pr_state_failure_ttl(1, PR_STATE_HOT_TTL), PR_STATE_HOT_TTL);
}

#[test]
fn failure_counter_resets_on_success_and_saturates_on_failure() {
    let mut prior = RepoProbe {
        ok: false,
        consecutive_failures: 7,
        ..RepoProbe::default()
    };

    assert_eq!(next_consecutive_failures(Some(&prior), true), 0);
    assert_eq!(next_consecutive_failures(Some(&prior), false), 8);
    assert_eq!(next_consecutive_failures(None, false), 1);

    prior.consecutive_failures = u32::MAX;
    assert_eq!(next_consecutive_failures(Some(&prior), false), u32::MAX);
}

#[test]
fn repo_due_tracks_fresh_stale_nudge_uncached_and_failure_backoff() {
    let ttl = Duration::from_secs(20);
    let ttl_ms = ttl.as_millis() as u64;
    let probe = RepoProbe {
        refreshed_at_ms: 1_000,
        ok: true,
        consecutive_failures: 0,
        ..RepoProbe::default()
    };

    assert!(!repo_due(Some(&probe), ttl, 1_000 + ttl_ms, false, false));
    assert!(repo_due(Some(&probe), ttl, 1_001 + ttl_ms, false, false));
    assert!(repo_due(None, ttl, 1_000, false, false));
    assert!(repo_due(Some(&probe), ttl, 1_000, true, false));
    assert!(repo_due(Some(&probe), ttl, 1_000, false, true));

    let failed = RepoProbe {
        refreshed_at_ms: 1_000,
        ok: false,
        consecutive_failures: 1,
        ..RepoProbe::default()
    };
    assert!(!repo_due(Some(&failed), ttl, 1_000 + ttl_ms, false, false));
    assert!(repo_due(Some(&failed), ttl, 1_001 + ttl_ms, false, false));
}

#[test]
fn gt_assign_states_handles_open_terminal_transition_closed_and_absent() {
    let targets = vec![
        gt_target("/repo/open", "open"),
        gt_target("/repo/merged-terminal", "merged-terminal"),
        gt_target("/repo/merged-no-ci", "merged-no-ci"),
        gt_target("/repo/merged-pending", "merged-pending"),
        gt_target("/repo/merged-legacy", "merged-legacy"),
        gt_target("/repo/transition", "transition"),
        gt_target("/repo/closed", "closed"),
        gt_target("/repo/none", "none"),
    ];
    let mut open_map = BTreeMap::new();
    open_map.insert(
        "open".to_owned(),
        forge::PrCandidate {
            number: 91,
            state: WorktreePrState::Open,
            created_at: None,
            head_branch: None,
            cross_repo: None,
        },
    );
    let mut prior = BTreeMap::new();
    prior.insert(
        "/repo/merged-terminal".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-terminal".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(80),
            url: None,
            ci: Some(WorktreeCi::Failing),
            ci_sha: None,
            merge_sha: Some("terminal-sha".to_owned()),
        },
    );
    prior.insert(
        "/repo/merged-no-ci".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-no-ci".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(77),
            url: None,
            ci: None,
            ci_sha: None,
            merge_sha: Some("no-ci-sha".to_owned()),
        },
    );
    prior.insert(
        "/repo/merged-pending".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-pending".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(79),
            url: None,
            ci: Some(WorktreeCi::Pending),
            ci_sha: None,
            merge_sha: Some("pending-sha".to_owned()),
        },
    );
    prior.insert(
        "/repo/merged-legacy".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-legacy".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(78),
            url: None,
            ci: None,
            ci_sha: None,
            merge_sha: None,
        },
    );
    prior.insert(
        "/repo/transition".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("transition".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Open,
            number: Some(81),
            url: None,
            ci: Some(WorktreeCi::Pending),
            ci_sha: None,
            merge_sha: None,
        },
    );
    prior.insert(
        "/repo/closed".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("closed".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Closed,
            number: Some(82),
            url: None,
            ci: None,
            ci_sha: None,
            merge_sha: None,
        },
    );

    let assigned = assign_states(&targets, &open_map, &[], &prior);

    assert_eq!(
        assigned.states.get("/repo/open"),
        Some(&PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("open".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Open,
            number: Some(91),
            url: Some("https://gitea.example.test/org/repo/pulls/91".to_owned()),
            ci: None,
            ci_sha: None,
            merge_sha: None,
        })
    );
    assert_eq!(
        assigned.states.get("/repo/merged-terminal"),
        Some(&PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-terminal".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(80),
            url: Some("https://gitea.example.test/org/repo/pulls/80".to_owned()),
            ci: Some(WorktreeCi::Failing),
            ci_sha: None,
            merge_sha: Some("terminal-sha".to_owned()),
        })
    );
    assert_eq!(
        assigned.states.get("/repo/merged-no-ci"),
        Some(&PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("merged-no-ci".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Merged,
            number: Some(77),
            url: Some("https://gitea.example.test/org/repo/pulls/77".to_owned()),
            ci: None,
            ci_sha: None,
            merge_sha: Some("no-ci-sha".to_owned()),
        })
    );
    assert_eq!(
        assigned.states.get("/repo/closed"),
        Some(&PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("closed".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Closed,
            number: Some(82),
            url: Some("https://gitea.example.test/org/repo/pulls/82".to_owned()),
            ci: None,
            ci_sha: None,
            merge_sha: None,
        })
    );
    assert!(!assigned.states.contains_key("/repo/none"));
    assert_eq!(
        assigned
            .transitions
            .iter()
            .map(|(target, number)| (target.path.as_str(), *number))
            .collect::<Vec<_>>(),
        vec![
            ("/repo/merged-pending", Some(79)),
            ("/repo/merged-legacy", Some(78)),
            ("/repo/transition", Some(81)),
        ]
    );
}

#[test]
fn gt_assign_states_re_resolves_mismatched_and_legacy_branch_links() {
    let targets = vec![
        gt_target("/repo/matching", "feature"),
        gt_target("/repo/mismatched", "new-feature"),
        gt_target("/repo/legacy", "legacy-feature"),
    ];
    let prior = BTreeMap::from([
        (
            "/repo/matching".to_owned(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Closed,
                number: Some(40),
                url: None,
                ci: None,
                ci_sha: None,
                merge_sha: None,
            },
        ),
        (
            "/repo/mismatched".to_owned(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("old-feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Closed,
                number: Some(41),
                url: None,
                ci: None,
                ci_sha: None,
                merge_sha: None,
            },
        ),
        (
            "/repo/legacy".to_owned(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: None,
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Closed,
                number: Some(42),
                url: None,
                ci: None,
                ci_sha: None,
                merge_sha: None,
            },
        ),
    ]);

    let assigned = assign_states(&targets, &BTreeMap::new(), &[], &prior);

    assert_eq!(
        assigned
            .states
            .get("/repo/matching")
            .and_then(|link| link.branch.as_deref()),
        Some("feature")
    );
    assert_eq!(
        assigned
            .transitions
            .iter()
            .map(|(target, number)| (target.path.as_str(), *number))
            .collect::<Vec<_>>(),
        vec![("/repo/mismatched", None), ("/repo/legacy", None)]
    );
    assert_eq!(
        carry_prior_states(&targets, &prior)
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["/repo/matching"]
    );
}

#[test]
fn prior_links_do_not_cross_managed_worktree_incarnations() {
    let current_incarnation = jiff::Timestamp::from_second(2_000).unwrap();
    let prior_incarnation = jiff::Timestamp::from_second(1_000).unwrap();
    let mut current = gt_target("/repo/current", "feature");
    current.marker_created_at = Some(current_incarnation);
    let mut legacy = gt_target("/repo/legacy", "feature");
    legacy.marker_created_at = Some(current_incarnation);
    let prior = BTreeMap::from([
        (
            current.path.clone(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: Some(prior_incarnation),
                state: WorktreePrState::Merged,
                number: Some(40),
                url: None,
                ci: Some(WorktreeCi::Passing),
                ci_sha: None,
                merge_sha: Some("merge-40".to_owned()),
            },
        ),
        (
            legacy.path.clone(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Closed,
                number: Some(41),
                url: None,
                ci: None,
                ci_sha: None,
                merge_sha: None,
            },
        ),
    ]);
    let targets = [current, legacy];

    let assigned = assign_states(&targets, &BTreeMap::new(), &[], &prior);

    assert!(assigned.states.is_empty());
    assert_eq!(
        assigned
            .transitions
            .iter()
            .map(|(target, number)| (target.path.as_str(), *number))
            .collect::<Vec<_>>(),
        vec![("/repo/current", None), ("/repo/legacy", None)]
    );
    assert!(carry_prior_states(&targets, &prior).is_empty());
}

#[test]
fn terminal_pr_acceptance_uses_marker_time_with_fail_open_exemptions() {
    let marker_created_at = jiff::Timestamp::from_second(2_000).unwrap();
    let mut target = gt_target("/repo/feature", "feature");
    target.marker_created_at = Some(marker_created_at);

    assert!(!target.accepts_terminal_pr(40, Some(jiff::Timestamp::from_second(1_000).unwrap())));
    assert!(target.accepts_terminal_pr(40, Some(jiff::Timestamp::from_second(1_701).unwrap())));
    assert!(target.accepts_terminal_pr(40, None));

    target.from_pr = Some(40);
    assert!(target.accepts_terminal_pr(40, Some(jiff::Timestamp::from_second(1_000).unwrap())));

    target.from_pr = None;
    target.marker_created_at = None;
    assert!(target.accepts_terminal_pr(40, Some(jiff::Timestamp::from_second(1_000).unwrap())));
}

#[test]
fn trunk_targets_never_attach_pr_links() {
    let mut trunk = gt_target("/repo/main", "main");
    trunk.trunk = true;
    let prior = BTreeMap::from([(
        trunk.path.clone(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("main".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Open,
            number: Some(91),
            url: None,
            ci: Some(WorktreeCi::Passing),
            ci_sha: None,
            merge_sha: None,
        },
    )]);
    let open = BTreeMap::from([(
        "main".to_owned(),
        forge::PrCandidate {
            number: 92,
            state: WorktreePrState::Open,
            created_at: None,
            head_branch: None,
            cross_repo: None,
        },
    )]);

    let assigned = assign_states(std::slice::from_ref(&trunk), &open, &[], &prior);

    assert!(assigned.states.is_empty());
    assert!(assigned.transitions.is_empty());
    assert!(carry_prior_states(&[trunk], &prior).is_empty());
}

#[test]
fn github_query_plans_dedupe_heads_and_skip_trunk_pr_aliases() {
    let mut feature_a = target("/repo/a", "feature-a");
    feature_a.head_sha = Some("shared".to_owned());
    let mut feature_b = target("/repo/b", "feature-b");
    feature_b.head_sha = Some("shared".to_owned());
    let mut trunk = target("/repo/main", "main");
    trunk.trunk = true;
    trunk.head_sha = Some("trunk".to_owned());
    let group = repo_group(vec![feature_a, feature_b, trunk]);

    let plans = plan_github_queries(&group);

    assert_eq!(plans.len(), 1, "one plan means one gh invocation");
    assert_eq!(plans[0].pr_targets, [0, 1]);
    assert_eq!(plans[0].oids, ["shared", "trunk"]);
    assert_eq!(plans[0].query.matches("pullRequests(").count(), 5);
    assert_eq!(plans[0].query.matches(": object(").count(), 2);
    assert!(!plans[0].query.contains(r#"headRefName: "main""#));
}

#[test]
fn github_query_plans_chunk_at_the_alias_bound() {
    let target_count = GH_BULK_MAX_ALIASES / 2 + 1;
    let targets = (0..target_count)
        .map(|index| {
            let mut target = target(
                &format!("/repo/feature-{index}"),
                &format!("feature-{index}"),
            );
            target.head_sha = Some(format!("head-{index}"));
            target
        })
        .collect();
    let group = repo_group(targets);

    let plans = plan_github_queries(&group);

    assert_eq!(plans.len(), 2);
    assert_eq!(
        plans
            .iter()
            .map(|plan| plan.query.matches("pullRequests(").count()
                + plan.query.matches(": object(").count())
            .sum::<usize>(),
        target_count * 3 + 1
    );
    assert!(plans.iter().all(|plan| plan.pr_targets.len() * 2
        + plan.oids.len()
        + usize::from(plan.include_open)
        <= GH_BULK_MAX_ALIASES));
    assert!(plans[0].include_open);
    assert!(!plans[1].include_open);
    assert_eq!(plans[0].pr_targets.len(), 49);
    assert_eq!(plans[0].oids.len(), 1);
    assert_eq!(plans[1].pr_targets.len(), 2);
    assert_eq!(plans[1].oids.len(), 50);
    let mut trunk = target("/repo/main", "main");
    trunk.trunk = true;
    let trunk_plans = plan_github_queries(&repo_group(vec![trunk]));
    assert!(!trunk_plans[0].include_open);
    assert!(!trunk_plans[0].query.contains("open:"));
}

#[test]
fn github_projection_carries_only_owned_same_pr_settled_mergeability() {
    use crate::forge::pr_state::{OpenPrFacts, SettledMergeability};

    let target = target("/repo/open", "feature");
    let group = repo_group(vec![target.clone()]);
    let mut prior_link = target.pr_link(
        WorktreePrState::Open,
        42,
        PrIdentity::default(),
        None,
        None,
        None,
    );
    prior_link.open = Some(OpenPrFacts {
        head: "head-a".into(),
        base: Some("main".into()),
        behind_by: Some(1),
        mergeability: Some(SettledMergeability::Conflicting("head-a".into())),
        auto_merge: true,
        review: Some(crate::forge::pr_state::PrReview::Approved),
        queue: None,
    });
    let project = |prior_link: PrLink, state, mergeability| {
        let plan = plan_github_queries(&group).remove(0);
        let response = forge::GhBulkResponse {
            refs: BTreeMap::new(),
            ref_heads: BTreeMap::new(),
            open: None,
            prs: vec![Some(forge::GhBulkPr {
                open: Some(OpenPrFacts {
                    head: "head-b".into(),
                    base: Some("main".into()),
                    behind_by: Some(2),
                    mergeability,
                    auto_merge: false,
                    review: None,
                    queue: None,
                }),
                number: 42,
                state,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: None,
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            })],
            commits: vec![],
        };
        project_github_group(
            &group,
            &[(plan, response)],
            &BTreeMap::from([(target.path.clone(), prior_link)]),
        )
        .0
        .remove(&target.path)
        .unwrap()
    };
    let carried = project(prior_link.clone(), WorktreePrState::Open, None);
    assert!(
        carried.open.is_some(),
        "open PR facts must survive projection"
    );
    let carried = carried.open.unwrap();
    assert_eq!(
        carried.mergeability,
        Some(SettledMergeability::Conflicting("head-a".into()))
    );
    assert_eq!(carried.head, "head-b");
    assert_eq!(carried.behind_by, Some(2));
    assert_eq!(carried.review, None);
    assert!(!carried.auto_merge);

    for mismatched in [
        PrLink {
            number: Some(43),
            ..prior_link.clone()
        },
        PrLink {
            branch: Some("other".into()),
            ..prior_link.clone()
        },
        PrLink {
            incarnation: Some(jiff::Timestamp::from_second(1).unwrap()),
            ..prior_link.clone()
        },
    ] {
        assert_eq!(
            project(mismatched, WorktreePrState::Open, None)
                .open
                .unwrap()
                .mergeability,
            None
        );
    }
    let settled = Some(SettledMergeability::Mergeable("head-b".into()));
    assert_eq!(
        project(prior_link.clone(), WorktreePrState::Open, settled.clone())
            .open
            .unwrap()
            .mergeability,
        settled
    );
    assert!(
        project(prior_link, WorktreePrState::Merged, None)
            .open
            .is_none()
    );
}

#[test]
fn github_projection_refreshes_pr_and_branch_verdicts_from_one_response() {
    let mut targets = vec![
        target("/repo/open", "open"),
        target("/repo/merged-now-passing", "merged-now-passing"),
        target("/repo/merged-now-failing", "merged-now-failing"),
        target("/repo/closed", "closed"),
        target("/repo/no-pr", "no-pr"),
        target("/repo/main", "main"),
        target("/repo/merged-fallback", "merged-fallback"),
    ];
    for (index, target) in targets.iter_mut().enumerate() {
        target.head_sha = Some(format!("head-{index}"));
    }
    targets[5].trunk = true;
    let group = repo_group(targets);
    let mut plans = plan_github_queries(&group);
    assert_eq!(plans.len(), 1);
    let plan = plans.remove(0);
    let response = forge::GhBulkResponse {
        refs: BTreeMap::new(),
        ref_heads: BTreeMap::new(),
        open: None,
        prs: vec![
            Some(forge::GhBulkPr {
                open: None,
                number: 10,
                state: WorktreePrState::Open,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Pending),
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 11,
                state: WorktreePrState::Merged,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Failing),
                head_ci_sha: None,
                merge_sha: Some("merge-11".to_owned()),
                merge_ci: Some(WorktreeCi::Passing),
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 12,
                state: WorktreePrState::Merged,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Passing),
                head_ci_sha: None,
                merge_sha: Some("merge-12".to_owned()),
                merge_ci: Some(WorktreeCi::Failing),
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 13,
                state: WorktreePrState::Closed,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Failing),
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
            None,
            Some(forge::GhBulkPr {
                open: None,
                number: 14,
                state: WorktreePrState::Merged,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Passing),
                head_ci_sha: None,
                merge_sha: Some("merge-14".to_owned()),
                merge_ci: None,
            }),
        ],
        commits: vec![
            Some(WorktreeCi::Failing),
            Some(WorktreeCi::Failing),
            Some(WorktreeCi::Passing),
            Some(WorktreeCi::Passing),
            Some(WorktreeCi::Passing),
            Some(WorktreeCi::Pending),
            Some(WorktreeCi::Failing),
        ],
    };

    let (states, branch_ci, _) =
        project_github_group(&group, &[(plan, response)], &BTreeMap::new());

    assert_eq!(states["/repo/open"].ci, Some(WorktreeCi::Pending));
    assert_eq!(
        states["/repo/merged-now-passing"].ci,
        Some(WorktreeCi::Passing),
        "a prior failing verdict is replaced by the fresh merge rollup"
    );
    assert_eq!(
        states["/repo/merged-now-failing"].ci,
        Some(WorktreeCi::Failing),
        "a prior passing verdict is replaced by the fresh merge rollup"
    );
    assert_eq!(states["/repo/closed"].ci, None);
    assert_eq!(
        states["/repo/merged-fallback"].ci,
        Some(WorktreeCi::Passing)
    );
    assert_eq!(
        states["/repo/merged-fallback"].merge_sha.as_deref(),
        Some("merge-14")
    );
    assert!(!states.contains_key("/repo/no-pr"));
    assert!(!states.contains_key("/repo/main"));
    assert_eq!(
        branch_ci,
        BTreeMap::from([
            ("/repo/main".to_owned(), WorktreeCi::Pending),
            ("/repo/no-pr".to_owned(), WorktreeCi::Passing),
        ])
    );
}

#[test]
fn github_projection_rejects_terminal_prs_from_an_old_incarnation() {
    let marker_created_at = jiff::Timestamp::from_second(2_000).unwrap();
    let old_pr_created_at = jiff::Timestamp::from_second(1_000).unwrap();
    let mut rejected = target("/repo/rejected", "rejected");
    rejected.marker_created_at = Some(marker_created_at);
    let mut from_pr = target("/repo/from-pr", "from-pr");
    from_pr.marker_created_at = Some(marker_created_at);
    from_pr.from_pr = Some(11);
    let mut open = target("/repo/open", "open");
    open.marker_created_at = Some(marker_created_at);
    let markerless = target("/repo/markerless", "markerless");
    let group = repo_group(vec![rejected, from_pr, open, markerless]);
    let mut plans = plan_github_queries(&group);
    let plan = plans.remove(0);
    let response = forge::GhBulkResponse {
        refs: BTreeMap::new(),
        ref_heads: BTreeMap::new(),
        open: None,
        prs: vec![
            Some(forge::GhBulkPr {
                open: None,
                number: 10,
                state: WorktreePrState::Merged,
                created_at: Some(old_pr_created_at),
                head_branch: None,
                cross_repo: None,
                head_ci: None,
                head_ci_sha: None,
                merge_sha: Some("merge-10".to_owned()),
                merge_ci: Some(WorktreeCi::Passing),
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 11,
                state: WorktreePrState::Merged,
                created_at: Some(old_pr_created_at),
                head_branch: None,
                cross_repo: None,
                head_ci: None,
                head_ci_sha: None,
                merge_sha: Some("merge-11".to_owned()),
                merge_ci: Some(WorktreeCi::Passing),
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 12,
                state: WorktreePrState::Open,
                created_at: Some(old_pr_created_at),
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Pending),
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 13,
                state: WorktreePrState::Closed,
                created_at: Some(old_pr_created_at),
                head_branch: None,
                cross_repo: None,
                head_ci: None,
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
        ],
        commits: vec![Some(WorktreeCi::Failing); 4],
    };

    let (states, branch_ci, _) =
        project_github_group(&group, &[(plan, response)], &BTreeMap::new());

    assert!(!states.contains_key("/repo/rejected"));
    assert_eq!(branch_ci.get("/repo/rejected"), Some(&WorktreeCi::Failing));
    assert_eq!(states["/repo/from-pr"].incarnation, Some(marker_created_at));
    assert_eq!(states["/repo/open"].incarnation, Some(marker_created_at));
    assert_eq!(states["/repo/markerless"].incarnation, None);
}

#[test]
fn github_group_failure_carries_complete_prior_truth() {
    let group = repo_group(vec![
        target("/repo/merged", "merged"),
        target("/repo/no-pr", "no-pr"),
        target("/repo/queued", "queued"),
    ]);
    let queued = PrLink {
        open: Some(crate::forge::pr_state::OpenPrFacts {
            head: "head-a".into(),
            base: Some("main".into()),
            behind_by: None,
            mergeability: None,
            auto_merge: false,
            review: None,
            queue: Some(crate::forge::pr_state::PrQueueFact::Queued {
                at: "2026-10-03T13:00:00Z".into(),
            }),
        }),
        stack: Default::default(),
        branch: Some("queued".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(42),
        url: None,
        ci: None,
        ci_sha: None,
        merge_sha: None,
    };
    let prior = BTreeMap::from([
        ("/repo/queued".to_owned(), queued),
        (
            "/repo/merged".to_owned(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("merged".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Merged,
                number: Some(91),
                url: Some("https://github.com/org/repo/pull/91".to_owned()),
                ci: Some(WorktreeCi::Failing),
                ci_sha: None,
                merge_sha: Some("merge-sha".to_owned()),
            },
        ),
    ]);
    let prior_branch_ci = BTreeMap::from([("/repo/no-pr".to_owned(), WorktreeCi::Passing)]);

    let probe =
        failed_repo_group_probe("gh:github.com:org/repo", &group, ProbeFailureReason::Error);
    assert!(!probe.ok());
    let prior = PrStateCache {
        states: prior,
        branch_ci: prior_branch_ci,
        ..PrStateCache::default()
    };
    let mut cache = prior.clone();
    apply_repo_probe(&mut cache, &prior, probe, 2_000);

    assert_eq!(cache.states, prior.states);
    assert_eq!(cache.branch_ci, prior.branch_ci);
}

#[test]
fn target_assembly_reuses_origins_but_reads_head_fresh() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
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
        "https://github.com/org/first.git",
    ]);
    let mut paths = vec![repo.path().display().to_string()];
    for branch in ["one", "two"] {
        let path = repo.path().join(branch).display().to_string();
        git(&["worktree", "add", "-qb", branch, &path]);
        paths.push(path);
    }
    for root in paths.clone() {
        let nested = Path::new(&root).join("src/nested");
        std::fs::create_dir_all(&nested).unwrap();
        paths.push(nested.display().to_string());
    }
    let mut state = super::super::ProducerRefreshState::default();
    let mut counts = Vec::new();
    let mut assemble = || {
        let before = crate::proc::testkit::spawn_count();
        let targets = build_targets(
            &BTreeMap::new(),
            &paths,
            &DiffStatsCache::default(),
            &mut state,
        )
        .targets;
        counts.push(crate::proc::testkit::spawn_count() - before);
        targets
    };
    assert_eq!(assemble().len(), 6);
    assert_eq!(assemble().len(), 6);
    git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/org/second.git",
    ]);
    assert!(
        assemble()
            .iter()
            .all(|target| target.repo_slug.as_deref() == Some("org/second"))
    );
    git(&["switch", "-qc", "changed"]);
    assert_eq!(assemble()[0].branch, "changed");
    git(&["checkout", "-q", "--detach"]);
    assert_eq!(assemble().len(), 4);
    assert_eq!(
        counts,
        [1, 0, 1, 0, 0],
        "cold, warm, config change, branch change, detached HEAD"
    );
    let demand = BTreeMap::from_iter(
        paths[1..3]
            .iter()
            .map(|path| (path.clone(), BTreeSet::from(["feature/shared".to_owned()]))),
    );
    let targets = build_targets(&demand, &paths, &DiffStatsCache::default(), &mut state).targets;
    let branches = targets
        .iter()
        .filter(|target| target.branch_only)
        .collect::<Vec<_>>();
    assert_eq!(
        branches.len(),
        1,
        "one branch target per repository, without a local checkout"
    );
    assert_eq!(branches[0].branch, "feature/shared");
    assert!(!branches[0].trunk);
    assert!(branches[0].head_sha.is_none() && branches[0].marker_created_at.is_none());
}

#[test]
fn target_assembly_retries_failed_origin_reads() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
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
    git(&["remote", "add", "origin", "https://github.com/org/repo.git"]);
    let included = repo.path().join("included.config");
    git(&["config", "include.path", included.to_str().unwrap()]);
    std::fs::write(&included, "[invalid\n").unwrap();
    let paths = vec![repo.path().display().to_string()];
    let mut state = super::super::ProducerRefreshState::default();
    assert!(
        build_targets(
            &BTreeMap::new(),
            &paths,
            &DiffStatsCache::default(),
            &mut state
        )
        .targets
        .is_empty()
    );
    // Repair the transient failure without changing the memo's config identity.
    std::fs::write(&included, "").unwrap();
    assert_eq!(
        build_targets(
            &BTreeMap::new(),
            &paths,
            &DiffStatsCache::default(),
            &mut state
        )
        .targets
        .len(),
        1,
        "failed origin reads must be retried without a config stamp change"
    );
    git(&["remote", "remove", "origin"]);
    let before = crate::proc::testkit::spawn_count();
    assert!(
        build_targets(
            &BTreeMap::new(),
            &paths,
            &DiffStatsCache::default(),
            &mut state
        )
        .targets
        .is_empty()
    );
    assert!(
        build_targets(
            &BTreeMap::new(),
            &paths,
            &DiffStatsCache::default(),
            &mut state
        )
        .targets
        .is_empty()
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - before,
        1,
        "a definitive missing origin is memoized"
    );
}

#[test]
fn retryable_discovery_keeps_prior_truth_and_backs_off_on_the_fast_path() {
    const REPO: &str = "gh:github.com:org/repo";
    let repo = git_checkout("https://github.com/org/repo.git");
    let path = repo.path().display().to_string();
    let needed = vec![path.clone()];
    let included = repo.path().join("included.config");
    git_in(
        repo.path(),
        &["config", "include.path", included.to_str().unwrap()],
    );
    let diff = DiffStatsCache {
        entries: BTreeMap::from([(
            path.clone(),
            DiffStatsCacheEntry {
                head_sha: Some("new".to_owned()),
                ..DiffStatsCacheEntry::default()
            },
        )]),
    };
    let link = target(&path, "feature").pr_link(
        WorktreePrState::Open,
        7,
        PrIdentity::default(),
        None,
        None,
        None,
    );
    let bound = PrStateCache {
        states: BTreeMap::from([(path.clone(), link.clone())]),
        head_seen: BTreeMap::from([(path.clone(), "old".to_owned())]),
        path_repos: BTreeMap::from([(path.clone(), REPO.to_owned())]),
        repos: BTreeMap::from([(REPO.to_owned(), RepoProbe::default())]),
        ..PrStateCache::default()
    };
    let now = 1_000;
    let retry_ms = PR_STATE_RETRY_TTL.as_millis() as u64;
    for prior in [bound, PrStateCache::default()] {
        let first_sight = prior.states.is_empty();
        std::fs::write(&included, "[invalid\n").unwrap();
        let mut state = super::super::ProducerRefreshState::default();
        let discovered = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
        let groups = group_targets(discovered.targets);
        let retry = |cache: &PrStateCache, now| {
            DiscoveryRetry::new(
                cache,
                &discovered.retryable,
                &BTreeMap::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                now,
            )
        };
        let paths = current_target_paths(&groups);
        let (cache, _) = probe_due_repos(
            &groups,
            &BTreeSet::new(),
            &retry(&prior, now),
            &prior,
            &needed,
            &diff,
            now,
        );

        assert_eq!(cache.path_repos.get(&path), prior.path_repos.get(&path));
        assert_eq!(cache.states, prior.states);
        assert_eq!(cache.head_seen, prior.head_seen);
        assert_eq!(cache.repos.contains_key(REPO), !first_sight);
        let entry = &cache.discovery_failures[&path];
        assert_eq!(
            (entry.ok, entry.refreshed_at_ms, entry.consecutive_failures),
            (false, now, 1)
        );
        let fast = |now| {
            cached_due_repo_keys(
                &BTreeMap::new(),
                &cache,
                &needed,
                &diff,
                &BTreeSet::new(),
                &BTreeSet::new(),
                now,
            )
        };
        assert_eq!(fast(now + retry_ms), Some(BTreeSet::new()));
        assert_eq!(fast(now + retry_ms + 1), None);
        assert!(
            !needs_target_reconcile(&cache, &needed, &diff, &paths, &retry(&cache, now + 1)),
            "a failing path must not rewrite the record before its retry is due"
        );
        let (bumped, _) = probe_due_repos(
            &groups,
            &BTreeSet::new(),
            &retry(&cache, now + retry_ms + 1),
            &cache,
            &needed,
            &diff,
            now + retry_ms + 1,
        );
        assert_eq!(bumped.discovery_failures[&path].consecutive_failures, 2);

        std::fs::write(&included, "").unwrap();
        let discovered = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
        assert!(discovered.retryable.is_empty());
        let groups = group_targets(discovered.targets);
        let paths = current_target_paths(&groups);
        let retry = DiscoveryRetry::default();
        assert!(needs_target_reconcile(
            &bumped, &needed, &diff, &paths, &retry
        ));
        let (repaired, _) = probe_due_repos(
            &groups,
            &BTreeSet::new(),
            &retry,
            &bumped,
            &needed,
            &diff,
            now + retry_ms + 2,
        );
        assert!(repaired.discovery_failures.is_empty());
        assert_eq!(
            groups[REPO].targets[0].path, path,
            "the repaired checkout rebinds to its repository"
        );
        assert_eq!(repaired.states, prior.states);
    }
}

#[test]
fn definitive_discovery_absences_stay_unsupported() {
    let detached = git_checkout("https://github.com/org/repo.git");
    git_in(detached.path(), &["checkout", "-q", "--detach"]);
    let unsupported = git_checkout("https://forge.example.test/org/repo.git");
    let needed = [&detached, &unsupported].map(|repo| repo.path().display().to_string());
    let discovered = build_targets(
        &BTreeMap::new(),
        &needed,
        &DiffStatsCache::default(),
        &mut super::super::ProducerRefreshState::default(),
    );
    assert!(discovered.targets.is_empty() && discovered.retryable.is_empty());
    assert_eq!(
        discovered.detached,
        BTreeSet::from([needed[0].clone()]),
        "only the detached checkout is marked detached"
    );

    let mut cache = reconcile_target_bookkeeping(
        PrStateCache::default(),
        &needed,
        &DiffStatsCache::default(),
        &BTreeSet::new(),
        &DiscoveryRetry::new(
            &PrStateCache::default(),
            &discovered.retryable,
            &BTreeMap::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000,
        ),
        1_000,
    );
    for path in &needed {
        assert_eq!(cache.path_repos[path], UNSUPPORTED_REPO_KEY);
    }
    assert!(cache.discovery_failures.is_empty());
    mark_detached(&mut cache, &discovered.detached);
    assert_eq!(cache.detached, discovered.detached);
    // A path that leaves detached HEAD, or that no longer maps to no forge, loses the mark.
    cache.path_repos.insert(needed[0].clone(), "repo".into());
    mark_detached(&mut cache, &discovered.detached);
    assert!(cache.detached.is_empty());
}

#[test]
fn mid_rebase_checkout_discovers_rebasing_branch_and_keeps_pr_continuity() {
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().display().to_string();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "test"],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    ] {
        git_in(repo.path(), args);
    }
    std::fs::write(repo.path().join("conflict.txt"), "base\n").unwrap();
    git_in(repo.path(), &["add", "conflict.txt"]);
    git_in(repo.path(), &["commit", "-qm", "base"]);

    git_in(repo.path(), &["switch", "-qc", "feat/rebase-pr"]);
    std::fs::write(repo.path().join("conflict.txt"), "feature\n").unwrap();
    git_in(repo.path(), &["commit", "-aqm", "feature"]);

    git_in(repo.path(), &["switch", "-q", "main"]);
    std::fs::write(repo.path().join("conflict.txt"), "main\n").unwrap();
    git_in(repo.path(), &["commit", "-aqm", "main"]);
    let main_sha = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();

    git_in(repo.path(), &["switch", "-q", "feat/rebase-pr"]);
    let mut state = super::super::ProducerRefreshState::default();
    let needed = [path.clone()];
    let before = build_targets(
        &BTreeMap::new(),
        &needed,
        &DiffStatsCache::default(),
        &mut state,
    );
    assert_eq!(before.targets.len(), 1);
    assert_eq!(before.targets[0].branch, "feat/rebase-pr");
    let prior_link = before.targets[0].pr_link(
        WorktreePrState::Open,
        42,
        PrIdentity::default(),
        Some(WorktreeCi::Passing),
        Some("remote-head".into()),
        None,
    );

    // Pause default merge rebase on conflict: HEAD is now detached at main's commit.
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rebase", "main"])
            .status()
            .unwrap()
            .success()
    );
    let diff = DiffStatsCache {
        entries: BTreeMap::from([(
            path.clone(),
            DiffStatsCacheEntry {
                trunk: Some("main".into()),
                branch: Some("feat/rebase-pr".into()),
                head_sha: Some(main_sha.clone()),
                merge_base: Some(main_sha.clone()),
                merge_in_progress: Some(true),
                ..DiffStatsCacheEntry::default()
            },
        )]),
    };
    let spawns_before = crate::proc::testkit::spawn_count();
    let mid_merge = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
    assert_eq!(
        crate::proc::testkit::spawn_count() - spawns_before,
        0,
        "mid-rebase discovery with warm origin needs no git subprocess"
    );
    assert!(mid_merge.detached.is_empty());
    assert!(mid_merge.retryable.is_empty());
    assert_eq!(mid_merge.targets.len(), 1);
    assert_eq!(mid_merge.targets[0].branch, "feat/rebase-pr");
    assert_eq!(
        mid_merge.targets[0].head_sha.as_deref(),
        Some(main_sha.as_str())
    );
    assert!(mid_merge.targets[0].inherited_head);
    assert!(
        mid_merge.targets[0].owns_link(&prior_link),
        "entering rebase preserves PR link ownership"
    );
    // Trunk HEAD SHA mid-rebase does not hide the branch's open PR.
    let open_map = BTreeMap::from([(
        "feat/rebase-pr".to_owned(),
        forge::PrCandidate {
            number: 42,
            state: WorktreePrState::Open,
            created_at: None,
            head_branch: None,
            cross_repo: None,
        },
    )]);
    let assigned = assign_states(
        &mid_merge.targets,
        &open_map,
        &[],
        &BTreeMap::from([(path.clone(), prior_link.clone())]),
    );
    assert_eq!(
        assigned.states.get(&path).and_then(|link| link.number),
        Some(42)
    );
    assert_eq!(
        assigned.states.get(&path).map(|link| link.state),
        Some(WorktreePrState::Open)
    );
    git_in(repo.path(), &["rebase", "--abort"]);

    // `--apply` rebase paused on conflict resolves from `rebase-apply/head-name`.
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rebase", "--apply", "main"])
            .status()
            .unwrap()
            .success()
    );
    let mid_apply = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
    assert!(mid_apply.detached.is_empty());
    assert!(mid_apply.retryable.is_empty());
    assert_eq!(mid_apply.targets.len(), 1);
    assert_eq!(mid_apply.targets[0].branch, "feat/rebase-pr");
    git_in(repo.path(), &["rebase", "--abort"]);

    // Linked worktree paused mid-rebase resolves from its per-worktree gitdir.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt = wt_parent.path().join("wt");
    let wt_path = wt.display().to_string();
    git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt/rebase",
            &wt_path,
            "feat/rebase-pr",
        ],
    );
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["rebase", "main"])
            .status()
            .unwrap()
            .success()
    );
    let mid_wt = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&wt_path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert!(mid_wt.detached.is_empty());
    assert!(mid_wt.retryable.is_empty());
    assert_eq!(mid_wt.targets.len(), 1);
    assert_eq!(mid_wt.targets[0].branch, "wt/rebase");

    // Rebase started from detached HEAD stays Detached.
    git_in(
        repo.path(),
        &["checkout", "-q", "--detach", "feat/rebase-pr"],
    );
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rebase", "main"])
            .status()
            .unwrap()
            .success()
    );
    let detached_rebase = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
    assert!(detached_rebase.targets.is_empty());
    assert!(detached_rebase.retryable.is_empty());
    assert_eq!(detached_rebase.detached, BTreeSet::from([path.clone()]));

    // Unreadable `rebase-merge/head-name` (EISDIR) is RetryableDiscovery, not Detached.
    let head_name = repo.path().join(".git/rebase-merge/head-name");
    std::fs::remove_file(&head_name).unwrap();
    std::fs::create_dir(&head_name).unwrap();
    let unreadable = build_targets(&BTreeMap::new(), &needed, &diff, &mut state);
    assert!(unreadable.targets.is_empty());
    assert!(unreadable.detached.is_empty());
    assert_eq!(unreadable.retryable, BTreeSet::from([path]));
}

#[test]
fn mid_rebase_reftable_checkout_discovers_rebasing_branch() {
    let repo = tempfile::tempdir().unwrap();
    let init = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["init", "-q", "--ref-format=reftable", "-b", "main"])
        .status()
        .unwrap();
    if !init.success() {
        return;
    }
    let path = repo.path().display().to_string();
    for args in [
        &["config", "user.name", "test"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    ] {
        git_in(repo.path(), args);
    }
    std::fs::write(repo.path().join("conflict.txt"), "base\n").unwrap();
    git_in(repo.path(), &["add", "conflict.txt"]);
    git_in(repo.path(), &["commit", "-qm", "base"]);

    git_in(repo.path(), &["switch", "-qc", "feat/reftable-rebase"]);
    std::fs::write(repo.path().join("conflict.txt"), "feature\n").unwrap();
    git_in(repo.path(), &["commit", "-aqm", "feature"]);

    git_in(repo.path(), &["switch", "-q", "main"]);
    std::fs::write(repo.path().join("conflict.txt"), "main\n").unwrap();
    git_in(repo.path(), &["commit", "-aqm", "main"]);

    git_in(repo.path(), &["switch", "-q", "feat/reftable-rebase"]);
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rebase", "main"])
            .status()
            .unwrap()
            .success()
    );

    let mut state = super::super::ProducerRefreshState::default();
    let discovered = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert!(discovered.detached.is_empty());
    assert!(discovered.retryable.is_empty());
    assert_eq!(discovered.targets.len(), 1);
    assert_eq!(discovered.targets[0].branch, "feat/reftable-rebase");
}

#[test]
fn an_unborn_branch_is_a_target_that_drops_the_old_branchs_link() {
    let unborn = tempfile::tempdir().unwrap();
    git_in(unborn.path(), &["init", "-q", "-b", "fresh"]);
    git_in(
        unborn.path(),
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    let orphan = git_checkout("https://github.com/org/repo.git");
    let orphan_path = orphan.path().display().to_string();
    let prior = PrStateCache {
        states: BTreeMap::from([(
            orphan_path.clone(),
            target(&orphan_path, "feature").pr_link(
                WorktreePrState::Open,
                7,
                PrIdentity::default(),
                None,
                None,
                None,
            ),
        )]),
        ..PrStateCache::default()
    };
    git_in(orphan.path(), &["switch", "-q", "--orphan", "fresh"]);
    let needed = [&unborn, &orphan].map(|repo| repo.path().display().to_string());
    let discovered = build_targets(
        &BTreeMap::new(),
        &needed,
        &DiffStatsCache::default(),
        &mut super::super::ProducerRefreshState::default(),
    );

    assert!(discovered.retryable.is_empty());
    let branches = discovered
        .targets
        .iter()
        .map(|target| (target.path.clone(), target.branch.clone()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        branches,
        needed.map(|path| (path, "fresh".to_owned())).into()
    );
    // Even a failed reading republishes only a link the target owns.
    let group = repo_group(discovered.targets);
    let mut cache = prior.clone();
    let probe =
        failed_repo_group_probe("gh:github.com:org/repo", &group, ProbeFailureReason::Error);
    apply_repo_probe(&mut cache, &prior, probe, 2_000);
    assert!(cache.states.is_empty());
}

#[test]
fn an_unreadable_head_is_a_retryable_discovery_failure() {
    let repo = git_checkout("https://github.com/org/repo.git");
    std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").unwrap();
    let path = repo.path().display().to_string();
    let discovered = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut super::super::ProducerRefreshState::default(),
    );
    assert!(discovered.targets.is_empty());
    assert_eq!(discovered.retryable, BTreeSet::from([path]));
}

/// A checkout on branch `feature` with one commit and `origin` at `url`.
fn git_checkout(url: &str) -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &["remote", "add", "origin", url],
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ],
    ] {
        git_in(repo.path(), args);
    }
    repo
}

fn git_in(repo: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap()
            .success(),
        "git {args:?}"
    );
}

#[test]
fn origin_memo_keeps_only_the_repositories_the_last_pass_reached() {
    let repos =
        [0, 1].map(|index| git_checkout(&format!("https://github.com/org/repo{index}.git")));
    let paths = repos
        .iter()
        .map(|repo| repo.path().display().to_string())
        .collect::<Vec<_>>();
    let mut state = super::super::ProducerRefreshState::default();
    let mut assemble = |needed: &[String]| {
        build_targets(
            &BTreeMap::new(),
            needed,
            &DiffStatsCache::default(),
            &mut state,
        )
        .targets
        .len()
    };
    assert_eq!(assemble(&paths), 2);
    assert_eq!(assemble(&paths[..1]), 1);
    assert_eq!(
        state.pr_origins.keys().cloned().collect::<Vec<_>>(),
        vec![repos[0].path().join(".git").canonicalize().unwrap()]
    );
}

#[test]
fn target_assembly_falls_back_for_symbolic_branch_refs() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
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
    git(&["remote", "add", "origin", "https://github.com/org/repo.git"]);
    git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/alias"]);
    let paths = vec![repo.path().display().to_string()];
    let targets = build_targets(
        &BTreeMap::new(),
        &paths,
        &DiffStatsCache::default(),
        &mut super::super::ProducerRefreshState::default(),
    )
    .targets;
    assert_eq!(
        targets.len(),
        1,
        "unresolved local refs must fall back to Git"
    );
    assert_eq!(targets[0].branch, "main");
}

#[test]
fn build_targets_marks_main_and_the_resolved_trunk() {
    let mut state = super::super::ProducerRefreshState::default();
    let mut build_targets = |needed: &[String], diff: &DiffStatsCache| {
        super::build_targets(&BTreeMap::new(), needed, diff, &mut state).targets
    };
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    if !git(&["init", "-q", "-b", "main"]) {
        return;
    }
    assert!(git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:org/repo.git"
    ]));
    assert!(git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "base"
    ]));
    let path = repo.path().display().to_string();

    let targets = build_targets(std::slice::from_ref(&path), &DiffStatsCache::default());
    assert_eq!(targets.len(), 1);
    assert!(targets[0].trunk);

    let mut develop_trunk = DiffStatsCache::default();
    develop_trunk.entries.insert(
        path.clone(),
        DiffStatsCacheEntry {
            trunk: Some("develop".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );
    let targets = build_targets(std::slice::from_ref(&path), &develop_trunk);
    assert_eq!(targets.len(), 1);
    assert!(!targets[0].trunk);

    assert!(git(&["checkout", "-q", "-b", "feature"]));
    let marker_created_at = jiff::Timestamp::from_second(2_000).unwrap();
    let marker = crate::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 1,
        name: "feature".to_owned(),
        branch: "feature".to_owned(),
        base_branch: Some("main".to_owned()),
        from_pr: Some(91),
        base_ref: super::super::git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap(),
        repo_root: repo.path().to_path_buf(),
        worktree_path: repo.path().to_path_buf(),
        created_at: marker_created_at,
        pr_head: None,
    };
    std::fs::write(
        repo.path().join(".git/rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let targets = build_targets(std::slice::from_ref(&path), &DiffStatsCache::default());
    assert_eq!(targets.len(), 1);
    assert!(!targets[0].trunk);
    assert_eq!(targets[0].marker_created_at, Some(marker_created_at));
    assert_eq!(targets[0].from_pr, Some(91));

    let mut diff_cache = DiffStatsCache::default();
    diff_cache.entries.insert(
        path.clone(),
        DiffStatsCacheEntry {
            trunk: Some("origin/feature".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );
    let targets = build_targets(std::slice::from_ref(&path), &diff_cache);
    assert_eq!(targets.len(), 1);
    assert!(targets[0].trunk);
    assert!(
        targets[0].inherited_head,
        "live HEAD at creation commit is inherited even when diff-stats omits head_sha"
    );

    std::fs::remove_file(repo.path().join(".git/rimz-worktree.json")).unwrap();
    diff_cache.entries.get_mut(&path).unwrap().merge_base = Some(marker.base_ref.clone());
    let targets = build_targets(std::slice::from_ref(&path), &diff_cache);
    assert!(
        targets[0].inherited_head,
        "trunk ancestor without marker is inherited"
    );

    assert!(git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-qm",
        "own"
    ]));
    assert!(!build_targets(std::slice::from_ref(&path), &diff_cache)[0].inherited_head);

    assert!(git(&["checkout", "-q", "--orphan", "unborn"]));
    diff_cache.entries.get_mut(&path).unwrap().head_sha = None;
    assert!(!build_targets(&[path], &diff_cache)[0].inherited_head);
}

#[test]
fn gt_detail_args_carry_cached_pr_numbers_origin_url_and_no_input() {
    let mut calls = 0;
    let _ = probe_gt_detail_with(
        &gt_target("/repo", "feature"),
        "org/repo",
        42,
        |_, program, args| {
            calls += 1;
            assert_eq!(program, "gt");
            assert_eq!(
                args,
                [
                    "api",
                    "repos/org/repo/pulls/42",
                    "-R",
                    "git@gitea.example.test:org/repo.git",
                    "--no-input",
                ]
            );
            Err(GtCommandErr::Failed(ProbeFailureReason::Error))
        },
    );
    assert_eq!(calls, 1);
}

#[test]
fn gt_repo_group_lists_against_the_credential_free_origin_url() {
    let mut target = gt_target("/repo/local", "feature");
    target.remote =
        forge::RemoteRepo::parse("https://user:secret@gitea.example.test/org/repo.git").unwrap();
    let groups = group_targets(vec![target]);
    let (repo, group) = groups.first_key_value().unwrap();
    let mut lists = Vec::new();
    let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, program, args| {
        if args.starts_with(&["pr", "list"]) {
            lists.push((program.to_owned(), args.join(" ")));
            return Ok("[]".to_owned());
        }
        Ok(r#"{"state":"pending","sha":"sha","total_count":0,"statuses":null}"#.to_owned())
    });
    assert!(result.ok());
    assert_eq!(
        lists,
        [(
            "gt".to_owned(),
            "pr list --state open --limit 500 --json number,state,head,head_repo,base,created_at -R https://gitea.example.test/org/repo.git --no-input".to_owned(),
        )]
    );
}

#[test]
fn repo_cache_keys_stay_stable() {
    let gh = forge::RemoteRepo::parse("https://GitHub.com/org/repo.git").unwrap();
    let gt = forge::RemoteRepo::parse("git@gitea.example.test:org/repo.git").unwrap();

    assert_eq!(gh.repo_key(ForgeCli::Gh), "gh:github.com:org/repo");
    assert_eq!(gt.repo_key(ForgeCli::Gt), "gt:gitea.example.test:org/repo");
}

#[test]
fn legacy_cache_defaults_and_leaves_repos_due() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pr-state.json");
    std::fs::write(
        &path,
        r#"{
            "refreshed_at_ms": 1000,
            "ok": true,
            "consecutive_failures": 0,
            "states": {"/repo/a": "open"}
        }"#,
    )
    .unwrap();
    let cache = read_pr_state_cache(&path);
    let groups = group_targets(vec![target("/repo/a", "a")]);

    assert!(cache.states.is_empty());
    assert!(cache.branch_ci.is_empty());
    assert!(cache.repos.is_empty());
    assert!(cache.head_seen.is_empty());
    assert!(
        due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            1_000
        )
        .contains("gh:github.com:org/repo")
    );
}

#[test]
fn branch_ci_cache_round_trips_and_defaults_for_old_files() {
    let cache = PrStateCache {
        branches: BTreeMap::from([(
            "repo".to_owned(),
            BTreeMap::from([(
                "feature".to_owned(),
                BranchRow {
                    pr: None,
                    ci: Some(WorktreeCi::Passing),
                    ci_sha: None,
                    unread: false,
                },
            )]),
        )]),
        branch_ci: BTreeMap::from([("/repo/main".to_owned(), WorktreeCi::Passing)]),
        ..PrStateCache::default()
    };
    let encoded = serde_json::to_vec(&cache).unwrap();
    let decoded: PrStateCache = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded.branch_ci, cache.branch_ci);
    assert_eq!(decoded.branches, cache.branches);

    let prior: PrStateCache = serde_json::from_str(r#"{"branch_ci":{},"head_seen":{"/scope":"sha"},"path_repos":{"/scope":"repo"},"repos":{"repo":{"refreshed_at_ms":1000}}}"#).unwrap();
    assert!(prior.branches.is_empty());
    assert_eq!(prior.path_repos["/scope"], "repo");
    assert_eq!(prior.head_seen["/scope"], "sha");
    assert!(prior.repos.contains_key("repo"));

    let old: PrStateCache = serde_json::from_str(r#"{"states":{},"repos":{}}"#).unwrap();
    assert!(old.branch_ci.is_empty());
}

#[test]
fn old_unsupported_cache_reclassifies_trunk_without_waiting_for_ttl() {
    let cache: PrStateCache = serde_json::from_str(
        r#"{
            "states": {},
            "repos": {"<unsupported>": {"refreshed_at_ms": 999999, "ok": true}},
            "head_seen": {"/repo/main": "sha"},
            "path_repos": {"/repo/main": "<unsupported>"}
        }"#,
    )
    .unwrap();
    let needed = vec!["/repo/main".to_owned()];
    let mut diff = DiffStatsCache::default();
    diff.entries.insert(
        needed[0].clone(),
        DiffStatsCacheEntry {
            branch: Some("main".to_owned()),
            trunk: Some("origin/main".to_owned()),
            head_sha: Some("sha".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );

    assert!(!cache.path_repos.contains_key(&needed[0]));
    assert!(!cache.repos.contains_key(UNSUPPORTED_REPO_KEY));
    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000,
        )
        .is_none(),
        "the missing classification forces target assembly immediately"
    );
}

#[test]
fn legacy_pr_link_defaults_new_fields_to_unknown() {
    let link: PrLink = serde_json::from_str(r#"{"state":"open","number":91}"#).unwrap();

    assert_eq!(link.incarnation, None);
    assert_eq!(link.ci, None);
    assert_eq!(link.ci_sha, None);
    assert_eq!(link.merge_sha, None);
    assert_eq!(link.url, None);
    assert_eq!(link.branch, None);
    assert_eq!(link.open, None);
    assert!(serde_json::to_value(&link).unwrap().get("open").is_none());
}

#[test]
fn ci_commit_round_trips_with_the_cache_and_omits_unknown_commits() {
    let mut link = target("/repo/a", "a").pr_link(
        WorktreePrState::Open,
        42,
        PrIdentity::default(),
        Some(WorktreeCi::Failing),
        None,
        None,
    );
    link.ci_sha = Some("pushed".to_owned());
    let cache = PrStateCache {
        states: BTreeMap::from([("/repo/a".to_owned(), link.clone())]),
        ..PrStateCache::default()
    };
    let encoded = serde_json::to_value(&cache).unwrap();
    assert_eq!(encoded["states"]["/repo/a"]["ci_sha"], "pushed");
    let decoded: PrStateCache = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded.states, cache.states);

    let old: PrStateCache = serde_json::from_str(
        r#"{"states":{"/repo/a":{"state":"open","ci":"failing"}},"branch_ci":{}}"#,
    )
    .unwrap();
    assert_eq!(old.states["/repo/a"].ci, Some(WorktreeCi::Failing));
    assert_eq!(old.states["/repo/a"].ci_sha, None);
    link.ci_sha = None;
    assert!(serde_json::to_value(&link).unwrap().get("ci_sha").is_none());
}

#[test]
fn queue_fact_round_trips_and_caches_without_one_still_load() {
    use crate::forge::pr_state::PrQueueFact;

    let old: PrStateCache = serde_json::from_str(
        r#"{"states":{"/repo/a":{"state":"open","number":91,"open":{"head":"head-a","base":"main"}}},"branch_ci":{}}"#,
    )
    .unwrap();
    assert_eq!(old.states["/repo/a"].open.as_ref().unwrap().queue, None);
    let legacy = serde_json::to_value(&old).unwrap();
    assert!(
        legacy["states"]["/repo/a"]["open"]
            .get("auto_merge")
            .is_none()
    );
    assert!(legacy["states"]["/repo/a"]["open"].get("review").is_none());
    assert!(
        serde_json::to_value(&old).unwrap()["states"]["/repo/a"]["open"]
            .get("queue")
            .is_none()
    );

    for (record, fact) in [
        (
            serde_json::json!({"state": "queued", "at": "2026-10-03T12:28:46Z"}),
            PrQueueFact::Queued {
                at: "2026-10-03T12:28:46Z".into(),
            },
        ),
        (
            serde_json::json!({"state": "dequeued", "at": "2026-10-03T12:46:03Z", "reason": "failed_checks", "commit": "3ba93ec"}),
            PrQueueFact::Dequeued {
                at: "2026-10-03T12:46:03Z".into(),
                reason: Some("failed_checks".into()),
                commit: Some("3ba93ec".into()),
            },
        ),
        (
            serde_json::json!({"state": "dequeued", "at": "2026-10-03T12:46:03Z", "reason": "manual"}),
            PrQueueFact::Dequeued {
                at: "2026-10-03T12:46:03Z".into(),
                reason: Some("manual".into()),
                commit: None,
            },
        ),
    ] {
        let mut cache = old.clone();
        cache
            .states
            .get_mut("/repo/a")
            .unwrap()
            .open
            .as_mut()
            .unwrap()
            .queue = Some(fact);
        let encoded = serde_json::to_value(&cache).unwrap();
        assert_eq!(encoded["states"]["/repo/a"]["open"]["queue"], record);
        let decoded: PrStateCache = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.states, cache.states);
    }

    let mut readings = Vec::new();
    let mut expected = Vec::new();
    for review in ["draft", "changes_requested", "required", "approved", "none"] {
        for auto_merge in [false, true] {
            let mut encoded = legacy.clone();
            encoded["states"]["/repo/a"]["open"]["review"] = serde_json::json!(review);
            encoded["states"]["/repo/a"]["open"]["auto_merge"] = serde_json::json!(auto_merge);
            encoded["branches"] = serde_json::json!({"gh:github.com:org/repo": {
                "feature": {"pr": encoded["states"]["/repo/a"].clone()}
            }});
            let decoded: PrStateCache = serde_json::from_value(encoded).unwrap();
            let encoded = serde_json::to_value(&decoded).unwrap();
            for open in [
                &encoded["states"]["/repo/a"]["open"],
                &encoded["branches"]["gh:github.com:org/repo"]["feature"]["pr"]["open"],
            ] {
                readings.push((open["review"].clone(), open["auto_merge"].clone()));
                expected.push((
                    serde_json::json!(review),
                    if auto_merge {
                        serde_json::json!(true)
                    } else {
                        serde_json::json!(null)
                    },
                ));
            }
        }
    }
    assert_eq!(readings, expected);
}

#[test]
fn queued_pr_keeps_repo_on_hot_ttl_and_a_dequeued_one_does_not() {
    use crate::forge::pr_state::{OpenPrFacts, PrQueueFact};

    let repo_key = "gh:github.com:org/repo".to_owned();
    let needed = vec!["/repo/a".to_owned()];
    let mut cache = PrStateCache::default();
    cache.repos.insert(
        repo_key.clone(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    cache.path_repos.insert(needed[0].clone(), repo_key.clone());
    cache.head_seen.insert(needed[0].clone(), "sha".to_owned());
    let groups = group_targets(vec![target("/repo/a", "a")]);
    let now_ms = 1_001 + PR_STATE_HOT_TTL.as_millis() as u64;

    for (queue, hot) in [
        (
            PrQueueFact::Queued {
                at: "2026-10-03T12:28:46Z".into(),
            },
            true,
        ),
        (
            PrQueueFact::Dequeued {
                at: "2026-10-03T12:46:03Z".into(),
                reason: Some("failed_checks".into()),
                commit: None,
            },
            false,
        ),
    ] {
        let mut link = target("/repo/a", "a").pr_link(
            WorktreePrState::Open,
            91,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            None,
            None,
        );
        link.open = Some(OpenPrFacts {
            head: "head-a".into(),
            base: Some("main".into()),
            behind_by: None,
            mergeability: None,
            auto_merge: false,
            review: None,
            queue: Some(queue),
        });
        cache.states.insert(needed[0].clone(), link);
        assert_eq!(
            cached_due_repo_keys(
                &BTreeMap::new(),
                &cache,
                &needed,
                &DiffStatsCache::default(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                now_ms,
            )
            .unwrap()
            .contains(&repo_key),
            hot
        );
        assert_eq!(
            due_repo_keys(
                &groups,
                &cache,
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
                now_ms
            )
            .contains(&repo_key),
            hot
        );
    }
}

#[test]
fn pending_ci_keeps_repo_on_hot_ttl() {
    let repo_key = "gh:github.com:org/repo".to_owned();
    let path = "/repo/a".to_owned();
    let mut cache = PrStateCache::default();
    cache.repos.insert(
        repo_key.clone(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    cache.path_repos.insert(path.clone(), repo_key.clone());
    cache.head_seen.insert(path.clone(), String::new());
    let needed = vec![path];
    let groups = group_targets(vec![target("/repo/a", "a")]);
    let now_ms = 1_001 + PR_STATE_HOT_TTL.as_millis() as u64;

    for state in [WorktreePrState::Open, WorktreePrState::Merged] {
        cache.states.insert(
            needed[0].clone(),
            PrLink {
                open: None,
                stack: Default::default(),
                branch: Some("a".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state,
                number: Some(91),
                url: None,
                ci: Some(WorktreeCi::Pending),
                ci_sha: None,
                merge_sha: (state == WorktreePrState::Merged).then(|| "merged-sha".to_owned()),
            },
        );
        assert!(
            cached_due_repo_keys(
                &BTreeMap::new(),
                &cache,
                &needed,
                &DiffStatsCache::default(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                now_ms,
            )
            .unwrap()
            .contains(&repo_key)
        );
        assert!(
            due_repo_keys(
                &groups,
                &cache,
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
                now_ms,
            )
            .contains(&repo_key)
        );
    }

    cache.states.clear();
    cache
        .branch_ci
        .insert(needed[0].clone(), WorktreeCi::Pending);
    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &DiffStatsCache::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            now_ms,
        )
        .unwrap()
        .contains(&repo_key)
    );
    assert!(
        due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            now_ms
        )
        .contains(&repo_key)
    );
}

#[test]
fn cached_due_uses_head_nudge_without_git_metadata() {
    let mut cache = PrStateCache::default();
    cache.repos.insert(
        "gh:github.com:org/repo".to_owned(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    cache
        .head_seen
        .insert("/repo/a".to_owned(), "old".to_owned());
    cache
        .path_repos
        .insert("/repo/a".to_owned(), "gh:github.com:org/repo".to_owned());
    let mut diff = DiffStatsCache::default();
    diff.entries.insert(
        "/repo/a".to_owned(),
        DiffStatsCacheEntry {
            head_sha: Some("old".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );
    let needed = vec!["/repo/a".to_owned()];

    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000 + PR_STATE_TTL.as_millis() as u64
        )
        .unwrap()
        .is_empty()
    );

    diff.entries.get_mut("/repo/a").unwrap().head_sha = Some("new".to_owned());

    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000
        )
        .unwrap()
        .contains("gh:github.com:org/repo")
    );
}

#[test]
fn uncached_path_requires_target_assembly() {
    let cache = PrStateCache::default();
    let needed = vec!["/repo/a".to_owned()];
    let mut diff = DiffStatsCache::default();
    diff.entries.insert(
        "/repo/a".to_owned(),
        DiffStatsCacheEntry {
            head_sha: Some("new".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );

    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000
        )
        .is_none()
    );
}

#[test]
fn unsupported_reconcile_drops_state_and_marks_head_seen() {
    let mut cache = PrStateCache::default();
    cache.states.insert(
        "/repo/a".to_owned(),
        PrLink {
            open: None,
            stack: Default::default(),
            branch: Some("a".to_owned()),
            head_branch: None,
            cross_repo: None,
            incarnation: None,
            state: WorktreePrState::Open,
            number: Some(91),
            url: None,
            ci: None,
            ci_sha: None,
            merge_sha: None,
        },
    );
    cache
        .branch_ci
        .insert("/repo/a".to_owned(), WorktreeCi::Passing);
    cache
        .path_repos
        .insert("/repo/a".to_owned(), "gh:github.com:org/repo".to_owned());
    cache
        .head_seen
        .insert("/repo/a".to_owned(), "old".to_owned());
    let needed = vec!["/repo/a".to_owned()];
    let mut diff = DiffStatsCache::default();
    diff.entries.insert(
        "/repo/a".to_owned(),
        DiffStatsCacheEntry {
            head_sha: Some("new".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );
    let target_paths = BTreeSet::new();

    let retry = DiscoveryRetry::default();
    assert!(needs_target_reconcile(
        &cache,
        &needed,
        &diff,
        &target_paths,
        &retry
    ));

    let cache = reconcile_target_bookkeeping(cache, &needed, &diff, &target_paths, &retry, 1_000);

    assert!(!cache.states.contains_key("/repo/a"));
    assert!(!cache.branch_ci.contains_key("/repo/a"));
    assert_eq!(
        cache.path_repos.get("/repo/a").map(String::as_str),
        Some(UNSUPPORTED_REPO_KEY)
    );
    assert_eq!(
        cache.head_seen.get("/repo/a").map(String::as_str),
        Some("new")
    );
    assert_eq!(
        cache
            .repos
            .get(UNSUPPORTED_REPO_KEY)
            .map(|probe| probe.refreshed_at_ms),
        Some(1_000)
    );
    assert!(!needs_target_reconcile(
        &cache,
        &needed,
        &diff,
        &target_paths,
        &retry
    ));
}

#[test]
fn reconcile_prunes_stale_branch_ci_paths() {
    let cache = PrStateCache {
        branch_ci: BTreeMap::from([
            ("/repo/a".to_owned(), WorktreeCi::Passing),
            ("/repo/stale".to_owned(), WorktreeCi::Failing),
        ]),
        ..PrStateCache::default()
    };

    let cache = reconcile_target_bookkeeping(
        cache,
        &["/repo/a".to_owned()],
        &DiffStatsCache::default(),
        &BTreeSet::from(["/repo/a".to_owned()]),
        &DiscoveryRetry::default(),
        1_000,
    );

    assert_eq!(
        cache.branch_ci,
        BTreeMap::from([("/repo/a".to_owned(), WorktreeCi::Passing)])
    );
}

#[test]
fn condition_scope_without_pane_survives_reconcile() {
    let scope = tempfile::tempdir().unwrap();
    let path = scope.path().display().to_string();
    let snapshot = SidebarSnapshot::build(
        crate::ids::WorkspaceId::from_project_root(scope.path()),
        vec![],
        jiff::Timestamp::now(),
    );
    let cache = PrStateCache {
        branch_ci: BTreeMap::from([(path.clone(), WorktreeCi::Passing)]),
        ..PrStateCache::default()
    };
    let needed = needed_worktree_paths(&snapshot, BTreeSet::from([path.clone()]));
    let cache = reconcile_target_bookkeeping(
        cache,
        &needed,
        &DiffStatsCache::default(),
        &BTreeSet::from([path.clone()]),
        &DiscoveryRetry::default(),
        1_000,
    );
    assert_eq!(cache.branch_ci.get(&path), Some(&WorktreeCi::Passing));
    let cache = reconcile_target_bookkeeping(
        cache,
        &[],
        &DiffStatsCache::default(),
        &BTreeSet::new(),
        &DiscoveryRetry::default(),
        2_000,
    );
    assert!(cache.branch_ci.is_empty());
}

#[test]
fn listed_worktrees_without_a_group_join_pr_demand_but_not_git_demand() {
    let room = tempfile::tempdir().unwrap();
    let held = room.path().join("lifecycle-vocab");
    std::fs::create_dir_all(&held).unwrap();
    let removed = room.path().join("removed");
    let snapshot = SidebarSnapshot::build(
        crate::ids::WorkspaceId::from_project_root(room.path()),
        vec![],
        jiff::Timestamp::now(),
    )
    .with_project_root(Some(room.path().to_path_buf()))
    .with_worktree_roots(
        vec![room.path().to_path_buf(), held.clone(), removed],
        BTreeMap::new(),
    );
    let path = held.display().to_string();
    assert!(needed_worktree_paths(&snapshot, BTreeSet::new()).is_empty());
    let needed = pr_demand_paths(&snapshot, BTreeSet::new());
    assert_eq!(needed, std::slice::from_ref(&path));
    assert_eq!(
        pr_demand_paths(&snapshot, BTreeSet::from([path.clone()])),
        std::slice::from_ref(&path),
        "a condition scope on the same root is one path"
    );

    let open = PrLink {
        open: None,
        stack: Default::default(),
        branch: Some("lifecycle-vocab".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(1614),
        url: None,
        ci: None,
        ci_sha: None,
        merge_sha: None,
    };
    let mut cache = PrStateCache {
        states: BTreeMap::from([(path.clone(), open.clone())]),
        ..PrStateCache::default()
    };
    for now_ms in [1_000, 2_000] {
        cache = reconcile_target_bookkeeping(
            cache,
            &needed,
            &DiffStatsCache::default(),
            &BTreeSet::from([path.clone()]),
            &DiscoveryRetry::default(),
            now_ms,
        );
        assert_eq!(cache.states.get(&path), Some(&open), "pass at {now_ms}");
    }
    let group = repo_group(vec![target(&path, "lifecycle-vocab")]);
    let prior = cache.clone();
    apply_repo_probe(
        &mut cache,
        &prior,
        failed_repo_group_probe("gh:github.com:org/repo", &group, ProbeFailureReason::Error),
        3_000,
    );
    assert_eq!(
        cache.states.get(&path),
        Some(&open),
        "a failed probe keeps the open reading"
    );
}

#[test]
fn unsupported_cached_path_does_not_reassemble_on_head_nudge() {
    let mut cache = PrStateCache::default();
    cache
        .path_repos
        .insert("/repo/a".to_owned(), UNSUPPORTED_REPO_KEY.to_owned());
    cache.head_seen.insert("/repo/a".to_owned(), String::new());
    cache.repos.insert(
        UNSUPPORTED_REPO_KEY.to_owned(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    let needed = vec!["/repo/a".to_owned()];
    let mut diff = DiffStatsCache::default();
    diff.entries.insert(
        "/repo/a".to_owned(),
        DiffStatsCacheEntry {
            head_sha: Some("new".to_owned()),
            ..DiffStatsCacheEntry::default()
        },
    );

    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_000
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        cached_due_repo_keys(
            &BTreeMap::new(),
            &cache,
            &needed,
            &diff,
            &BTreeSet::new(),
            &BTreeSet::new(),
            1_001 + PR_STATE_TTL.as_millis() as u64
        )
        .unwrap()
        .contains(UNSUPPORTED_REPO_KEY)
    );
}

#[test]
fn repo_bookkeeping_prunes_stale_repo_stamps() {
    let mut prior = PrStateCache::default();
    prior
        .path_repos
        .insert("/repo/a".to_owned(), "gh:github.com:org/repo".to_owned());
    prior.repos.insert(
        "gh:github.com:org/repo".to_owned(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    prior.repos.insert(
        "gh:github.com:old/repo".to_owned(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            ..RepoProbe::default()
        },
    );
    let groups = group_targets(vec![target("/repo/a", "a")]);
    let needed = vec!["/repo/a".to_owned()];

    let (cache, _) = probe_due_repos(
        &groups,
        &BTreeSet::new(),
        &DiscoveryRetry::default(),
        &prior,
        &needed,
        &DiffStatsCache::default(),
        2_000,
    );

    assert!(cache.repos.contains_key("gh:github.com:org/repo"));
    assert!(!cache.repos.contains_key("gh:github.com:old/repo"));
}

fn target(path: &str, branch: &str) -> Target {
    Target {
        branch_only: false,
        path: path.to_owned(),
        branch: branch.to_owned(),
        trunk: false,
        trunk_ref: None,
        forge_cli: ForgeCli::Gh,
        repo_key: "gh:github.com:org/repo".to_owned(),
        repo_slug: Some("org/repo".to_owned()),
        remote: forge::RemoteRepo::parse("git@github.com:org/repo.git").unwrap(),
        worktree: PathBuf::from("/repo"),
        head_sha: Some("sha".to_owned()),
        inherited_head: false,
        trunk_row: false,
        marker_created_at: None,
        from_pr: None,
    }
}

fn repo_group(targets: Vec<Target>) -> RepoGroup {
    group_targets(targets)
        .remove("gh:github.com:org/repo")
        .unwrap()
}

fn gt_target(path: &str, branch: &str) -> Target {
    let mut target = target(path, branch);
    target.forge_cli = ForgeCli::Gt;
    target.repo_key = "gt:gitea.example.test:org/repo".to_owned();
    target.remote = forge::RemoteRepo::parse("git@gitea.example.test:org/repo.git").unwrap();
    target
}

#[test]
fn gt_targets_stamp_gitea_pull_urls() {
    let target = gt_target("/repo/gt", "feature");

    let link = target.pr_link(
        WorktreePrState::Open,
        91,
        PrIdentity::default(),
        None,
        None,
        None,
    );

    assert_eq!(
        link.url.as_deref(),
        Some("https://gitea.example.test/org/repo/pulls/91")
    );
    assert_eq!(link.branch.as_deref(), Some("feature"));
}

#[test]
fn branch_results_are_separate_and_failed_rows_carry_forward() {
    let checkout = target("/repo/local", "local");
    let mut branch = target("\0feat/x", "feat/x");
    branch.branch_only = true;
    branch.head_sha = None;
    let group = repo_group(vec![checkout.clone(), branch.clone()]);
    let raw = serde_json::json!({"data": {"repository": {
        "pr0": {"nodes": []}, "facts0": {"nodes": []},
        "pr1": {"nodes": [{"number": 42, "state": "MERGED"}]}, "facts1": {"nodes": []},
        "ref1": {"target": {"oid": "head", "statusCheckRollup": {"state": "PENDING"}}},
        "sha0": {"oid": "sha", "statusCheckRollup": {"state": "SUCCESS"}}
    }}});
    let plan = GhQueryPlan {
        include_open: false,
        query: String::new(),
        pr_targets: vec![0, 1],
        oids: vec!["sha".into()],
    };
    let response = forge::parse_github_bulk_response(false, &raw.to_string(), 2, 1).unwrap();
    let batches = [(plan, response)];
    let (states, branch_ci, branch_ci_sha) =
        project_github_group(&group, &batches, &BTreeMap::new());
    let mut cache = PrStateCache::default();
    apply_repo_probe(
        &mut cache,
        &PrStateCache::default(),
        RepoGroupProbe {
            open: None,
            repo_key: branch.repo_key.clone(),
            targets: group.targets.clone(),
            states,
            branch_ci,
            branch_ci_sha,
            branch_heads: github_branch_heads(&group, &batches),
            unread_ci: BTreeSet::new(),
            failed: BTreeSet::new(),
            failure_reason: None,
        },
        1000,
    );
    assert!(
        cache.branches.contains_key(&branch.repo_key),
        "branch results must enter their repository map"
    );
    assert_eq!(
        cache.branches[&branch.repo_key]["feat/x"]
            .pr
            .as_ref()
            .unwrap()
            .state,
        WorktreePrState::Merged
    );
    assert_eq!(
        cache.branches[&branch.repo_key]["feat/x"].ci,
        Some(WorktreeCi::Pending)
    );
    assert_eq!(
        cache.branches[&branch.repo_key]["feat/x"].ci_sha.as_deref(),
        Some("head"),
        "the row keeps the branch head its CI was read at"
    );
    assert_eq!(cache.branch_ci[&checkout.path], WorktreeCi::Passing);
    for paths in [&cache.head_seen, &cache.path_repos] {
        assert_eq!(paths.keys().collect::<Vec<_>>(), vec![&checkout.path]);
    }
    assert!(!cache.states.contains_key(&branch.path));
    assert!(!cache.target_seen.contains_key(&branch.path));
    let prior = cache.clone();
    apply_repo_probe(
        &mut cache,
        &prior,
        RepoGroupProbe {
            open: None,
            repo_key: branch.repo_key.clone(),
            targets: vec![branch.clone()],
            states: BTreeMap::new(),
            branch_ci: BTreeMap::new(),
            branch_ci_sha: BTreeMap::new(),
            branch_heads: BTreeMap::new(),
            unread_ci: BTreeSet::new(),
            failed: BTreeSet::from([branch.path.clone()]),
            failure_reason: Some(ProbeFailureReason::Error),
        },
        2000,
    );
    assert_eq!(cache.branches, prior.branches);
    reconcile_branch_rows(
        &mut cache,
        &group_targets(vec![checkout]),
        &DiscoveryRetry::default(),
    );
    assert!(cache.branches.is_empty());
}

#[test]
fn demanded_branches_are_uncached_then_hot_and_pruned_on_the_fast_path() {
    let checkout = target("/repo/local", "local");
    let repo = checkout.repo_key.clone();
    let demand = BTreeMap::from([(
        checkout.path.clone(),
        BTreeSet::from(["feature".to_owned()]),
    )]);
    let mut cache = PrStateCache {
        path_repos: BTreeMap::from([(checkout.path.clone(), repo.clone())]),
        head_seen: BTreeMap::from([(checkout.path.clone(), "sha".to_owned())]),
        repos: BTreeMap::from([(
            repo.clone(),
            RepoProbe {
                refreshed_at_ms: 1000,
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let due = |cache: &PrStateCache, demand: &BTreeMap<String, BTreeSet<String>>, now| {
        cached_due_repo_keys(
            demand,
            cache,
            std::slice::from_ref(&checkout.path),
            &DiffStatsCache::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            now,
        )
    };
    assert_eq!(
        due(&cache, &demand, 1001),
        Some(BTreeSet::from([repo.clone()]))
    );
    cache.branches.entry(repo.clone()).or_default().insert(
        "feature".to_owned(),
        BranchRow {
            pr: None,
            ci: Some(WorktreeCi::Pending),
            ci_sha: None,
            unread: false,
        },
    );
    assert_eq!(due(&cache, &demand, 1001), Some(BTreeSet::new()));
    assert_eq!(
        due(&cache, &demand, 1001 + PR_STATE_HOT_TTL.as_millis() as u64),
        Some(BTreeSet::from([repo.clone()]))
    );
    cache
        .branches
        .get_mut(&repo)
        .unwrap()
        .get_mut("feature")
        .unwrap()
        .ci = Some(WorktreeCi::Passing);
    assert_eq!(
        due(&cache, &demand, 1001 + PR_STATE_HOT_TTL.as_millis() as u64),
        Some(BTreeSet::new())
    );
    assert!(
        due(&cache, &BTreeMap::new(), 1001).is_none(),
        "pruning must bypass the fresh fast path"
    );
}

#[test]
fn failed_first_branch_probe_obeys_retry_backoff_on_both_due_paths() {
    let checkout = target("/repo/local", "local");
    let mut branch = target("\0feature", "feature");
    branch.branch_only = true;
    branch.head_sha = None;
    let repo = checkout.repo_key.clone();
    let group = repo_group(vec![checkout.clone(), branch]);
    let mut cache = PrStateCache::default();
    apply_repo_probe(
        &mut cache,
        &PrStateCache::default(),
        failed_repo_group_probe(&repo, &group, ProbeFailureReason::Error),
        1000,
    );
    let groups = BTreeMap::from([(repo.clone(), group)]);
    let demand = BTreeMap::from([(
        checkout.path.clone(),
        BTreeSet::from(["feature".to_owned()]),
    )]);
    for (elapsed, expected) in [
        (PR_STATE_RETRY_TTL.as_millis() as u64, BTreeSet::new()),
        (
            PR_STATE_RETRY_TTL.as_millis() as u64 + 1,
            BTreeSet::from([repo.clone()]),
        ),
    ] {
        let due = due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            1000 + elapsed,
        );
        let cached_due = cached_due_repo_keys(
            &demand,
            &cache,
            std::slice::from_ref(&checkout.path),
            &DiffStatsCache::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            1000 + elapsed,
        );
        assert_eq!((due, cached_due), (expected.clone(), Some(expected)));
    }
    assert_eq!(
        cache.branches[&repo]["feature"],
        BranchRow {
            unread: true,
            ..BranchRow::default()
        }
    );
}

#[test]
fn branch_query_plans_stay_within_the_alias_budget() {
    let targets = (0..70)
        .map(|index| {
            let mut branch = target(&format!("\0{index}"), &format!("feature/{index}"));
            branch.branch_only = true;
            branch.head_sha = None;
            branch
        })
        .collect();
    let plans = plan_github_queries(&repo_group(targets));
    assert_eq!(plans.len(), 3);
    assert_eq!(
        plans
            .iter()
            .map(|plan| plan.query.matches(": ref(").count())
            .sum::<usize>(),
        70
    );
    assert!(
        plans
            .iter()
            .all(|plan| plan.query.matches("pullRequests(").count()
                + plan.query.matches(": ref(").count()
                <= GH_BULK_MAX_ALIASES)
    );
}

#[test]
fn gt_open_ci_keeps_the_combined_status_commit_without_a_local_fallback() {
    let groups = group_targets(vec![gt_target("/repo/local", "feature")]);
    let (repo, group) = groups.first_key_value().unwrap();
    for sha in [Some(" pushed "), None] {
        let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, program, args| {
            assert_eq!(program, "gt");
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok(
                        r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"open"}]"#
                            .into(),
                    );
            }
            assert_eq!(
                args,
                [
                    "api",
                    "repos/org/repo/commits/feature/status",
                    "-R",
                    "git@gitea.example.test:org/repo.git",
                    "--no-input",
                ]
            );
            Ok(serde_json::json!({"state": "failure", "sha": sha}).to_string())
        });
        assert!(result.ok());
        let link = &result.states["/repo/local"];
        assert_eq!(link.ci, Some(WorktreeCi::Failing));
        assert_eq!(link.ci_sha.as_deref(), sha.map(str::trim));
    }
}

#[test]
fn gt_open_pr_without_reported_statuses_shows_no_ci() {
    let groups = group_targets(vec![gt_target("/repo/local", "feature")]);
    let (repo, group) = groups.first_key_value().unwrap();
    let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, program, args| {
        assert_eq!(program, "gt");
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok(
                r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"open"}]"#
                    .into(),
            );
        }
        assert_eq!(
            args,
            [
                "api",
                "repos/org/repo/commits/feature/status",
                "-R",
                "git@gitea.example.test:org/repo.git",
                "--no-input",
            ]
        );
        Ok(r#"{"state":"pending","sha":"head","total_count":0,"statuses":null}"#.into())
    });
    assert!(result.ok());
    let link = &result.states["/repo/local"];
    assert_eq!(link.state, WorktreePrState::Open);
    assert_eq!(link.number, Some(42));
    assert_eq!(link.ci, None);
    assert_eq!(link.ci_sha, None);
}

#[test]
fn gt_merged_ci_keeps_the_commit_of_the_status_that_answered() {
    let origin = "git@gitea.example.test:org/repo.git";
    for (merge_status, expected_ci, expected_sha) in [
        (Some("success"), WorktreeCi::Passing, "merge"),
        (None, WorktreeCi::Failing, "head"),
        (Some("unknown"), WorktreeCi::Failing, "head"),
    ] {
        let mut status_reads = Vec::new();
        let GtDetail::Resolved(result) = probe_gt_detail_with(
            &gt_target("/repo/local", "feature"),
            "org/repo",
            42,
            |_, program, args| {
                assert_eq!(program, "gt");
                if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                    return Ok(
                        r#"{"state":"closed","merged":true,"merge_commit_sha":"merge","head":{"sha":"head"}}"#.into(),
                    );
                }
                status_reads.push(args[1].to_owned());
                if args
                    == [
                        "api",
                        "repos/org/repo/commits/merge/status",
                        "-R",
                        origin,
                        "--no-input",
                    ]
                {
                    return merge_status
                        .map(|state| {
                            serde_json::json!({"state": state, "sha": "merge"}).to_string()
                        })
                        .ok_or(GtCommandErr::NotFound);
                }
                assert_eq!(
                    args,
                    [
                        "api",
                        "repos/org/repo/commits/head/status",
                        "-R",
                        origin,
                        "--no-input",
                    ]
                );
                Ok(r#"{"state":"failure","sha":"head"}"#.into())
            },
        ) else {
            panic!("expected resolved detail");
        };
        let link = result.state.unwrap();
        assert_eq!(link.ci, Some(expected_ci));
        assert_eq!(link.ci_sha.as_deref(), Some(expected_sha));
        assert_eq!(link.merge_sha.as_deref(), Some("merge"));
        assert_eq!(
            status_reads.len(),
            if expected_sha == "merge" { 1 } else { 2 }
        );
    }
}

#[test]
fn gt_branch_targets_resolve_all_states_from_first_sight() {
    let mut branch = gt_target("\0feature", "feature");
    branch.branch_only = true;
    branch.head_sha = None;
    let assigned = assign_states(&[branch.clone()], &BTreeMap::new(), &[], &BTreeMap::new());
    assert_eq!(
        assigned.transitions.len(),
        1,
        "an unseen branch must reach the all-state lookup"
    );
    let result = probe_gt_list_with(
        &branch,
        r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"closed"}]"#,
        |target, repo, number| {
            assert_eq!(
                (target.branch.as_str(), repo, number),
                ("feature", "org/repo", 42)
            );
            GtDetail::resolved(ProbeState::ok(Some(target.pr_link(
                WorktreePrState::Merged,
                number,
                PrIdentity::default(),
                Some(WorktreeCi::Passing),
                Some("merge".into()),
                Some("merge".into()),
            ))))
        },
    );
    assert!(result.ok);
    assert_eq!(result.state.unwrap().state, WorktreePrState::Merged);
}

#[test]
fn gt_branch_group_lists_all_states_once_and_reads_terminal_details() {
    let origin = "git@gitea.example.test:org/repo.git";
    let targets = ["a", "b"]
        .into_iter()
        .map(|name| {
            let mut target = gt_target(&format!("\0{name}"), name);
            target.branch_only = true;
            target.head_sha = None;
            target
        })
        .collect::<Vec<_>>();
    let groups = group_targets(targets);
    let (repo, group) = groups.first_key_value().unwrap();
    let mut calls = Vec::new();
    let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, program, args| {
        assert_eq!(program, "gt");
        calls.push(args.join(" "));
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args.starts_with(&["pr", "list", "--state", "all"]) {
            return Ok(
                r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"a","head_repo":"org/repo","number":42,"state":"closed"}]"#
                    .to_owned(),
            );
        }
        if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
            return Ok(r#"{"state":"closed","merged":true,"merge_commit_sha":"merge","head":{"sha":"head"}}"#.to_owned());
        }
        assert!(args[1].ends_with("/status"), "{args:?}");
        assert_eq!(&args[2..], ["-R", origin, "--no-input"]);
        Ok(r#"{"state":"success"}"#.to_owned())
    });
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("pr list --state all"))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.as_str()
                == format!("api repos/org/repo/pulls/42 -R {origin} --no-input"))
            .count(),
        1
    );
    assert!(result.ok());
    assert_eq!(result.states["\0a"].state, WorktreePrState::Merged);
    assert_eq!(result.states["\0a"].ci, Some(WorktreeCi::Passing));
    assert_eq!(result.branch_ci["\0a"], WorktreeCi::Passing);
    assert_eq!(result.branch_ci["\0b"], WorktreeCi::Passing);
}

#[test]
fn gt_branch_status_errors_leave_unknown_ci_without_failing_checkouts() {
    let origin = "git@gitea.example.test:org/repo.git";
    let mut outcomes = Vec::new();
    for state in ["open", "merged", "closed", "absent"] {
        let checkout = gt_target("/repo/local", "local");
        let mut branch = gt_target("\0feature", "feature");
        branch.branch_only = true;
        branch.head_sha = None;
        let groups = group_targets(vec![checkout.clone(), branch.clone()]);
        let (repo, group) = groups.first_key_value().unwrap();
        let mut status_calls = Vec::new();
        let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, program, args| {
            assert_eq!(program, "gt");
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                let mut rows = vec![serde_json::json!({
                    "base": "main",
                    "created_at": "2026-09-25T07:58:38Z",
                    "head": "local",
                    "head_repo": "org/repo",
                    "number": 1,
                    "state": "open",
                })];
                if state == "open" {
                    rows.push(serde_json::json!({
                        "base": "main",
                        "created_at": "2026-09-25T08:00:00Z",
                        "head": "feature",
                        "head_repo": "org/repo",
                        "number": 2,
                        "state": "open",
                    }));
                }
                return Ok(serde_json::to_string(&rows).unwrap());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                return Ok(if state == "absent" {
                    "[]".to_owned()
                } else {
                    serde_json::json!([{
                        "base": "main",
                        "created_at": "2026-09-25T08:00:00Z",
                        "head": "feature",
                        "head_repo": "org/repo",
                        "number": 2,
                        "state": state,
                    }])
                    .to_string()
                });
            }
            if args == ["api", "repos/org/repo/pulls/2", "-R", origin, "--no-input"] {
                return Ok(serde_json::json!({
                    "state": "closed", "merged": state == "merged",
                    "merge_commit_sha": "merge", "head": {"sha": "head"}
                })
                .to_string());
            }
            assert!(args[1].ends_with("/status"), "{args:?}");
            status_calls.push(args[1].to_owned());
            (args[1] == "repos/org/repo/commits/local/status")
                .then(|| r#"{"state":"success"}"#.to_owned())
                .ok_or(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
        assert_eq!(result.states[&checkout.path].ci, Some(WorktreeCi::Passing));
        assert_eq!(status_calls.len(), 2, "{state}: {status_calls:?}");
        outcomes.push((
            state,
            result.ok(),
            result.states.get(&branch.path).and_then(|link| link.ci),
            result.branch_ci.get(&branch.path).copied(),
        ));
    }
    assert_eq!(
        outcomes,
        vec![
            ("open", true, None, None),
            ("merged", true, None, None),
            ("closed", true, None, None),
            ("absent", true, None, None),
        ]
    );
}

#[test]
fn gt_branch_status_404_reads_as_a_branch_without_ci() {
    let mut branch = gt_target("\0feature", "feature");
    branch.branch_only = true;
    branch.head_sha = None;
    let groups = group_targets(vec![branch.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();
    let result = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, _, args| {
        if args.starts_with(&["pr", "list"]) {
            return Ok("[]".to_owned());
        }
        assert!(args[1].ends_with("/status"), "{args:?}");
        Err(GtCommandErr::NotFound)
    });
    assert!(result.ok());
    assert!(result.unread_ci.is_empty());
    let mut cache = PrStateCache::default();
    apply_repo_probe(&mut cache, &PrStateCache::default(), result, 1_000);
    assert_eq!(
        cache.branches[&branch.repo_key]["feature"],
        BranchRow::default()
    );
}

/// A fired booking's own branch joins the lane's branch demand and reads through to
/// `Merged` and to a proven `None`, one all-state list and one detail read per probe; a
/// first probe that fails leaves the branch unread under the lane's backoff.
#[test]
fn a_booking_branch_demand_reads_through_to_merged_and_none() {
    use crate::sidebar::refresh::bookings::{BookingFacts, BookingsCache, FireFacts};
    use crate::store::snapshot::{BookingPr, BookingStarts};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let runtime = RuntimePaths::under(
        crate::ids::WorkspaceId::from_project_root(&root),
        &dir.path().join("run"),
    )
    .unwrap();
    runtime.ensure_dirs().unwrap();
    let root_key = root.to_string_lossy().into_owned();
    let bookings = BookingsCache {
        version: 2,
        bookings: vec![BookingFacts {
            task: "feat-y".to_owned(),
            starts: BookingStarts::Profile("coder".to_owned()),
            leader: None,
            booked_by: Vec::new(),
            branch: Some("feat-y".to_owned()),
            worktree: true,
            needs_fix: None,
            blocking: None,
            unmet: Vec::new(),
            timing: None,
            lane: None,
            description: None,
            fire: Some(FireFacts {
                at: jiff::Timestamp::UNIX_EPOCH,
                fire: crate::ids::FireId::new(&crate::ids::TaskId::new()),
                ended_at: None,
                pr: BookingPr::Unread,
                team_done: None,
                launches: Vec::new(),
            }),
        }],
    };
    let mut demand = BTreeMap::new();
    add_booking_demand(&mut demand, &bookings, Some(&root));
    assert_eq!(
        demand,
        BTreeMap::from([(root_key.clone(), BTreeSet::from(["feat-y".to_owned()]))]),
        "the booking's branch is demanded at the task's root"
    );

    let checkout = gt_target(&root_key, "main");
    let repo = checkout.repo_key.clone();
    let mut branch = gt_target("\0feat-y", "feat-y");
    branch.branch_only = true;
    branch.head_sha = None;
    let groups = group_targets(vec![checkout.clone(), branch]);
    let group = &groups[&repo];
    let cold = PrStateCache::default();
    assert_eq!(
        cached_due_repo_keys(
            &demand,
            &cold,
            std::slice::from_ref(&checkout.path),
            &DiffStatsCache::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            1000,
        ),
        None,
        "an uncached demanded branch bypasses the fresh fast path"
    );

    let read = |cache: &PrStateCache| {
        write_pr_state_cache(&runtime.pr_state_path(), cache).unwrap();
        crate::sidebar::refresh::bookings::branch_pr(
            &crate::harness::when::CiSource::read(&runtime),
            "feat-y",
            &root,
        )
    };
    let origin = "git@gitea.example.test:org/repo.git";
    let probe = |listed: &'static str| {
        let mut calls = BTreeMap::<String, usize>::new();
        let result = probe_gt_repo_group_with(&repo, group, &BTreeMap::new(), |_, _, args| {
            let endpoint = if args.starts_with(&["pr", "list"]) {
                args[..4].join(" ")
            } else {
                args[..2].join(" ")
            };
            *calls.entry(endpoint).or_default() += 1;
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                return Ok(listed.to_owned());
            }
            if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                return Ok(
                    r#"{"state":"closed","merged":true,"merge_commit_sha":"m","head":{"sha":"h"}}"#
                        .to_owned(),
                );
            }
            Ok(r#"{"state":"success"}"#.to_owned())
        });
        let mut cache = PrStateCache::default();
        apply_repo_probe(&mut cache, &PrStateCache::default(), result, 1000);
        (cache, calls)
    };

    let (merged, calls) = probe(
        r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feat-y","head_repo":"org/repo","number":42,"state":"closed"}]"#,
    );
    assert_eq!(read(&merged), BookingPr::Merged { number: Some(42) });
    assert_eq!(calls.get("pr list --state all"), Some(&1));
    assert_eq!(calls.get("api repos/org/repo/pulls/42"), Some(&1));
    let (none, calls) = probe("[]");
    assert_eq!(
        read(&none),
        BookingPr::None,
        "a successful probe found none"
    );
    assert_eq!(calls.get("pr list --state all"), Some(&1));
    assert_eq!(calls.get("api repos/org/repo/pulls/42"), None);

    let mut failed = PrStateCache::default();
    apply_repo_probe(
        &mut failed,
        &PrStateCache::default(),
        failed_repo_group_probe(&repo, group, ProbeFailureReason::Error),
        1000,
    );
    assert_eq!(
        read(&failed),
        BookingPr::Unread,
        "a failed probe proves nothing"
    );
    let within = 1000 + PR_STATE_RETRY_TTL.as_millis() as u64;
    assert_eq!(
        due_repo_keys(
            &groups,
            &failed,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            within
        ),
        BTreeSet::new(),
        "the failed first probe waits out the lane's backoff"
    );
    assert_eq!(
        due_repo_keys(
            &groups,
            &failed,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            within + 1
        ),
        BTreeSet::from([repo.clone()])
    );
}

#[test]
fn pr_less_checkout_and_branch_take_folded_dispatched_ci_from_null_rollup() {
    use serde_json::json;

    let mut checkout = target("/repo/dispatch", "feat/dispatch");
    checkout.head_sha = Some("d68dd43ac332b2294acd922366a3547622bf553f".to_owned());
    let mut branch = target("\0feat/other", "feat/other");
    branch.branch_only = true;
    branch.head_sha = None;
    let group = repo_group(vec![checkout.clone(), branch.clone()]);

    let suite = |run: u64, status: &str, conclusion: Option<&str>| {
        json!({
            "status": status,
            "conclusion": conclusion,
            "checkRuns": {"totalCount": 12},
            "workflowRun": {"runNumber": run, "workflow": {"id": "W_ci"}}
        })
    };
    let cursor = json!({
        "status": "QUEUED",
        "conclusion": null,
        "checkRuns": {"totalCount": 0},
        "workflowRun": null
    });

    for (checkout_suite, branch_suite, expected_checkout, expected_branch) in [
        (
            suite(1, "IN_PROGRESS", None),
            suite(2, "COMPLETED", Some("FAILURE")),
            WorktreeCi::Pending,
            WorktreeCi::Failing,
        ),
        (
            suite(1, "COMPLETED", Some("FAILURE")),
            suite(3, "COMPLETED", Some("SUCCESS")),
            WorktreeCi::Failing,
            WorktreeCi::Passing,
        ),
    ] {
        let mut plans = plan_github_queries(&group);
        assert_eq!(plans.len(), 1);
        let plan = plans.remove(0);
        assert!(plan.query.contains("checkSuites(last: 20)"));
        let raw = json!({"data": {"repository": {
            "open": {"nodes": []},
            "pr0": {"nodes": []},
            "facts0": {"nodes": []},
            "pr1": {"nodes": []},
            "facts1": {"nodes": []},
            "ref1": {"target": {
                "oid": "c5f28b2c7c000000000000000000000000000000",
                "statusCheckRollup": null,
                "checkSuites": {"nodes": [cursor.clone(), branch_suite]}
            }},
            "sha0": {
                "oid": "d68dd43ac332b2294acd922366a3547622bf553f",
                "statusCheckRollup": null,
                "checkSuites": {"nodes": [cursor.clone(), checkout_suite]}
            }
        }}});
        let response = forge::parse_github_bulk_response(
            plan.include_open,
            &raw.to_string(),
            plan.pr_targets.len(),
            plan.oids.len(),
        )
        .unwrap();
        let batches = [(plan, response)];
        let (states, branch_ci, branch_ci_sha) =
            project_github_group(&group, &batches, &BTreeMap::new());
        let mut cache = PrStateCache::default();
        apply_repo_probe(
            &mut cache,
            &PrStateCache::default(),
            RepoGroupProbe {
                open: None,
                repo_key: checkout.repo_key.clone(),
                targets: group.targets.clone(),
                states,
                branch_ci,
                branch_ci_sha,
                branch_heads: github_branch_heads(&group, &batches),
                unread_ci: BTreeSet::new(),
                failed: BTreeSet::new(),
                failure_reason: None,
            },
            1000,
        );
        assert!(!cache.states.contains_key(&checkout.path));
        assert_eq!(
            cache.branch_ci.get(&checkout.path),
            Some(&expected_checkout)
        );
        assert_eq!(
            path_has_pending_ci(&cache, &checkout.path),
            expected_checkout == WorktreeCi::Pending
        );
        assert_eq!(
            cache.branches[&branch.repo_key]["feat/other"].ci,
            Some(expected_branch)
        );
    }
}

#[cfg(unix)]
#[test]
fn branch_ci_sha_is_written_carried_on_failure_and_evicted_with_verdict() {
    use serde_json::json;

    let mut gh_target = target("/repo/main", "main");
    gh_target.trunk = true;
    gh_target.head_sha = Some("sha-v1".to_owned());
    let gh_group = repo_group(vec![gh_target.clone()]);
    let gh_raw = json!({"data": {"repository": {
        "sha0": {"oid": "sha-v1", "statusCheckRollup": {"state": "SUCCESS"}}
    }}})
    .to_string();
    let gh_probe =
        probe_github_repo_group_with(&gh_target.repo_key, &gh_group, &BTreeMap::new(), |_, _| {
            Ok(bounded_output(0, &gh_raw, "", false))
        });
    let mut cache = PrStateCache::default();
    apply_repo_probe(&mut cache, &PrStateCache::default(), gh_probe, 1_000);
    assert_eq!(
        cache.branch_ci.get("/repo/main"),
        Some(&WorktreeCi::Passing)
    );
    assert_eq!(
        cache.branch_ci_sha.get("/repo/main").map(String::as_str),
        Some("sha-v1")
    );
    assert_eq!(
        cache.head_seen.get("/repo/main").map(String::as_str),
        Some("sha-v1")
    );

    let prior = cache.clone();
    apply_repo_probe(
        &mut cache,
        &prior,
        failed_repo_group_probe(&gh_target.repo_key, &gh_group, ProbeFailureReason::Error),
        2_000,
    );
    assert_eq!(
        cache.branch_ci.get("/repo/main"),
        Some(&WorktreeCi::Passing)
    );
    assert_eq!(
        cache.branch_ci_sha.get("/repo/main").map(String::as_str),
        Some("sha-v1")
    );
    assert_eq!(
        cache.head_seen.get("/repo/main").map(String::as_str),
        Some("sha-v1")
    );

    let mut moved_target = gh_target.clone();
    moved_target.head_sha = Some("sha-v2".to_owned());
    let moved_group = repo_group(vec![moved_target]);
    let mut moved_cache = cache.clone();
    apply_repo_probe(
        &mut moved_cache,
        &cache,
        failed_repo_group_probe(&gh_target.repo_key, &moved_group, ProbeFailureReason::Error),
        2_500,
    );
    assert!(!moved_cache.branch_ci.contains_key("/repo/main"));
    assert!(!moved_cache.branch_ci_sha.contains_key("/repo/main"));
    assert_eq!(
        moved_cache.head_seen.get("/repo/main").map(String::as_str),
        Some("sha-v2")
    );

    // Unsupported reconciliation removes branch_ci_sha along with branch_ci.
    let unsupported = reconcile_target_bookkeeping(
        cache.clone(),
        &["/repo/main".to_owned()],
        &DiffStatsCache::default(),
        &BTreeSet::new(),
        &DiscoveryRetry::default(),
        3_000,
    );
    assert!(!unsupported.branch_ci.contains_key("/repo/main"));
    assert!(!unsupported.branch_ci_sha.contains_key("/repo/main"));

    // Eviction when path leaves demand drops branch_ci_sha along with branch_ci.
    let evicted = reconcile_target_bookkeeping(
        cache,
        &[],
        &DiffStatsCache::default(),
        &BTreeSet::new(),
        &DiscoveryRetry::default(),
        3_000,
    );
    assert!(evicted.branch_ci.is_empty());
    assert!(evicted.branch_ci_sha.is_empty());

    // gt: writes Gitea's combined-status sha for a PR-less checkout.
    let mut gitea = gt_target("/repo/gitea", "main");
    gitea.trunk = true;
    gitea.head_sha = Some("gitea-sha".to_owned());
    let gitea_group = group_targets(vec![gitea.clone()])
        .remove(&gitea.repo_key)
        .unwrap();
    let gt_probe = probe_gt_repo_group_with(
        &gitea.repo_key,
        &gitea_group,
        &BTreeMap::new(),
        |_, _, args| {
            if args.starts_with(&["pr", "list"]) {
                return Ok("[]".to_owned());
            }
            Ok(json!({"state": "failure", "sha": "gitea-sha"}).to_string())
        },
    );
    let mut gt_cache = PrStateCache::default();
    apply_repo_probe(&mut gt_cache, &PrStateCache::default(), gt_probe, 1_000);
    assert_eq!(
        gt_cache.branch_ci.get("/repo/gitea"),
        Some(&WorktreeCi::Failing)
    );
    assert_eq!(
        gt_cache
            .branch_ci_sha
            .get("/repo/gitea")
            .map(String::as_str),
        Some("gitea-sha")
    );
}

#[cfg(unix)]
#[test]
fn repo_probe_preserves_last_ok_and_classifies_gh_and_gt_failures() {
    use serde_json::json;

    let gh_target = target("/repo/feat", "feat");
    let gh_group = repo_group(vec![gh_target.clone()]);
    let ok_gh = json!({"data": {"repository": {
        "open": {"nodes": []},
        "pr0": {"nodes": []},
        "facts0": {"nodes": []},
        "sha0": {"oid": "sha", "statusCheckRollup": null}
    }}})
    .to_string();

    // Partial GraphQL error with nonzero gh exit still succeeds and records last_ok_at_ms.
    let partial_gh = json!({
        "data": {"repository": {
            "open": {"nodes": []},
            "pr0": {"nodes": []},
            "facts0": {"nodes": []},
            "sha0": {"oid": "sha", "statusCheckRollup": null}
        }},
        "errors": [{"path": ["repository", "sha0", "checkSuites"], "message": "forbidden"}]
    })
    .to_string();
    let probe =
        probe_github_repo_group_with(&gh_target.repo_key, &gh_group, &BTreeMap::new(), |_, _| {
            Ok(bounded_output(1, &partial_gh, "gh: partial error", false))
        });
    assert!(probe.ok(), "partial GraphQL error must still succeed");
    assert_eq!(probe.failure_reason, None);

    // GitHub failure classifications.
    let mut gh_reasons = Vec::new();
    for outcome in [
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        Ok(bounded_output(4, "", "not logged in", false)),
        Ok(bounded_output(
            1,
            r#"{"message":"Bad credentials","status":"401"}"#,
            "gh: Bad credentials (HTTP 401)\n",
            false,
        )),
        Ok(bounded_output(
            1,
            "",
            "gh: server error (HTTP 502)\n",
            false,
        )),
        Ok(bounded_output(0, "", "", true)),
    ] {
        let mut outcome = Some(outcome);
        let probe = probe_github_repo_group_with(
            &gh_target.repo_key,
            &gh_group,
            &BTreeMap::new(),
            |_, _| outcome.take().unwrap(),
        );
        assert!(!probe.ok());
        gh_reasons.push(probe.failure_reason);
    }
    assert_eq!(
        gh_reasons,
        vec![
            Some(ProbeFailureReason::CliMissing),
            Some(ProbeFailureReason::Auth),
            Some(ProbeFailureReason::Auth),
            Some(ProbeFailureReason::Error),
            Some(ProbeFailureReason::Error),
        ]
    );

    // gt failure classifications.
    let gt_reasons = [
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        Ok(bounded_output(
            2,
            "",
            "SSH remote does not match a configured instance\n",
            false,
        )),
        Ok(bounded_output(
            4,
            "",
            "no account for https://gitea.example.test\n",
            false,
        )),
        Ok(bounded_output(1, "", "Error: no available login\n", false)),
        Ok(bounded_output(
            1,
            "",
            "Error: not found (HTTP 404)\n",
            false,
        )),
        Ok(bounded_output(3, "", "canceled\n", false)),
        Ok(bounded_output(130, "", "interrupted\n", false)),
        Ok(bounded_output(0, "", "", true)),
    ]
    .into_iter()
    .map(|outcome| classify_gt_output(outcome).unwrap_err().reason())
    .collect::<Vec<_>>();
    assert_eq!(
        gt_reasons,
        vec![
            ProbeFailureReason::CliMissing,
            ProbeFailureReason::Auth,
            ProbeFailureReason::Auth,
            ProbeFailureReason::Error,
            ProbeFailureReason::Error,
            ProbeFailureReason::Error,
            ProbeFailureReason::Error,
            ProbeFailureReason::Error,
        ]
    );

    // Target-level gt failure after open-list succeeds records Error.
    let gt = gt_target("/repo/gt-feat", "gt-feat");
    let gt_group = group_targets(vec![gt.clone()])
        .remove(&gt.repo_key)
        .unwrap();
    let prior_open = BTreeMap::from([(
        gt.path.clone(),
        gt.pr_link(
            WorktreePrState::Open,
            7,
            PrIdentity::default(),
            None,
            None,
            None,
        ),
    )]);
    let gt_target_fail =
        probe_gt_repo_group_with(&gt.repo_key, &gt_group, &prior_open, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
    assert!(!gt_target_fail.ok());
    assert_eq!(
        gt_target_fail.failure_reason,
        Some(ProbeFailureReason::Error)
    );

    // Last success survives a subsequent failure, including when carried from an old ok=true
    // record.
    let mut cache = PrStateCache {
        repos: BTreeMap::from([(
            gh_target.repo_key.clone(),
            RepoProbe {
                refreshed_at_ms: 1_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: None,
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };
    let prior = cache.clone();
    apply_repo_probe(
        &mut cache,
        &prior,
        failed_repo_group_probe(&gh_target.repo_key, &gh_group, ProbeFailureReason::Auth),
        2_000,
    );
    let failed = &cache.repos[&gh_target.repo_key];
    assert!(!failed.ok);
    assert_eq!(failed.refreshed_at_ms, 2_000);
    assert_eq!(failed.consecutive_failures, 1);
    assert_eq!(failed.last_ok_at_ms(), Some(1_000));
    assert_eq!(failed.failure_reason, Some(ProbeFailureReason::Auth));

    // A later success updates last_ok_at_ms and clears failure_reason.
    let prior = cache.clone();
    let recovered =
        probe_github_repo_group_with(&gh_target.repo_key, &gh_group, &BTreeMap::new(), |_, _| {
            Ok(bounded_output(0, &ok_gh, "", false))
        });
    apply_repo_probe(&mut cache, &prior, recovered, 3_000);
    let ok_probe = &cache.repos[&gh_target.repo_key];
    assert!(ok_probe.ok);
    assert_eq!(ok_probe.refreshed_at_ms, 3_000);
    assert_eq!(ok_probe.consecutive_failures, 0);
    assert_eq!(ok_probe.last_ok_at_ms(), Some(3_000));
    assert_eq!(ok_probe.failure_reason, None);
}

#[cfg(unix)]
fn bounded_output(
    code: i32,
    stdout: &str,
    stderr: &str,
    timed_out: bool,
) -> crate::proc::BoundedOutput {
    use std::os::unix::process::ExitStatusExt as _;
    crate::proc::BoundedOutput {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        stdin: None,
        timed_out,
        stdout_over_limit: false,
    }
}

fn empty_test_runtime() -> (tempfile::TempDir, RuntimePaths, SidebarSnapshot) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let snapshot =
        SidebarSnapshot::build_with_agents(workspace, Vec::new(), jiff::Timestamp::now());
    (dir, runtime, snapshot)
}

fn ok_group_probe(
    repo_key: &str,
    group: &RepoGroup,
    ci: WorktreeCi,
    pr_number: Option<u64>,
) -> RepoGroupProbe {
    let mut states = BTreeMap::new();
    let mut branch_ci = BTreeMap::new();
    let mut branch_ci_sha = BTreeMap::new();
    let mut branch_heads = BTreeMap::new();
    for target in &group.targets {
        if let Some(number) = pr_number.filter(|_| !target.trunk) {
            let sha = target
                .head_sha
                .clone()
                .unwrap_or_else(|| "branch-head".to_owned());
            states.insert(
                target.path.clone(),
                target.pr_link(
                    WorktreePrState::Open,
                    number,
                    PrIdentity::default(),
                    Some(ci),
                    Some(sha),
                    None,
                ),
            );
        } else {
            branch_ci.insert(target.path.clone(), ci);
            if let Some(sha) = target.head_sha.clone() {
                branch_ci_sha.insert(target.path.clone(), sha);
            } else if target.branch_only {
                branch_heads.insert(target.path.clone(), "branch-head".to_owned());
            }
        }
    }
    RepoGroupProbe {
        open: Some(Vec::new()),
        repo_key: repo_key.to_owned(),
        targets: group.targets.clone(),
        states,
        branch_ci,
        branch_ci_sha,
        branch_heads,
        unread_ci: BTreeSet::new(),
        failed: BTreeSet::new(),
        failure_reason: None,
    }
}

#[test]
fn forced_repo_key_probes_inside_ttl_and_backoff_without_forcing_siblings() {
    let repo_a = "gh:github.com:org/repo-a".to_owned();
    let repo_b = "gh:github.com:org/repo-b".to_owned();
    let mut target_a = target("/repo/a", "feat-a");
    target_a.repo_key = repo_a.clone();
    let mut target_b = target("/repo/b", "feat-b");
    target_b.repo_key = repo_b.clone();
    let groups = group_targets(vec![target_a.clone(), target_b.clone()]);
    let now_ms = 10_000;
    let mut cache = PrStateCache {
        head_seen: BTreeMap::from([
            (target_a.path.clone(), "sha".to_owned()),
            (target_b.path.clone(), "sha".to_owned()),
        ]),
        path_repos: BTreeMap::from([
            (target_a.path.clone(), repo_a.clone()),
            (target_b.path.clone(), repo_b.clone()),
        ]),
        repos: BTreeMap::from([
            (
                repo_a.clone(),
                RepoProbe {
                    refreshed_at_ms: now_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(now_ms),
                    failure_reason: None,
                },
            ),
            (
                repo_b.clone(),
                RepoProbe {
                    refreshed_at_ms: now_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(now_ms),
                    failure_reason: None,
                },
            ),
        ]),
        ..PrStateCache::default()
    };

    // Baseline: neither repo is due inside TTL.
    assert!(
        due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
            now_ms,
        )
        .is_empty()
    );

    // Forced inside TTL: only repo_a is due.
    assert_eq!(
        due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            Some(&repo_a),
            now_ms,
        ),
        BTreeSet::from([repo_a.clone()])
    );

    // Forced inside failure backoff: only repo_a is due; sibling repo_b stays fresh.
    cache.repos.insert(
        repo_a.clone(),
        RepoProbe {
            refreshed_at_ms: now_ms,
            ok: false,
            consecutive_failures: 3,
            last_ok_at_ms: Some(1_000),
            failure_reason: Some(ProbeFailureReason::Error),
        },
    );
    assert_eq!(
        due_repo_keys(
            &groups,
            &cache,
            &BTreeSet::new(),
            &BTreeSet::new(),
            Some(&repo_a),
            now_ms,
        ),
        BTreeSet::from([repo_a.clone()])
    );

    // End-to-end forced pass probes repo_a inside TTL and inside failure backoff without probing
    // sibling repo_b.
    let (_dir, runtime, snapshot) = empty_test_runtime();
    let checkout_a = git_checkout("https://github.com/org/repo-a.git");
    let checkout_b = git_checkout("https://github.com/org/repo-b.git");
    let key_a = checkout_a
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let key_b = checkout_b
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let head_a = super::super::git_line(checkout_a.path(), &["rev-parse", "HEAD"]).unwrap();
    let head_b = super::super::git_line(checkout_b.path(), &["rev-parse", "HEAD"]).unwrap();
    let started_ms = unix_now_ms();
    let prior_ms = started_ms.saturating_sub(1_000);
    for (label, probe_a) in [
        (
            "inside TTL",
            RepoProbe {
                refreshed_at_ms: prior_ms,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(prior_ms),
                failure_reason: None,
            },
        ),
        (
            "inside failure backoff",
            RepoProbe {
                refreshed_at_ms: prior_ms,
                ok: false,
                consecutive_failures: 3,
                last_ok_at_ms: Some(prior_ms.saturating_sub(1_000)),
                failure_reason: Some(ProbeFailureReason::Error),
            },
        ),
    ] {
        let seeded = PrStateCache {
            head_seen: BTreeMap::from([
                (key_a.clone(), head_a.clone()),
                (key_b.clone(), head_b.clone()),
            ]),
            path_repos: BTreeMap::from([
                (key_a.clone(), repo_a.clone()),
                (key_b.clone(), repo_b.clone()),
            ]),
            repos: BTreeMap::from([
                (repo_a.clone(), probe_a),
                (
                    repo_b.clone(),
                    RepoProbe {
                        refreshed_at_ms: prior_ms,
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(prior_ms),
                        failure_reason: None,
                    },
                ),
            ]),
            ..PrStateCache::default()
        };
        write_pr_state_cache(&runtime.pr_state_path(), &seeded).unwrap();
        let probed = std::sync::Mutex::new(Vec::<String>::new());
        refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout_a.path(),
            None,
            started_ms,
            Duration::from_millis(200),
            Duration::from_millis(10),
            |repo_key, group, _| {
                probed.lock().unwrap().push(repo_key.to_owned());
                ok_group_probe(repo_key, group, WorktreeCi::Passing, None)
            },
        )
        .unwrap_or_else(|err| panic!("forced pass {label} failed: {err}"));
        assert_eq!(
            probed.into_inner().unwrap(),
            vec![repo_a.clone()],
            "forced pass {label} must probe only repo_a"
        );
    }
}

#[test]
fn discover_target_resolves_head_and_trunk_when_diff_stats_entry_is_missing() {
    // 1. Files backend: head and trunk resolve in-process with zero extra spawns.
    let repo = tempfile::tempdir().unwrap();
    git_in(repo.path(), &["init", "-q", "-b", "develop"]);
    git_in(
        repo.path(),
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ],
    );
    git_in(
        repo.path(),
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    git_in(
        repo.path(),
        &["update-ref", "refs/remotes/origin/develop", "HEAD"],
    );
    git_in(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/develop",
        ],
    );
    let head = super::super::git_line(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    let path = repo.path().display().to_string();
    let mut state = super::super::ProducerRefreshState::default();
    let warm = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert_eq!(warm.targets.len(), 1);
    assert_eq!(warm.targets[0].head_sha.as_deref(), Some(head.as_str()));
    assert!(
        warm.targets[0].trunk,
        "origin/HEAD trunk must mark develop as trunk without diff-stats"
    );
    assert_eq!(warm.targets[0].trunk_ref.as_deref(), Some("develop"));

    let spawns_before = crate::proc::testkit::spawn_count();
    let second = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - spawns_before,
        0,
        "files-backend head and trunk fallback needs no git subprocess once origin is warm"
    );
    assert_eq!(second.targets[0].head_sha.as_deref(), Some(head.as_str()));

    // 2. Fallback when git_refs::resolve returns None (chained symbolic ref): git rev-parse
    // supplies head_sha and git_refs::trunk supplies trunk.
    git_in(
        repo.path(),
        &["symbolic-ref", "refs/heads/alias", "refs/heads/develop"],
    );
    git_in(repo.path(), &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    let sym = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert_eq!(sym.targets.len(), 1);
    assert_eq!(sym.targets[0].head_sha.as_deref(), Some(head.as_str()));
    assert!(sym.targets[0].trunk);

    // 3. Reftable backend (when host git supports it): git fallback resolves head and trunk.
    let reftable = tempfile::tempdir().unwrap();
    let init_ok = Command::new("git")
        .arg("-C")
        .arg(reftable.path())
        .args(["init", "-q", "--ref-format=reftable", "-b", "develop"])
        .status()
        .is_ok_and(|status| status.success());
    if init_ok {
        git_in(
            reftable.path(),
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        );
        git_in(
            reftable.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/org/reftable.git",
            ],
        );
        git_in(
            reftable.path(),
            &["update-ref", "refs/remotes/origin/develop", "HEAD"],
        );
        git_in(
            reftable.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        let rt_head = super::super::git_line(reftable.path(), &["rev-parse", "HEAD"]).unwrap();
        let rt_path = reftable.path().display().to_string();
        let rt_targets = build_targets(
            &BTreeMap::new(),
            std::slice::from_ref(&rt_path),
            &DiffStatsCache::default(),
            &mut super::super::ProducerRefreshState::default(),
        )
        .targets;
        assert_eq!(rt_targets.len(), 1);
        assert_eq!(rt_targets[0].head_sha.as_deref(), Some(rt_head.as_str()));
        assert!(rt_targets[0].trunk);
        assert_eq!(rt_targets[0].trunk_ref.as_deref(), Some("develop"));

        git_in(reftable.path(), &["branch", "main"]);
        git_in(
            reftable.path(),
            &["update-ref", "-d", "refs/remotes/origin/develop"],
        );
        let rt_dangling_targets = build_targets(
            &BTreeMap::new(),
            std::slice::from_ref(&rt_path),
            &DiffStatsCache::default(),
            &mut super::super::ProducerRefreshState::default(),
        )
        .targets;
        assert_eq!(rt_dangling_targets.len(), 1);
        assert!(rt_dangling_targets[0].trunk);
        assert_eq!(rt_dangling_targets[0].trunk_ref.as_deref(), Some("develop"));
    }
}

#[test]
fn forced_refresh_demands_extra_path_and_preserves_siblings_on_thin_snapshot() {
    let (_dir, runtime, snapshot) = empty_test_runtime();
    let extra = git_checkout("https://github.com/org/repo-a.git");
    let sib_same = git_checkout("https://github.com/org/repo-a.git");
    let sib_other = git_checkout("https://github.com/org/repo-b.git");
    git_in(extra.path(), &["switch", "-qc", "extra"]);
    git_in(sib_same.path(), &["switch", "-qc", "sib-same"]);
    git_in(sib_other.path(), &["switch", "-qc", "sib-other"]);

    let extra_key = extra
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let sib_same_key = sib_same
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let sib_other_key = sib_other
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let sib_same_head = super::super::git_line(sib_same.path(), &["rev-parse", "HEAD"]).unwrap();
    let sib_other_head = super::super::git_line(sib_other.path(), &["rev-parse", "HEAD"]).unwrap();

    let repo_a = "gh:github.com:org/repo-a".to_owned();
    let repo_b = "gh:github.com:org/repo-b".to_owned();
    let now_ms = unix_now_ms();
    let prior_other_link = target(&sib_other_key, "sib-other").pr_link(
        WorktreePrState::Open,
        99,
        PrIdentity::default(),
        Some(WorktreeCi::Passing),
        Some(sib_other_head.clone()),
        None,
    );
    let prior = PrStateCache {
        states: BTreeMap::from([(sib_other_key.clone(), prior_other_link.clone())]),
        branch_ci: BTreeMap::from([
            (sib_same_key.clone(), WorktreeCi::Pending),
            (sib_other_key.clone(), WorktreeCi::Passing),
        ]),
        branch_ci_sha: BTreeMap::from([
            (sib_same_key.clone(), sib_same_head.clone()),
            (sib_other_key.clone(), sib_other_head.clone()),
        ]),
        head_seen: BTreeMap::from([
            (sib_same_key.clone(), sib_same_head.clone()),
            (sib_other_key.clone(), sib_other_head.clone()),
        ]),
        path_repos: BTreeMap::from([
            (sib_same_key.clone(), repo_a.clone()),
            (sib_other_key.clone(), repo_b.clone()),
        ]),
        repos: BTreeMap::from([
            (
                repo_a.clone(),
                RepoProbe {
                    refreshed_at_ms: now_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(now_ms),
                    failure_reason: None,
                },
            ),
            (
                repo_b.clone(),
                RepoProbe {
                    refreshed_at_ms: now_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(now_ms),
                    failure_reason: None,
                },
            ),
        ]),
        target_seen: BTreeMap::from([
            (
                sib_same_key.clone(),
                TargetStamp {
                    branch: "sib-same".to_owned(),
                    incarnation: None,
                },
            ),
            (
                sib_other_key.clone(),
                TargetStamp {
                    branch: "sib-other".to_owned(),
                    incarnation: None,
                },
            ),
        ]),
        ..PrStateCache::default()
    };
    write_pr_state_cache(&runtime.pr_state_path(), &prior).unwrap();

    let probed = std::sync::Mutex::new(Vec::<(String, BTreeSet<String>)>::new());
    let before_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    let cache = refresh_pr_state_for_snapshot(
        &snapshot,
        &runtime,
        extra.path(),
        None,
        now_ms,
        Duration::from_millis(200),
        Duration::from_millis(10),
        |repo_key, group, _| {
            probed.lock().unwrap().push((
                repo_key.to_owned(),
                group.targets.iter().map(|t| t.path.clone()).collect(),
            ));
            ok_group_probe(repo_key, group, WorktreeCi::Passing, Some(42))
        },
    )
    .expect("forced refresh must succeed");
    let after_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    assert_eq!(
        after_lanes.0 - before_lanes.0,
        5,
        "locked forced refresh must read pr-state uncached rather than through the parse cache"
    );

    let probed = probed.into_inner().unwrap();
    assert_eq!(
        probed.len(),
        1,
        "only the forced checkout's repo is probed: {probed:?}"
    );
    assert_eq!(probed[0].0, repo_a);
    assert_eq!(
        probed[0].1,
        BTreeSet::from([extra_key.clone(), sib_same_key.clone()]),
        "whole-repo pass probes both extra checkout and cached same-repo sibling"
    );

    let on_disk = read_pr_state_cache(&runtime.pr_state_path());
    assert_eq!(on_disk.states, cache.states);
    assert_eq!(on_disk.path_repos, cache.path_repos);
    assert_eq!(on_disk.branch_ci, cache.branch_ci);
    assert_eq!(on_disk.branch_ci_sha, cache.branch_ci_sha);
    assert_eq!(on_disk.target_seen, cache.target_seen);
    assert_eq!(on_disk.path_repos.get(&extra_key), Some(&repo_a));
    assert_eq!(on_disk.states[&extra_key].number, Some(42));
    assert_eq!(on_disk.path_repos.get(&sib_same_key), Some(&repo_a));
    assert_eq!(
        on_disk
            .target_seen
            .get(&sib_same_key)
            .map(|s| s.branch.as_str()),
        Some("sib-same")
    );
    // Sibling in other repo keeps every field untouched despite thin base snapshot.
    assert_eq!(on_disk.states.get(&sib_other_key), Some(&prior_other_link));
    assert_eq!(
        on_disk.branch_ci.get(&sib_other_key),
        Some(&WorktreeCi::Passing)
    );
    assert_eq!(
        on_disk.branch_ci_sha.get(&sib_other_key),
        Some(&sib_other_head)
    );
    assert_eq!(
        on_disk
            .target_seen
            .get(&sib_other_key)
            .map(|s| s.branch.as_str()),
        Some("sib-other")
    );
    assert_eq!(on_disk.repos.get(&repo_b), prior.repos.get(&repo_b));
}

#[test]
fn forced_refresh_fires_one_transition_for_checkout_and_its_branch_row() {
    let checkout = git_checkout("https://github.com/org/repo.git");
    let path = checkout
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
    let repo_key = "gh:github.com:org/repo".to_owned();
    let demand = BTreeMap::from([(path.clone(), BTreeSet::from(["feature".to_owned()]))]);
    let mut state = super::super::ProducerRefreshState::default();
    let discovered = build_targets(
        &demand,
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    let groups = group_targets(discovered.targets);
    let checkout_target = groups[&repo_key]
        .targets
        .iter()
        .find(|t| !t.branch_only)
        .unwrap();
    let prior_link = checkout_target.pr_link(
        WorktreePrState::Open,
        42,
        PrIdentity::default(),
        Some(WorktreeCi::Pending),
        Some(head.clone()),
        None,
    );
    let prior = PrStateCache {
        states: BTreeMap::from([(path.clone(), prior_link.clone())]),
        branches: BTreeMap::from([(
            repo_key.clone(),
            BTreeMap::from([(
                "feature".to_owned(),
                BranchRow {
                    pr: Some(prior_link),
                    ci: None,
                    ci_sha: None,
                    unread: false,
                },
            )]),
        )]),
        head_seen: BTreeMap::from([(path.clone(), head.clone())]),
        path_repos: BTreeMap::from([(path.clone(), repo_key.clone())]),
        repos: BTreeMap::from([(
            repo_key.clone(),
            RepoProbe {
                refreshed_at_ms: 1_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_000),
                failure_reason: None,
            },
        )]),
        target_seen: BTreeMap::from([(path.clone(), checkout_target.stamp())]),
        ..PrStateCache::default()
    };
    let due = due_repo_keys(
        &groups,
        &prior,
        &BTreeSet::new(),
        &BTreeSet::new(),
        Some(&repo_key),
        1_001,
    );
    assert_eq!(due, BTreeSet::from([repo_key.clone()]));
    let (next, failed) = probe_due_repos_with(
        &groups,
        &due,
        &DiscoveryRetry::default(),
        &prior,
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        1_001,
        &|repo, group, _| {
            let mut probe = ok_group_probe(repo, group, WorktreeCi::Passing, Some(42));
            for link in probe.states.values_mut() {
                link.ci_sha = Some(head.clone());
            }
            probe
        },
    );
    let signals = transitions::transitions(&prior, &next, &groups, &failed);
    assert_eq!(
        signals.len(),
        1,
        "checkout transition must shadow its demanded branch row: {signals:?}"
    );
    assert_eq!(signals[0].0, "ci.passed");
    assert_eq!(
        signals[0].1.get("path").and_then(|v| v.as_str()),
        Some(path.as_str())
    );
}

#[test]
fn forced_refresh_lock_reuses_fresh_peer_or_runs_own_pass_after_stale_peer() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Case 1: Peer holds lock across several poll steps, then publishes a pass covering
    // the checkout at >= started_ms -> caller reuses peer without probing.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let lock_path = runtime.lock_path("pr-state.lock");
        let guard = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("peer must win initial lock"),
        };
        let cache_path = runtime.pr_state_path();
        let peer_head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
        let peer_checkout = checkout_key.clone();
        let peer_repo = repo_key.clone();
        let peer = std::thread::spawn(move || {
            let _guard = guard;
            std::thread::sleep(Duration::from_millis(40));
            let peer_cache = PrStateCache {
                path_repos: BTreeMap::from([(peer_checkout.clone(), peer_repo.clone())]),
                target_seen: BTreeMap::from([(
                    peer_checkout.clone(),
                    TargetStamp {
                        branch: "feature".to_owned(),
                        incarnation: None,
                    },
                )]),
                head_seen: BTreeMap::from([(peer_checkout, peer_head)]),
                repos: BTreeMap::from([(
                    peer_repo,
                    RepoProbe {
                        refreshed_at_ms: started_ms + 5,
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(started_ms + 5),
                        failure_reason: None,
                    },
                )]),
                ..PrStateCache::default()
            };
            write_pr_state_cache(&cache_path, &peer_cache).unwrap();
        });

        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(500),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, None)
            },
        )
        .expect("caller must reuse peer pass");
        peer.join().unwrap();
        assert_eq!(
            probes.load(Ordering::SeqCst),
            0,
            "reused peer must not probe"
        );
        assert_eq!(result.path_repos.get(&checkout_key), Some(&repo_key));
        assert_eq!(result.repos[&repo_key].refreshed_at_ms, started_ms + 5);
    }

    // Case 2: Peer holds lock across several steps and writes a pass that does NOT bind
    // the checkout -> caller acquires lock when released and runs its own pass.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let lock_path = runtime.lock_path("pr-state.lock");
        let guard = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("peer must win initial lock"),
        };
        let cache_path = runtime.pr_state_path();
        let peer_repo = repo_key.clone();
        let peer = std::thread::spawn(move || {
            let _guard = guard;
            std::thread::sleep(Duration::from_millis(40));
            let peer_cache = PrStateCache {
                repos: BTreeMap::from([(
                    peer_repo,
                    RepoProbe {
                        refreshed_at_ms: started_ms + 5,
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(started_ms + 5),
                        failure_reason: None,
                    },
                )]),
                ..PrStateCache::default()
            };
            write_pr_state_cache(&cache_path, &peer_cache).unwrap();
        });

        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(500),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(7))
            },
        )
        .expect("caller must take lock after non-covering peer");
        peer.join().unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert_eq!(result.path_repos.get(&checkout_key), Some(&repo_key));
        assert_eq!(result.states[&checkout_key].number, Some(7));
    }

    // Case 3: Peer pass started before command (refreshed_at_ms < started_ms) -> caller
    // takes lock and runs its own pass.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let lock_path = runtime.lock_path("pr-state.lock");
        let guard = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("peer must win initial lock"),
        };
        let cache_path = runtime.pr_state_path();
        let peer_checkout = checkout_key.clone();
        let peer_repo = repo_key.clone();
        let peer = std::thread::spawn(move || {
            let _guard = guard;
            std::thread::sleep(Duration::from_millis(40));
            let peer_cache = PrStateCache {
                path_repos: BTreeMap::from([(peer_checkout, peer_repo.clone())]),
                repos: BTreeMap::from([(
                    peer_repo,
                    RepoProbe {
                        refreshed_at_ms: started_ms.saturating_sub(1),
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(started_ms.saturating_sub(1)),
                        failure_reason: None,
                    },
                )]),
                ..PrStateCache::default()
            };
            write_pr_state_cache(&cache_path, &peer_cache).unwrap();
        });

        let probes = AtomicUsize::new(0);
        let _ = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(500),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, None)
            },
        )
        .expect("caller must probe after pre-start peer");
        peer.join().unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }

    // Case 4: A peer pass that bound the checkout and stamped its repo key at or after
    // started_ms is reused whether or not the caller saw the lock held.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let prior = PrStateCache {
            path_repos: BTreeMap::from([(checkout_key.clone(), repo_key.clone())]),
            target_seen: BTreeMap::from([(
                checkout_key.clone(),
                TargetStamp {
                    branch: "feature".to_owned(),
                    incarnation: None,
                },
            )]),
            head_seen: BTreeMap::from([(checkout_key.clone(), head)]),
            repos: BTreeMap::from([(
                repo_key.clone(),
                RepoProbe {
                    refreshed_at_ms: started_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(started_ms),
                    failure_reason: None,
                },
            )]),
            ..PrStateCache::default()
        };
        write_pr_state_cache(&runtime.pr_state_path(), &prior).unwrap();
        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(200),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, None)
            },
        )
        .expect("fresh covering cache must be reused");
        assert_eq!(
            probes.load(Ordering::SeqCst),
            0,
            "peer pass stamped at or after started_ms is reused even without lock contention"
        );
        assert_eq!(result.path_repos.get(&checkout_key), Some(&repo_key));
        assert_eq!(result.repos[&repo_key].refreshed_at_ms, started_ms);
    }

    // Case 5: Peer pass stamped at >= started_ms with matching repo and head, but
    // `target_seen` names another branch -> NOT reused; caller takes lock and probes.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let prior = PrStateCache {
            path_repos: BTreeMap::from([(checkout_key.clone(), repo_key.clone())]),
            target_seen: BTreeMap::from([(
                checkout_key.clone(),
                TargetStamp {
                    branch: "other-branch".to_owned(),
                    incarnation: None,
                },
            )]),
            head_seen: BTreeMap::from([(checkout_key.clone(), head)]),
            repos: BTreeMap::from([(
                repo_key.clone(),
                RepoProbe {
                    refreshed_at_ms: started_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(started_ms),
                    failure_reason: None,
                },
            )]),
            ..PrStateCache::default()
        };
        write_pr_state_cache(&runtime.pr_state_path(), &prior).unwrap();
        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(200),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(88))
            },
        )
        .expect("caller must probe when peer target_seen disagrees");
        assert_eq!(
            probes.load(Ordering::SeqCst),
            1,
            "peer pass for another branch must not be reused"
        );
        assert_eq!(result.states[&checkout_key].number, Some(88));
        assert_eq!(
            result.target_seen[&checkout_key].branch, "feature",
            "own pass updates target_seen to live branch"
        );
    }

    // Case 6: Peer pass stamped at >= started_ms with matching repo and target_seen, but
    // `head_seen` holds a stale commit -> NOT reused; caller takes lock and probes.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let prior = PrStateCache {
            path_repos: BTreeMap::from([(checkout_key.clone(), repo_key.clone())]),
            target_seen: BTreeMap::from([(
                checkout_key.clone(),
                TargetStamp {
                    branch: "feature".to_owned(),
                    incarnation: None,
                },
            )]),
            head_seen: BTreeMap::from([(checkout_key.clone(), "stale-head".to_owned())]),
            repos: BTreeMap::from([(
                repo_key.clone(),
                RepoProbe {
                    refreshed_at_ms: started_ms,
                    ok: true,
                    consecutive_failures: 0,
                    last_ok_at_ms: Some(started_ms),
                    failure_reason: None,
                },
            )]),
            ..PrStateCache::default()
        };
        write_pr_state_cache(&runtime.pr_state_path(), &prior).unwrap();
        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            started_ms,
            Duration::from_millis(200),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(89))
            },
        )
        .expect("caller must probe when peer head_seen is stale");
        assert_eq!(
            probes.load(Ordering::SeqCst),
            1,
            "peer pass for a stale head must not be reused"
        );
        assert_eq!(result.states[&checkout_key].number, Some(89));
        assert_eq!(result.head_seen[&checkout_key], head);
    }
}

#[test]
fn live_head_overrides_stale_diff_stats_in_forced_and_host_passes() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_dir, runtime, base_snapshot) = empty_test_runtime();
    let checkout = git_checkout("https://github.com/org/repo.git");
    let checkout_canon = checkout.path().canonicalize().unwrap();
    let checkout_key = checkout_canon.to_string_lossy().into_owned();
    let head_a = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();

    // Seed diff-stats.json with head A and trunk `main`.
    let mut diff_cache = DiffStatsCache::default();
    diff_cache.entries.insert(
        checkout_key.clone(),
        DiffStatsCacheEntry {
            branch: Some("feature".to_owned()),
            trunk: Some("main".to_owned()),
            head_sha: Some(head_a.clone()),
            ..DiffStatsCacheEntry::default()
        },
    );
    std::fs::write(
        runtime.diff_stats_path(),
        serde_json::to_vec(&diff_cache).unwrap(),
    )
    .unwrap();

    // Advance live HEAD to commit B while diff-stats.json stays stale at A.
    git_in(
        checkout.path(),
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "second",
        ],
    );
    let head_b = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
    assert_ne!(head_a, head_b);

    // 1. Forced pass over the stale diff-stats entry probes commit B and records head_seen
    // and branch_ci_sha as B.
    let probed_heads = std::sync::Mutex::new(Vec::<Option<String>>::new());
    let forced_cache = refresh_pr_state_for_snapshot(
        &base_snapshot,
        &runtime,
        checkout.path(),
        None,
        unix_now_ms(),
        Duration::from_millis(200),
        Duration::from_millis(10),
        |repo, group, _| {
            for t in &group.targets {
                probed_heads.lock().unwrap().push(t.head_sha.clone());
            }
            ok_group_probe(repo, group, WorktreeCi::Passing, None)
        },
    )
    .expect("forced pass must succeed");
    assert_eq!(
        probed_heads.into_inner().unwrap(),
        vec![Some(head_b.clone())],
        "forced pass must probe live HEAD B, not stale diff-stats HEAD A"
    );
    assert_eq!(forced_cache.head_seen.get(&checkout_key), Some(&head_b));
    assert_eq!(forced_cache.branch_ci_sha.get(&checkout_key), Some(&head_b));

    // 2. Following host pass over the same stale diff-stats entry sees no due repo (no
    // target rebuild, no git spawn, no forge probe) and keeps reading B.
    let host_snapshot =
        base_snapshot.with_worktree_roots(vec![checkout_canon.clone()], BTreeMap::new());
    let cached_due = cached_due_repo_keys(
        &BTreeMap::new(),
        &forced_cache,
        std::slice::from_ref(&checkout_key),
        &diff_cache,
        &BTreeSet::new(),
        &BTreeSet::new(),
        unix_now_ms(),
    );
    assert_eq!(
        cached_due,
        Some(BTreeSet::new()),
        "stale diff-stats must not head-nudge when live HEAD matches head_seen"
    );
    let host_probes = Arc::new(AtomicUsize::new(0));
    let spawns_before = crate::proc::testkit::spawn_count();
    let mut host_state = super::super::ProducerRefreshState::default();
    let probe_count = Arc::clone(&host_probes);
    let after_host = produce_pr_states_with(
        &host_snapshot,
        &runtime,
        super::super::RefreshPass::Host,
        &mut host_state,
        move |repo, group, _| {
            probe_count.fetch_add(1, Ordering::SeqCst);
            ok_group_probe(repo, group, WorktreeCi::Failing, None)
        },
    );
    assert!(
        host_state.pr_worker.is_idle() && !host_state.pr_worker.is_started(),
        "non-due host tick must leave the PR worker idle without starting it"
    );
    assert_eq!(
        host_probes.load(Ordering::SeqCst),
        0,
        "host tick must not probe while live HEAD matches head_seen"
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - spawns_before,
        0,
        "host tick must not rebuild targets or spawn git"
    );
    assert_eq!(after_host.head_seen.get(&checkout_key), Some(&head_b));
    assert_eq!(after_host.branch_ci_sha.get(&checkout_key), Some(&head_b));
    assert_eq!(
        after_host.branch_ci.get(&checkout_key),
        Some(&WorktreeCi::Passing)
    );

    // 3. A host pass that builds targets or is due for another reason (expired TTL) over the
    // same stale diff-stats entry probes live HEAD B, never A, while keeping diff-stats trunk.
    let discovered = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&checkout_key),
        &diff_cache,
        &mut host_state,
    );
    assert_eq!(discovered.targets.len(), 1);
    assert_eq!(
        discovered.targets[0].head_sha.as_deref(),
        Some(head_b.as_str())
    );
    assert_eq!(discovered.targets[0].trunk_ref.as_deref(), Some("main"));

    let mut expired = forced_cache.clone();
    expired
        .repos
        .get_mut("gh:github.com:org/repo")
        .unwrap()
        .refreshed_at_ms = 0;
    write_pr_state_cache(&runtime.pr_state_path(), &expired).unwrap();
    let due_heads = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let recorded_heads = Arc::clone(&due_heads);
    let _ = produce_pr_states_with(
        &host_snapshot,
        &runtime,
        super::super::RefreshPass::Host,
        &mut host_state,
        move |repo, group, _| {
            for t in &group.targets {
                recorded_heads.lock().unwrap().push(t.head_sha.clone());
            }
            ok_group_probe(repo, group, WorktreeCi::Passing, None)
        },
    );
    host_state.wait_for_pr_refresh();
    let refreshed_host = read_pr_state_cache(&runtime.pr_state_path());
    assert_eq!(
        *due_heads.lock().unwrap(),
        vec![Some(head_b.clone())],
        "due host pass over stale diff-stats must probe live HEAD B, never A"
    );
    assert_eq!(refreshed_host.head_seen.get(&checkout_key), Some(&head_b));
    assert_eq!(
        refreshed_host.branch_ci_sha.get(&checkout_key),
        Some(&head_b)
    );

    // 4. Advancing live HEAD to commit C while diff-stats still says A nudges the host pass.
    git_in(
        checkout.path(),
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "third",
        ],
    );
    let nudged_due = cached_due_repo_keys(
        &BTreeMap::new(),
        &refreshed_host,
        std::slice::from_ref(&checkout_key),
        &diff_cache,
        &BTreeSet::new(),
        &BTreeSet::new(),
        unix_now_ms(),
    );
    assert_eq!(
        nudged_due,
        Some(BTreeSet::from(["gh:github.com:org/repo".to_owned()])),
        "new live HEAD C must nudge the repo even while diff-stats still holds A"
    );
}

#[test]
fn discover_target_fallback_strips_refs_heads_with_same_named_tag() {
    let checkout = git_checkout("https://github.com/org/repo.git");
    git_in(checkout.path(), &["tag", "v1"]);
    // An unborn branch forces `git_refs::head_branch` to return `None`, taking the
    // `git symbolic-ref` fallback in `discover_target`.
    git_in(checkout.path(), &["checkout", "-q", "--orphan", "v1"]);
    let path = checkout
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut state = super::super::ProducerRefreshState::default();
    let discovered = build_targets(
        &BTreeMap::new(),
        std::slice::from_ref(&path),
        &DiffStatsCache::default(),
        &mut state,
    );
    assert_eq!(discovered.targets.len(), 1);
    assert_eq!(
        discovered.targets[0].branch, "v1",
        "symbolic-ref fallback must report plain branch name, not heads/v1"
    );
}

#[test]
fn forced_refresh_lock_timeout_and_unopenable_lock_fail_without_probing_or_writing() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Case 1: Lock held past wait bound -> LockTimeout after >= wait, zero probes, no write.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let lock_path = runtime.lock_path("pr-state.lock");
        let _held = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("test must hold pr-state.lock"),
        };
        let wait = Duration::from_millis(80);
        let probes = AtomicUsize::new(0);
        let start = std::time::Instant::now();
        let err = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            unix_now_ms(),
            wait,
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, None)
            },
        )
        .expect_err("held lock past wait must time out");
        let elapsed = start.elapsed();
        assert!(
            elapsed >= wait,
            "lock timeout returned early ({elapsed:?} < {wait:?}): {err}"
        );
        let text = err.to_string();
        assert!(
            matches!(err, PrRefreshErr::LockTimeout { .. }),
            "expected LockTimeout, got: {text}"
        );
        assert!(
            text.contains("pr-state.lock") && text.contains("retry"),
            "timeout error must name the lock and the retry: {text}"
        );
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert!(!runtime.pr_state_path().exists());
    }

    // Case 2: Unopenable lock (directory at lock path, EISDIR on every uid) -> LockUnavailable,
    // zero probes, no write.
    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let lock_path = runtime.lock_path("pr-state.lock");
        std::fs::create_dir_all(&lock_path).unwrap();
        let probes = AtomicUsize::new(0);
        let err = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            None,
            unix_now_ms(),
            Duration::from_millis(80),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, None)
            },
        )
        .expect_err("directory at lock path must fail");
        let text = err.to_string();
        assert!(
            matches!(err, PrRefreshErr::LockUnavailable { .. }),
            "expected LockUnavailable, got: {text}"
        );
        assert!(
            text.contains("pr-state.lock") && text.contains("retry"),
            "unavailable error must name the lock and the retry: {text}"
        );
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert!(!runtime.pr_state_path().exists());
    }
}

#[test]
fn pr_link_head_branch_and_cross_repo_round_trip_and_project_from_forges() {
    let legacy: PrLink = serde_json::from_str(r#"{"state":"open","number":91}"#).unwrap();
    assert_eq!(legacy.head_branch, None);
    assert_eq!(legacy.cross_repo, None);
    let legacy_json = serde_json::to_value(&legacy).unwrap();
    assert!(legacy_json.get("head_branch").is_none());
    assert!(legacy_json.get("cross_repo").is_none());

    let populated: PrLink = serde_json::from_str(
        r#"{"state":"open","number":91,"head_branch":"fork-feat","cross_repo":true}"#,
    )
    .unwrap();
    assert_eq!(populated.head_branch.as_deref(), Some("fork-feat"));
    assert_eq!(populated.cross_repo, Some(true));
    let round_trip: PrLink =
        serde_json::from_value(serde_json::to_value(&populated).unwrap()).unwrap();
    assert_eq!(round_trip, populated);

    let gh_targets = vec![
        target("/repo/open", "feat"),
        target("/repo/merged", "fork-branch"),
        target("/repo/closed", "abandoned"),
    ];
    let gh_group = repo_group(gh_targets);
    let plan = plan_github_queries(&gh_group).remove(0);
    let response = forge::GhBulkResponse {
        refs: BTreeMap::new(),
        ref_heads: BTreeMap::new(),
        open: None,
        prs: vec![
            Some(forge::GhBulkPr {
                open: None,
                number: 10,
                state: WorktreePrState::Open,
                created_at: None,
                head_branch: Some("feat".to_owned()),
                cross_repo: Some(false),
                head_ci: None,
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 11,
                state: WorktreePrState::Merged,
                created_at: None,
                head_branch: Some("fork-branch".to_owned()),
                cross_repo: Some(true),
                head_ci: None,
                head_ci_sha: None,
                merge_sha: Some("merge-11".to_owned()),
                merge_ci: None,
            }),
            Some(forge::GhBulkPr {
                open: None,
                number: 12,
                state: WorktreePrState::Closed,
                created_at: None,
                head_branch: Some("abandoned".to_owned()),
                cross_repo: Some(true),
                head_ci: None,
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
        ],
        commits: vec![],
    };
    let (gh_states, _, _) = project_github_group(&gh_group, &[(plan, response)], &BTreeMap::new());
    assert_eq!(gh_states["/repo/open"].head_branch.as_deref(), Some("feat"));
    assert_eq!(gh_states["/repo/open"].cross_repo, Some(false));
    assert_eq!(
        gh_states["/repo/merged"].head_branch.as_deref(),
        Some("fork-branch")
    );
    assert_eq!(gh_states["/repo/merged"].cross_repo, Some(true));
    assert_eq!(
        gh_states["/repo/closed"].head_branch.as_deref(),
        Some("abandoned")
    );
    assert_eq!(gh_states["/repo/closed"].cross_repo, Some(true));

    let gt_open_target = gt_target("/repo/gt-open", "gt-feat");
    let gt_merged_target = gt_target("/repo/gt-merged", "gt-fork");
    let gt_group = RepoGroup {
        forge_cli: ForgeCli::Gt,
        repo_slug: Some("org/repo".to_owned()),
        origin_url: gt_open_target.remote.origin_url(),
        worktree: PathBuf::from("/repo/gt-open"),
        targets: vec![
            gt_open_target.clone(),
            Target {
                branch_only: true,
                path: "\0gt-fork".to_owned(),
                ..gt_merged_target
            },
        ],
    };
    let gt_probe = probe_gt_repo_group_with(
        "gt:gitea.example.test:org/repo",
        &gt_group,
        &BTreeMap::new(),
        |_cwd, _program, args| {
            if args.contains(&"open") {
                Ok(r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"gt-feat","head_repo":"org/repo","number":1,"state":"open"}]"#.to_owned())
            } else if args.contains(&"all") {
                Ok(r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"gt-fork","head_repo":"alice/repo","number":2,"state":"merged"}]"#.to_owned())
            } else if args.iter().any(|arg| arg.contains("pulls/2")) {
                Ok(r#"{"state":"closed","merged":true,"merge_commit_sha":"m-2","head":{"label":"gt-fork","ref":"refs/pull/2/head","sha":"h-2","repo":{"full_name":"alice/repo"}},"base":{"label":"main","repo":{"full_name":"org/repo"}}}"#.to_owned())
            } else {
                Ok(r#"{"state":"pending","total_count":0,"statuses":[]}"#.to_owned())
            }
        },
    );
    assert_eq!(
        gt_probe.states["/repo/gt-open"].head_branch.as_deref(),
        Some("gt-feat")
    );
    assert_eq!(gt_probe.states["/repo/gt-open"].cross_repo, Some(false));
    assert_eq!(
        gt_probe.states["\0gt-fork"].head_branch.as_deref(),
        Some("gt-fork")
    );
    assert_eq!(gt_probe.states["\0gt-fork"].cross_repo, Some(true));
}

#[test]
fn forced_refresh_with_branch_probes_branch_row_and_rejects_uncovering_peer() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let repo_key = "gh:github.com:org/repo".to_owned();
        let probed_branches = std::sync::Mutex::new(Vec::<String>::new());
        let cache = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            Some("stack-top"),
            unix_now_ms(),
            Duration::from_millis(200),
            Duration::from_millis(10),
            |repo, group, _| {
                for target in &group.targets {
                    if target.branch_only {
                        probed_branches.lock().unwrap().push(target.branch.clone());
                    }
                }
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(55))
            },
        )
        .expect("forced branch pass must succeed");
        assert_eq!(probed_branches.into_inner().unwrap(), vec!["stack-top"]);
        let row = cache
            .branches
            .get(&repo_key)
            .and_then(|rows| rows.get("stack-top"))
            .expect("forced pass must populate branch row");
        assert!(!row.unread);
        assert_eq!(row.pr.as_ref().and_then(|pr| pr.number), Some(55));
    }

    for (label, peer_row, expected_probes) in [
        ("missing branch row forces probe", None, 1),
        (
            "unread branch placeholder forces probe",
            Some(BranchRow {
                unread: true,
                ..BranchRow::default()
            }),
            1,
        ),
        (
            "read branch row reuses peer pass",
            Some(BranchRow {
                pr: None,
                ci: Some(WorktreeCi::Passing),
                ci_sha: Some("branch-head".to_owned()),
                unread: false,
            }),
            0,
        ),
    ] {
        let (_dir, runtime, snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_key = checkout
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let head = super::super::git_line(checkout.path(), &["rev-parse", "HEAD"]).unwrap();
        let repo_key = "gh:github.com:org/repo".to_owned();
        let started_ms = unix_now_ms();
        let lock_path = runtime.lock_path("pr-state.lock");
        let guard = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("peer must win initial lock"),
        };
        let cache_path = runtime.pr_state_path();
        let peer_checkout = checkout_key.clone();
        let peer_repo = repo_key.clone();
        let peer_head = head.clone();
        let peer = std::thread::spawn(move || {
            let _guard = guard;
            std::thread::sleep(Duration::from_millis(40));
            let branches = match peer_row {
                Some(row) => BTreeMap::from([(
                    peer_repo.clone(),
                    BTreeMap::from([("stack-top".to_owned(), row)]),
                )]),
                None => BTreeMap::new(),
            };
            let peer_cache = PrStateCache {
                path_repos: BTreeMap::from([(peer_checkout.clone(), peer_repo.clone())]),
                target_seen: BTreeMap::from([(
                    peer_checkout.clone(),
                    TargetStamp {
                        branch: "feature".to_owned(),
                        incarnation: None,
                    },
                )]),
                head_seen: BTreeMap::from([(peer_checkout, peer_head)]),
                repos: BTreeMap::from([(
                    peer_repo,
                    RepoProbe {
                        refreshed_at_ms: started_ms + 5,
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(started_ms + 5),
                        failure_reason: None,
                    },
                )]),
                branches,
                ..PrStateCache::default()
            };
            write_pr_state_cache(&cache_path, &peer_cache).unwrap();
        });

        let probes = AtomicUsize::new(0);
        let result = refresh_pr_state_for_snapshot(
            &snapshot,
            &runtime,
            checkout.path(),
            Some("stack-top"),
            started_ms,
            Duration::from_millis(500),
            Duration::from_millis(10),
            |repo, group, _| {
                probes.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(77))
            },
        )
        .expect("forced refresh must succeed");
        peer.join().unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), expected_probes, "{label}");
        let row = result
            .branches
            .get(&repo_key)
            .and_then(|rows| rows.get("stack-top"))
            .unwrap_or_else(|| panic!("{label}: branch row must exist"));
        assert!(!row.unread, "{label}");
    }
}

#[track_caller]
fn wait_until_pr_worker_idle(state: &super::super::ProducerRefreshState) {
    assert!(
        state
            .pr_worker
            .wait_until_idle_timeout(Duration::from_secs(5)),
        "PR worker did not become idle before deadline"
    );
}

#[test]
fn host_pr_pass_returns_prior_cache_while_slow_probe_runs_and_dedupes_in_flight() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct RestoreLane;
    impl Drop for RestoreLane {
        fn drop(&mut self) {
            crate::lane::set(crate::lane::WorkLane::Other);
        }
    }

    let fixture = HostPrFixture::new();
    let mut state = super::super::ProducerRefreshState::default();

    let before_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    let seeded = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::OneShot,
        &mut state,
        |repo, group, _| ok_group_probe(repo, group, WorktreeCi::Pending, Some(10)),
    );
    let after_lanes = crate::disk::parse_cache::testkit::lane_read_counts();
    assert_eq!(
        after_lanes.0 - before_lanes.0,
        5,
        "locked PR pass must read prior pr-state uncached rather than through the parse cache"
    );
    assert_eq!(seeded.states[&fixture.checkout_key].number, Some(10));

    fixture.expire_repo(&seeded);

    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let first_probes = Arc::new(AtomicUsize::new(0));
    let timed_out = Arc::new(AtomicBool::new(false));
    let probed_lane = Arc::new(std::sync::Mutex::new(None::<crate::lane::WorkLane>));

    let _restore_lane = RestoreLane;
    crate::lane::set(crate::lane::WorkLane::CacheRefresh);

    let first_probes_bg = Arc::clone(&first_probes);
    let timed_out_bg = Arc::clone(&timed_out);
    let probed_lane_bg = Arc::clone(&probed_lane);
    let first_returned = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            first_probes_bg.fetch_add(1, Ordering::SeqCst);
            *probed_lane_bg.lock().unwrap() = Some(crate::lane::current());
            let _ = started_tx.send(());
            if release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .is_err()
            {
                timed_out_bg.store(true, Ordering::SeqCst);
            }
            ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
        },
    );

    assert!(
        !timed_out.load(Ordering::SeqCst),
        "host pass must return without waiting for a blocked probe"
    );
    assert_eq!(
        first_returned
            .states
            .get(&fixture.checkout_key)
            .and_then(|pr| pr.number),
        Some(10),
        "host pass must return the prior published cache while probe is running"
    );
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("background worker must enter the probe");
    assert_eq!(first_probes.load(Ordering::SeqCst), 1);

    let second_probes = Arc::new(AtomicUsize::new(0));
    let second_probes_bg = Arc::clone(&second_probes);
    let second_returned = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            second_probes_bg.fetch_add(1, Ordering::SeqCst);
            ok_group_probe(repo, group, WorktreeCi::Failing, Some(99))
        },
    );
    assert_eq!(
        second_returned
            .states
            .get(&fixture.checkout_key)
            .and_then(|pr| pr.number),
        Some(10),
        "second host pass while probe is in flight must return the prior published cache"
    );
    assert_eq!(
        second_probes.load(Ordering::SeqCst),
        0,
        "second host pass while probe is in flight must not start a second probe"
    );

    release_tx.send(()).unwrap();
    wait_until_pr_worker_idle(&state);

    let third_probes = Arc::new(AtomicUsize::new(0));
    let third_probes_bg = Arc::clone(&third_probes);
    let third_returned = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            third_probes_bg.fetch_add(1, Ordering::SeqCst);
            ok_group_probe(repo, group, WorktreeCi::Failing, Some(100))
        },
    );
    wait_until_pr_worker_idle(&state);
    assert_eq!(
        third_returned
            .states
            .get(&fixture.checkout_key)
            .and_then(|pr| pr.number),
        Some(42),
        "later host pass must return the published reading after the worker settles"
    );
    assert_eq!(third_probes.load(Ordering::SeqCst), 0);
    assert!(state.pr_worker.is_idle());
    assert_eq!(
        *probed_lane.lock().unwrap(),
        Some(crate::lane::WorkLane::Other)
    );
    assert_eq!(crate::lane::current(), crate::lane::WorkLane::CacheRefresh);
}

#[test]
fn host_pr_pass_reaps_panicked_worker_and_retries_on_later_tick() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixture = HostPrFixture::new();
    let mut state = super::super::ProducerRefreshState::default();

    let seeded = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::OneShot,
        &mut state,
        |repo, group, _| ok_group_probe(repo, group, WorktreeCi::Pending, Some(10)),
    );
    assert_eq!(seeded.states[&fixture.checkout_key].number, Some(10));

    fixture.expire_repo(&seeded);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        |_, _, _| panic!("simulated PR worker panic"),
    );
    wait_until_pr_worker_idle(&state);
    assert!(state.pr_worker.is_idle());

    write_pr_state_cache(&fixture.runtime.pr_state_path(), &seeded).unwrap();
    let fresh_probes = Arc::new(AtomicUsize::new(0));
    let fresh_probes_bg = Arc::clone(&fresh_probes);
    let after_fresh_reap = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            fresh_probes_bg.fetch_add(1, Ordering::SeqCst);
            ok_group_probe(repo, group, WorktreeCi::Failing, Some(99))
        },
    );
    assert!(
        state.pr_worker.is_idle(),
        "a non-due host tick after a panic must leave the worker idle"
    );
    assert_eq!(fresh_probes.load(Ordering::SeqCst), 0);
    assert_eq!(
        after_fresh_reap.states[&fixture.checkout_key].number,
        Some(10)
    );

    fixture.expire_repo(&seeded);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        |_, _, _| panic!("simulated PR worker panic"),
    );
    wait_until_pr_worker_idle(&state);

    let retry_probes = Arc::new(AtomicUsize::new(0));
    let retry_probes_bg = Arc::clone(&retry_probes);
    let during_retry = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            retry_probes_bg.fetch_add(1, Ordering::SeqCst);
            ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
        },
    );
    assert_eq!(during_retry.states[&fixture.checkout_key].number, Some(10));

    wait_until_pr_worker_idle(&state);
    let published = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        |repo, group, _| ok_group_probe(repo, group, WorktreeCi::Failing, Some(99)),
    );
    assert!(state.pr_worker.is_idle());
    assert_eq!(retry_probes.load(Ordering::SeqCst), 1);
    assert_eq!(published.states[&fixture.checkout_key].number, Some(42));
}

#[test]
fn host_pr_pass_skips_probe_when_lock_is_held_or_unopenable() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    {
        let fixture = HostPrFixture::new();
        let lock_path = fixture.runtime.lock_path("pr-state.lock");
        let held = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("test must hold pr-state.lock"),
        };

        let mut state = super::super::ProducerRefreshState::default();
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_bg = Arc::clone(&probes);
        let returned = produce_pr_states_with(
            &fixture.snapshot,
            &fixture.runtime,
            super::super::RefreshPass::Host,
            &mut state,
            move |repo, group, _| {
                probes_bg.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
            },
        );
        assert!(returned.states.is_empty());
        wait_until_pr_worker_idle(&state);
        assert_eq!(
            probes.load(Ordering::SeqCst),
            0,
            "host background pass must not probe when pr-state.lock is held past wait"
        );
        assert!(!fixture.runtime.pr_state_path().exists());

        drop(held);

        let probes_after = Arc::clone(&probes);
        let _ = produce_pr_states_with(
            &fixture.snapshot,
            &fixture.runtime,
            super::super::RefreshPass::Host,
            &mut state,
            move |repo, group, _| {
                probes_after.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
            },
        );
        wait_until_pr_worker_idle(&state);
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        let published = read_pr_state_cache(&fixture.runtime.pr_state_path());
        assert_eq!(published.states[&fixture.checkout_key].number, Some(42));
    }

    {
        let fixture = HostPrFixture::new();
        std::fs::create_dir_all(fixture.runtime.lock_path("pr-state.lock")).unwrap();

        let mut state = super::super::ProducerRefreshState::default();
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_bg = Arc::clone(&probes);
        let _ = produce_pr_states_with(
            &fixture.snapshot,
            &fixture.runtime,
            super::super::RefreshPass::Host,
            &mut state,
            move |repo, group, _| {
                probes_bg.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
            },
        );
        wait_until_pr_worker_idle(&state);
        assert_eq!(
            probes.load(Ordering::SeqCst),
            0,
            "host background pass must not probe when pr-state.lock cannot be opened"
        );
        assert!(!fixture.runtime.pr_state_path().exists());
    }
}

#[test]
fn one_shot_pr_pass_returns_fresh_reading_inline_including_under_lock_contention() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    {
        let fixture = HostPrFixture::new();
        let mut state = super::super::ProducerRefreshState::default();
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_cb = Arc::clone(&probes);
        let returned = produce_pr_states_with(
            &fixture.snapshot,
            &fixture.runtime,
            super::super::RefreshPass::OneShot,
            &mut state,
            move |repo, group, _| {
                probes_cb.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(42))
            },
        );
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert!(!state.pr_worker.is_started());
        assert_eq!(returned.states[&fixture.checkout_key].number, Some(42));
        let published = read_pr_state_cache(&fixture.runtime.pr_state_path());
        assert_eq!(published.states[&fixture.checkout_key].number, Some(42));
    }

    {
        let fixture = HostPrFixture::new();
        let lock_path = fixture.runtime.lock_path("pr-state.lock");
        let _held = match crate::disk::single_flight::coordinate::<()>(
            &lock_path,
            Duration::from_millis(5),
            0,
            || None,
        ) {
            Coordination::Produce(guard) => guard,
            _ => panic!("test must hold pr-state.lock"),
        };

        let mut state = super::super::ProducerRefreshState::default();
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_cb = Arc::clone(&probes);
        let returned = produce_pr_states_with(
            &fixture.snapshot,
            &fixture.runtime,
            super::super::RefreshPass::OneShot,
            &mut state,
            move |repo, group, _| {
                probes_cb.fetch_add(1, Ordering::SeqCst);
                ok_group_probe(repo, group, WorktreeCi::Passing, Some(77))
            },
        );
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert!(!state.pr_worker.is_started());
        assert_eq!(
            returned.states[&fixture.checkout_key].number,
            Some(77),
            "one-shot pass under held lock must keep inline ProduceLocal result"
        );
        assert!(
            !fixture.runtime.pr_state_path().exists(),
            "one-shot ProduceLocal pass must not write cache without the lock"
        );
    }
}

struct HostPrFixture {
    _dir: tempfile::TempDir,
    _checkout: tempfile::TempDir,
    runtime: RuntimePaths,
    checkout_key: String,
    snapshot: SidebarSnapshot,
}

impl HostPrFixture {
    fn new() -> Self {
        let (dir, runtime, base_snapshot) = empty_test_runtime();
        let checkout = git_checkout("https://github.com/org/repo.git");
        let checkout_canon = checkout.path().canonicalize().unwrap();
        let checkout_key = checkout_canon.to_string_lossy().into_owned();
        let snapshot = base_snapshot.with_worktree_roots(vec![checkout_canon], BTreeMap::new());
        Self {
            _dir: dir,
            _checkout: checkout,
            runtime,
            checkout_key,
            snapshot,
        }
    }

    fn expire_repo(&self, cache: &PrStateCache) {
        let mut expired = cache.clone();
        expired
            .repos
            .get_mut("gh:github.com:org/repo")
            .unwrap()
            .refreshed_at_ms = 0;
        write_pr_state_cache(&self.runtime.pr_state_path(), &expired).unwrap();
    }
}

#[test]
fn host_pr_pass_reuses_one_worker_thread_across_passes_and_panics() {
    let fixture = HostPrFixture::new();
    let mut state = super::super::ProducerRefreshState::default();
    let thread_ids = Arc::new(std::sync::Mutex::new(Vec::<(
        std::thread::ThreadId,
        Option<String>,
    )>::new()));

    let ids_first = Arc::clone(&thread_ids);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            let current = std::thread::current();
            ids_first
                .lock()
                .unwrap()
                .push((current.id(), current.name().map(str::to_owned)));
            ok_group_probe(repo, group, WorktreeCi::Pending, Some(10))
        },
    );
    state.wait_for_pr_refresh();
    let first_published = read_pr_state_cache(&fixture.runtime.pr_state_path());
    assert_eq!(
        first_published.states[&fixture.checkout_key].number,
        Some(10)
    );

    fixture.expire_repo(&first_published);
    let ids_second = Arc::clone(&thread_ids);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            let current = std::thread::current();
            ids_second
                .lock()
                .unwrap()
                .push((current.id(), current.name().map(str::to_owned)));
            ok_group_probe(repo, group, WorktreeCi::Passing, Some(20))
        },
    );
    state.wait_for_pr_refresh();
    let second_published = read_pr_state_cache(&fixture.runtime.pr_state_path());
    assert_eq!(
        second_published.states[&fixture.checkout_key].number,
        Some(20)
    );

    fixture.expire_repo(&second_published);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        |_, _, _| panic!("simulated host PR probe panic"),
    );
    state.wait_for_pr_refresh();
    let after_panic = read_pr_state_cache(&fixture.runtime.pr_state_path());
    assert_eq!(
        after_panic.states[&fixture.checkout_key].number,
        Some(20),
        "panicking pass must not overwrite the published cache"
    );
    assert_eq!(
        after_panic.repos["gh:github.com:org/repo"].refreshed_at_ms, 0,
        "panicking pass must not advance refreshed_at_ms"
    );

    let ids_third = Arc::clone(&thread_ids);
    let _ = produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        move |repo, group, _| {
            let current = std::thread::current();
            ids_third
                .lock()
                .unwrap()
                .push((current.id(), current.name().map(str::to_owned)));
            ok_group_probe(repo, group, WorktreeCi::Passing, Some(30))
        },
    );
    state.wait_for_pr_refresh();
    let third_published = read_pr_state_cache(&fixture.runtime.pr_state_path());
    assert_eq!(
        third_published.states[&fixture.checkout_key].number,
        Some(30)
    );

    let recorded = thread_ids.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].1.as_deref(), Some("rimz-pr-state"));
    assert_eq!(
        recorded[0].0, recorded[1].0,
        "consecutive host passes must reuse the same rimz-pr-state worker thread"
    );
    assert_eq!(
        recorded[0].0, recorded[2].0,
        "a host pass after a probe panic must continue on the same worker thread"
    );
}

#[cfg(unix)]
#[test]
fn gt_classifier_separates_json_404_from_timeout_500_and_transport() {
    let not_found_stderr = r#"{"error":{"code":1,"kind":"failure","message":"not found (HTTP 404 GET /api/v1/repos/org/repo/commits/missing/status): GetCommit: object does not exist [id: missing, rel_path: ]","status":404}}"#;
    let server_err_stderr = r#"{"error":{"code":1,"kind":"failure","message":"Gitea API returned HTTP 500 for GET /api/v1/repos/org/repo/commits/err500/status: internal server error","status":500}}"#;
    let conn_refused_stderr = r#"{"error":{"code":1,"kind":"failure","message":"cannot reach http://127.0.0.1:58217 (connection refused); check --host or your network"}}"#;
    let http_timeout_stderr = r#"{"error":{"code":1,"kind":"failure","message":"http://127.0.0.1:40867 did not respond within http_timeout (100ms); raise GITEA_CLI_HTTP_TIMEOUT"}}"#;
    let unauth_stderr = r#"{"error":{"code":4,"kind":"authentication","message":"GITEA_TOKEN was rejected by http://127.0.0.1:42255; fix or unset GITEA_TOKEN","status":401}}"#;

    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            1,
            "",
            &format!("{not_found_stderr}\n"),
            false,
        ))),
        Err(GtCommandErr::NotFound)
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            0,
            "",
            &format!("{not_found_stderr}\n"),
            true,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            1,
            "",
            &format!("{server_err_stderr}\n"),
            false,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            1,
            "",
            &format!("{conn_refused_stderr}\n"),
            false,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            1,
            "",
            &format!("{http_timeout_stderr}\n"),
            false,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            1,
            "",
            "Error: not found (HTTP 404 GET /api/v1/repos/org/repo/commits/missing/status)\n",
            false,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(
            4,
            "",
            &format!("{unauth_stderr}\n"),
            false,
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Auth))
    );
    assert_eq!(
        classify_gt_output(Ok(bounded_output(2, "", "usage error\n", false))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Auth))
    );
    assert_eq!(
        classify_gt_output(Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing",
        ))),
        Err(GtCommandErr::Failed(ProbeFailureReason::CliMissing))
    );
    assert_eq!(
        classify_gt_output(Err(std::io::Error::other("spawn error"))),
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    );

    let dir = tempfile::tempdir().unwrap();
    let format = run_gt_command(
        dir.path(),
        "/bin/sh",
        &["-c", r#"printf '%s' "$GITEA_CLI_ERROR_FORMAT""#],
    );
    assert_eq!(format, Ok("json".to_owned()));
    let not_found_run = run_gt_command(
        dir.path(),
        "/bin/sh",
        &[
            "-c",
            &format!("printf '%s\\n' '{not_found_stderr}' >&2; exit 1"),
        ],
    );
    assert_eq!(not_found_run, Err(GtCommandErr::NotFound));
}

#[test]
fn gt_open_pr_ci_timeout_keeps_prior_verdict_and_fails_repo() {
    let target = gt_target("/repo/feat", "feature");
    let groups = group_targets(vec![target.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();
    let open_json = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"open"}]"#;

    let mut prior = PrStateCache::default();
    prior.repos.insert(
        repo.clone(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            last_ok_at_ms: Some(1_000),
            failure_reason: None,
        },
    );
    prior.states.insert(
        target.path.clone(),
        target.pr_link(
            WorktreePrState::Open,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("sha-1".to_owned()),
            None,
        ),
    );
    prior
        .head_seen
        .insert(target.path.clone(), "sha".to_owned());
    prior.path_repos.insert(target.path.clone(), repo.clone());
    prior
        .target_seen
        .insert(target.path.clone(), target.stamp());

    let timed_out = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok(open_json.to_owned());
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(!timed_out.ok());
    assert!(timed_out.failed.contains(&target.path));
    assert!(!timed_out.states.contains_key(&target.path));
    assert_eq!(timed_out.failure_reason, Some(ProbeFailureReason::Error));

    let failed_set = timed_out.failed.clone();
    let mut after_timeout = prior.clone();
    apply_repo_probe(&mut after_timeout, &prior, timed_out, 2_000);
    assert_eq!(
        after_timeout.states[&target.path],
        prior.states[&target.path]
    );
    assert!(!after_timeout.repos[repo].ok);
    assert_eq!(after_timeout.repos[repo].consecutive_failures, 1);
    assert_eq!(after_timeout.repos[repo].last_ok_at_ms(), Some(1_000));
    assert!(
        super::transitions::transitions(&prior, &after_timeout, &groups, &failed_set).is_empty()
    );

    let recovered = probe_gt_repo_group_with(repo, group, &after_timeout.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok(open_json.to_owned());
        }
        Ok(r#"{"state":"success","sha":"sha-1"}"#.to_owned())
    });
    assert!(recovered.ok());
    let recovered_failed = recovered.failed.clone();
    let mut after_recovery = after_timeout.clone();
    apply_repo_probe(&mut after_recovery, &after_timeout, recovered, 3_000);
    assert!(after_recovery.repos[repo].ok);
    assert_eq!(
        after_recovery.states[&target.path].ci,
        Some(WorktreeCi::Passing)
    );
    assert!(
        super::transitions::transitions(
            &after_timeout,
            &after_recovery,
            &groups,
            &recovered_failed
        )
        .is_empty(),
        "recovery with an unchanged verdict must emit no ci.* signal"
    );

    let first_sight_timeout =
        probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok(open_json.to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Auth))
        });
    assert!(!first_sight_timeout.ok());
    assert_eq!(
        first_sight_timeout.failure_reason,
        Some(ProbeFailureReason::Auth)
    );
    let mut first_sight_cache = PrStateCache::default();
    apply_repo_probe(
        &mut first_sight_cache,
        &PrStateCache::default(),
        first_sight_timeout,
        4_000,
    );
    assert!(!first_sight_cache.states.contains_key(&target.path));
    assert!(!first_sight_cache.target_seen.contains_key(&target.path));
    assert!(!first_sight_cache.repos[repo].ok);
    assert_eq!(
        first_sight_cache.repos[repo].failure_reason,
        Some(ProbeFailureReason::Auth)
    );

    let bad_body = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok(open_json.to_owned());
        }
        Ok("not-json".to_owned())
    });
    assert!(!bad_body.ok());
    assert!(bad_body.failed.contains(&target.path));
}

#[test]
fn gt_pr_less_head_ci_404_is_no_ci_while_timeout_keeps_prior_verdict() {
    let mut target = gt_target("/repo/main", "main");
    target.trunk = true;
    let groups = group_targets(vec![target.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();

    let not_found = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        Err(GtCommandErr::NotFound)
    });
    assert!(not_found.ok());
    assert!(not_found.failed.is_empty());
    assert_eq!(not_found.failure_reason, None);
    assert!(not_found.branch_ci.is_empty());
    let mut not_found_cache = PrStateCache::default();
    apply_repo_probe(
        &mut not_found_cache,
        &PrStateCache::default(),
        not_found,
        1_000,
    );
    assert!(not_found_cache.repos[repo].ok);
    assert!(not_found_cache.branch_ci.is_empty());

    let mut prior = PrStateCache::default();
    prior.repos.insert(
        repo.clone(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            last_ok_at_ms: Some(1_000),
            failure_reason: None,
        },
    );
    prior
        .branch_ci
        .insert(target.path.clone(), WorktreeCi::Passing);
    prior
        .branch_ci_sha
        .insert(target.path.clone(), "sha".to_owned());
    prior
        .head_seen
        .insert(target.path.clone(), "sha".to_owned());
    prior.path_repos.insert(target.path.clone(), repo.clone());
    prior
        .target_seen
        .insert(target.path.clone(), target.stamp());

    let timed_out = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(!timed_out.ok());
    assert!(timed_out.failed.contains(&target.path));
    let failed_set = timed_out.failed.clone();
    let mut after_timeout = prior.clone();
    apply_repo_probe(&mut after_timeout, &prior, timed_out, 2_000);
    assert_eq!(
        after_timeout.branch_ci.get(&target.path),
        Some(&WorktreeCi::Passing)
    );
    assert_eq!(
        after_timeout
            .branch_ci_sha
            .get(&target.path)
            .map(String::as_str),
        Some("sha")
    );
    assert!(!after_timeout.repos[repo].ok);
    assert_eq!(after_timeout.repos[repo].consecutive_failures, 1);
    assert!(
        super::transitions::transitions(&prior, &after_timeout, &groups, &failed_set).is_empty()
    );

    let recovered = probe_gt_repo_group_with(repo, group, &after_timeout.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        Ok(r#"{"state":"success","sha":"sha"}"#.to_owned())
    });
    assert!(recovered.ok());
    let recovered_failed = recovered.failed.clone();
    let mut after_recovery = after_timeout.clone();
    apply_repo_probe(&mut after_recovery, &after_timeout, recovered, 3_000);
    assert!(after_recovery.repos[repo].ok);
    assert_eq!(
        after_recovery.branch_ci.get(&target.path),
        Some(&WorktreeCi::Passing)
    );
    assert!(
        super::transitions::transitions(
            &after_timeout,
            &after_recovery,
            &groups,
            &recovered_failed
        )
        .is_empty(),
        "recovery with an unchanged branch CI verdict must emit no ci.* signal"
    );
}

#[test]
fn gt_merged_ci_timeout_fails_without_pinning_and_rereads_on_next_pass() {
    let origin = "git@gitea.example.test:org/repo.git";
    let target = gt_target("/repo/feat", "feature");
    let groups = group_targets(vec![target.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();
    let detail_json =
        r#"{"state":"closed","merged":true,"merge_commit_sha":"merge","head":{"sha":"head"}}"#;

    let mut prior = PrStateCache::default();
    prior.repos.insert(
        repo.clone(),
        RepoProbe {
            refreshed_at_ms: 1_000,
            ok: true,
            consecutive_failures: 0,
            last_ok_at_ms: Some(1_000),
            failure_reason: None,
        },
    );
    prior.states.insert(
        target.path.clone(),
        target.pr_link(
            WorktreePrState::Open,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Pending),
            Some("head".to_owned()),
            None,
        ),
    );
    prior
        .head_seen
        .insert(target.path.clone(), "sha".to_owned());
    prior.path_repos.insert(target.path.clone(), repo.clone());
    prior
        .target_seen
        .insert(target.path.clone(), target.stamp());

    let mut calls = Vec::new();
    let merge_timeout = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        calls.push(args[1].to_owned());
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
            return Ok(detail_json.to_owned());
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(!merge_timeout.ok());
    assert!(merge_timeout.failed.contains(&target.path));
    assert!(
        !calls.iter().any(|arg| arg.contains("/commits/head/status")),
        "timeout on merge_commit_sha must fail without falling back to head: {calls:?}"
    );
    let failed_set = merge_timeout.failed.clone();
    let mut after_first = prior.clone();
    apply_repo_probe(&mut after_first, &prior, merge_timeout, 2_000);
    assert_eq!(after_first.states[&target.path], prior.states[&target.path]);
    assert!(!after_first.repos[repo].ok);
    assert!(super::transitions::transitions(&prior, &after_first, &groups, &failed_set).is_empty());

    let mut head_calls = Vec::new();
    let head_timeout = probe_gt_repo_group_with(repo, group, &after_first.states, |_, _, args| {
        head_calls.push(args[1].to_owned());
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
            return Ok(detail_json.to_owned());
        }
        if args[1] == "repos/org/repo/commits/merge/status" {
            return Err(GtCommandErr::NotFound);
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(!head_timeout.ok());
    assert!(head_timeout.failed.contains(&target.path));
    assert!(
        head_calls
            .iter()
            .any(|arg| arg.contains("/commits/merge/status"))
    );
    assert!(
        head_calls
            .iter()
            .any(|arg| arg.contains("/commits/head/status"))
    );
    let failed_set_2 = head_timeout.failed.clone();
    let mut after_second = after_first.clone();
    apply_repo_probe(&mut after_second, &after_first, head_timeout, 3_000);
    assert_eq!(
        after_second.states[&target.path],
        prior.states[&target.path]
    );
    assert!(!after_second.repos[repo].ok);
    assert!(
        super::transitions::transitions(&after_first, &after_second, &groups, &failed_set_2)
            .is_empty()
    );

    let recovered = probe_gt_repo_group_with(repo, group, &after_second.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
            return Ok(detail_json.to_owned());
        }
        Ok(r#"{"state":"success","sha":"merge"}"#.to_owned())
    });
    assert!(recovered.ok());
    let recovered_failed = recovered.failed.clone();
    let mut after_recovery = after_second.clone();
    apply_repo_probe(&mut after_recovery, &after_second, recovered, 4_000);
    assert!(after_recovery.repos[repo].ok);
    let merged_link = &after_recovery.states[&target.path];
    assert_eq!(merged_link.state, WorktreePrState::Merged);
    assert_eq!(merged_link.ci, Some(WorktreeCi::Passing));
    assert_eq!(merged_link.ci_sha.as_deref(), Some("merge"));
    assert_eq!(merged_link.merge_sha.as_deref(), Some("merge"));
    let signals =
        super::transitions::transitions(&after_second, &after_recovery, &groups, &recovered_failed);
    let names = signals.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    assert_eq!(names, vec!["pr.merged", "ci.passed"]);

    let mut both_404_prior = prior.clone();
    both_404_prior.states.insert(
        target.path.clone(),
        target.pr_link(
            WorktreePrState::Merged,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Pending),
            Some("merge".to_owned()),
            Some("merge".to_owned()),
        ),
    );
    let pending_timeout =
        probe_gt_repo_group_with(repo, group, &both_404_prior.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                return Ok(detail_json.to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
    assert!(!pending_timeout.ok());
    let mut after_pending_timeout = both_404_prior.clone();
    apply_repo_probe(
        &mut after_pending_timeout,
        &both_404_prior,
        pending_timeout,
        5_000,
    );
    assert_eq!(
        after_pending_timeout.states[&target.path].ci,
        Some(WorktreeCi::Pending),
        "timed-out merged CI read must keep prior Pending verdict rather than pinning None"
    );

    let both_404 =
        probe_gt_repo_group_with(repo, group, &after_pending_timeout.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                return Ok(detail_json.to_owned());
            }
            Err(GtCommandErr::NotFound)
        });
    assert!(both_404.ok());
    let mut pinned_cache = after_pending_timeout.clone();
    apply_repo_probe(&mut pinned_cache, &after_pending_timeout, both_404, 6_000);
    assert!(pinned_cache.repos[repo].ok);
    assert_eq!(pinned_cache.states[&target.path].ci, None);
    assert_eq!(
        pinned_cache.states[&target.path].merge_sha.as_deref(),
        Some("merge")
    );
    let mut detail_reads_after_pin = 0;
    let pinned_pass = probe_gt_repo_group_with(repo, group, &pinned_cache.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        detail_reads_after_pin += 1;
        Ok(String::new())
    });
    assert!(pinned_pass.ok());
    assert_eq!(detail_reads_after_pin, 0);
}

#[test]
fn gt_404_on_pr_list_or_pr_detail_remains_a_failure() {
    let origin = "git@gitea.example.test:org/repo.git";
    let target = gt_target("/repo/feat", "feature");
    let groups = group_targets(vec![target.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();

    let list_404 = probe_gt_repo_group_with(repo, group, &BTreeMap::new(), |_, _, _| {
        Err(GtCommandErr::NotFound)
    });
    assert!(!list_404.ok());
    assert_eq!(list_404.failure_reason, Some(ProbeFailureReason::Error));

    let prior_open = BTreeMap::from([(
        target.path.clone(),
        target.pr_link(
            WorktreePrState::Open,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("sha".to_owned()),
            None,
        ),
    )]);
    let detail_404 = probe_gt_repo_group_with(repo, group, &prior_open, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args.starts_with(&["pr", "list", "--state", "all"]) {
            return Ok(
                r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"closed"}]"#
                    .to_owned(),
            );
        }
        assert_eq!(
            args,
            ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"]
        );
        Err(GtCommandErr::NotFound)
    });
    assert!(!detail_404.ok());
    assert!(detail_404.failed.contains(&target.path));
    assert_eq!(detail_404.failure_reason, Some(ProbeFailureReason::Error));
    assert!(!detail_404.states.contains_key(&target.path));

    let mut branch = gt_target("\0feat", "feat");
    branch.branch_only = true;
    branch.head_sha = None;
    let branch_groups = group_targets(vec![branch]);
    let (branch_repo, branch_group) = branch_groups.first_key_value().unwrap();
    let all_list_404 =
        probe_gt_repo_group_with(branch_repo, branch_group, &BTreeMap::new(), |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            Err(GtCommandErr::NotFound)
        });
    assert!(!all_list_404.ok());
    assert_eq!(all_list_404.failure_reason, Some(ProbeFailureReason::Error));
}

#[test]
fn gt_branch_merged_ci_timeout_keeps_prior_row_even_when_branch_ref_404s() {
    let origin = "git@gitea.example.test:org/repo.git";
    let checkout = gt_target("/repo/local", "local");
    let mut branch = gt_target("\0feature", "feature");
    branch.branch_only = true;
    branch.head_sha = None;
    let groups = group_targets(vec![checkout.clone(), branch.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();

    let prior_row = BranchRow {
        pr: Some(branch.pr_link(
            WorktreePrState::Merged,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("merge".to_owned()),
            Some("merge".to_owned()),
        )),
        ci: None,
        ci_sha: None,
        unread: false,
    };
    let mut prior = PrStateCache::default();
    prior.states.insert(
        checkout.path.clone(),
        checkout.pr_link(
            WorktreePrState::Open,
            1,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("local".to_owned()),
            None,
        ),
    );
    prior.path_repos.insert(checkout.path.clone(), repo.clone());
    prior
        .target_seen
        .insert(checkout.path.clone(), checkout.stamp());
    prior
        .branches
        .entry(repo.clone())
        .or_default()
        .insert("feature".to_owned(), prior_row.clone());

    let detail_json =
        r#"{"state":"closed","merged":true,"merge_commit_sha":"merge","head":{"sha":"head"}}"#;
    let open_list_json = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"local","head_repo":"org/repo","number":1,"state":"open"}]"#;
    let all_list_json = r#"[{"base":"main","created_at":"2026-09-25T08:00:00Z","head":"feature","head_repo":"org/repo","number":42,"state":"closed"}]"#;

    let mut status_calls = Vec::new();
    let timeout_probe = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok(open_list_json.to_owned());
        }
        if args.starts_with(&["pr", "list", "--state", "all"]) {
            return Ok(all_list_json.to_owned());
        }
        if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
            return Ok(detail_json.to_owned());
        }
        status_calls.push(args[1].to_owned());
        if args[1] == "repos/org/repo/commits/local/status" {
            return Ok(r#"{"state":"success","sha":"local"}"#.to_owned());
        }
        if args[1] == "repos/org/repo/commits/feature/status" {
            return Err(GtCommandErr::NotFound);
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(timeout_probe.ok());
    assert!(timeout_probe.unread_ci.contains(&branch.path));
    assert_eq!(
        timeout_probe.states[&checkout.path].ci,
        Some(WorktreeCi::Passing)
    );
    assert_eq!(
        status_calls,
        vec![
            "repos/org/repo/commits/merge/status",
            "repos/org/repo/commits/local/status",
        ]
    );
    let timeout_failed = timeout_probe.failed.clone();
    let mut after_timeout = prior.clone();
    apply_repo_probe(&mut after_timeout, &prior, timeout_probe, 2_000);
    assert!(after_timeout.repos[repo].ok);
    assert_eq!(after_timeout.branches[repo]["feature"], prior_row);
    assert!(
        super::transitions::transitions(&prior, &after_timeout, &groups, &timeout_failed)
            .is_empty()
    );

    let recovery_probe =
        probe_gt_repo_group_with(repo, group, &after_timeout.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok(open_list_json.to_owned());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                return Ok(all_list_json.to_owned());
            }
            if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                return Ok(detail_json.to_owned());
            }
            if args[1] == "repos/org/repo/commits/local/status" {
                return Ok(r#"{"state":"success","sha":"local"}"#.to_owned());
            }
            if args[1] == "repos/org/repo/commits/merge/status" {
                return Ok(r#"{"state":"success","sha":"merge"}"#.to_owned());
            }
            if args[1] == "repos/org/repo/commits/feature/status" {
                return Err(GtCommandErr::NotFound);
            }
            panic!("unexpected gt call: {args:?}")
        });
    assert!(recovery_probe.ok());
    assert!(recovery_probe.unread_ci.is_empty());
    let recovery_failed = recovery_probe.failed.clone();
    let mut after_recovery = after_timeout.clone();
    apply_repo_probe(&mut after_recovery, &after_timeout, recovery_probe, 3_000);
    assert!(after_recovery.repos[repo].ok);
    assert_eq!(after_recovery.branches[repo]["feature"], prior_row);
    assert!(
        super::transitions::transitions(&after_timeout, &after_recovery, &groups, &recovery_failed)
            .is_empty()
    );
}

#[test]
fn gt_checkout_detail_failure_does_not_fall_back_while_404_falls_back_to_list() {
    let origin = "git@gitea.example.test:org/repo.git";
    let target = gt_target("/repo/feat", "feature");
    let groups = group_targets(vec![target.clone()]);
    let (repo, group) = groups.first_key_value().unwrap();

    let mut prior = PrStateCache::default();
    prior.states.insert(
        target.path.clone(),
        target.pr_link(
            WorktreePrState::Open,
            42,
            PrIdentity::default(),
            Some(WorktreeCi::Passing),
            Some("sha".to_owned()),
            None,
        ),
    );
    prior
        .head_seen
        .insert(target.path.clone(), "sha".to_owned());
    prior.path_repos.insert(target.path.clone(), repo.clone());
    prior
        .target_seen
        .insert(target.path.clone(), target.stamp());

    let all_list_42 = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":42,"state":"closed"}]"#;

    for (label, response, expected_reason) in [
        (
            "timeout",
            Err(GtCommandErr::Failed(ProbeFailureReason::Error)),
            ProbeFailureReason::Error,
        ),
        (
            "auth",
            Err(GtCommandErr::Failed(ProbeFailureReason::Auth)),
            ProbeFailureReason::Auth,
        ),
        (
            "unparseable",
            Ok("not-json".to_owned()),
            ProbeFailureReason::Error,
        ),
        (
            "missing-state",
            Ok("{}".to_owned()),
            ProbeFailureReason::Error,
        ),
    ] {
        let mut detail_calls = 0;
        let mut all_list_calls = 0;
        let probe = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                all_list_calls += 1;
                return Ok(all_list_42.to_owned());
            }
            assert_eq!(
                args,
                ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"],
                "{label}"
            );
            detail_calls += 1;
            response.clone()
        });
        assert!(!probe.ok(), "{label}");
        assert!(probe.failed.contains(&target.path), "{label}");
        assert_eq!(probe.failure_reason, Some(expected_reason), "{label}");
        assert_eq!(detail_calls, 1, "{label}");
        assert_eq!(all_list_calls, 0, "{label}");
        let failed = probe.failed.clone();
        let mut next = prior.clone();
        apply_repo_probe(&mut next, &prior, probe, 2_000);
        assert!(!next.repos[repo].ok, "{label}");
        assert_eq!(
            next.repos[repo].failure_reason,
            Some(expected_reason),
            "{label}"
        );
        assert_eq!(
            next.states[&target.path], prior.states[&target.path],
            "{label}"
        );
        assert!(
            super::transitions::transitions(&prior, &next, &groups, &failed).is_empty(),
            "{label}"
        );
    }

    let mut detail_404_calls = Vec::new();
    let mut all_list_404_calls = 0;
    let fallback_same_404 = probe_gt_repo_group_with(repo, group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        if args.starts_with(&["pr", "list", "--state", "all"]) {
            all_list_404_calls += 1;
            return Ok(all_list_42.to_owned());
        }
        detail_404_calls.push(args[1].to_owned());
        Err(GtCommandErr::NotFound)
    });
    assert!(!fallback_same_404.ok());
    assert!(fallback_same_404.failed.contains(&target.path));
    assert_eq!(
        fallback_same_404.failure_reason,
        Some(ProbeFailureReason::Error)
    );
    assert_eq!(all_list_404_calls, 1);
    assert_eq!(
        detail_404_calls,
        vec!["repos/org/repo/pulls/42", "repos/org/repo/pulls/42"]
    );
    let mut after_404 = prior.clone();
    let failed_404 = fallback_same_404.failed.clone();
    apply_repo_probe(&mut after_404, &prior, fallback_same_404, 3_000);
    assert!(!after_404.repos[repo].ok);
    assert_eq!(after_404.states[&target.path], prior.states[&target.path]);
    assert!(super::transitions::transitions(&prior, &after_404, &groups, &failed_404).is_empty());

    let all_list_43 = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":43,"state":"closed"}]"#;
    let fallback_replacement = probe_gt_repo_group_with(
        repo,
        group,
        &prior.states,
        |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                return Ok(all_list_43.to_owned());
            }
            if args == ["api", "repos/org/repo/pulls/42", "-R", origin, "--no-input"] {
                return Err(GtCommandErr::NotFound);
            }
            if args == ["api", "repos/org/repo/pulls/43", "-R", origin, "--no-input"] {
                return Ok(
                    r#"{"state":"closed","merged":true,"merge_commit_sha":"merge43","head":{"sha":"head43"}}"#
                        .to_owned(),
                );
            }
            if args[1] == "repos/org/repo/commits/merge43/status" {
                return Ok(r#"{"state":"success","sha":"merge43"}"#.to_owned());
            }
            panic!("unexpected gt call: {args:?}")
        },
    );
    assert!(fallback_replacement.ok());
    let link = &fallback_replacement.states[&target.path];
    assert_eq!(link.number, Some(43));
    assert_eq!(link.state, WorktreePrState::Merged);
    assert_eq!(link.ci, Some(WorktreeCi::Passing));

    let mut branch = gt_target("\0feature", "feature");
    branch.branch_only = true;
    branch.head_sha = None;
    let branch_groups = group_targets(vec![branch.clone()]);
    let (branch_repo, branch_group) = branch_groups.first_key_value().unwrap();
    let branch_auth_fail =
        probe_gt_repo_group_with(branch_repo, branch_group, &BTreeMap::new(), |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            if args.starts_with(&["pr", "list", "--state", "all"]) {
                return Ok(all_list_42.to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Auth))
        });
    assert!(!branch_auth_fail.ok());
    assert!(branch_auth_fail.failed.contains(&branch.path));
    assert_eq!(
        branch_auth_fail.failure_reason,
        Some(ProbeFailureReason::Auth)
    );
}

#[test]
fn failed_checkout_drops_carried_branch_ci_on_proven_head_change_and_keeps_link() {
    let mut gt_a = gt_target("/repo/work", "branch-a");
    gt_a.head_sha = Some("sha-a".to_owned());
    let mut prior = PrStateCache::default();
    prior
        .branch_ci
        .insert(gt_a.path.clone(), WorktreeCi::Passing);
    prior
        .branch_ci_sha
        .insert(gt_a.path.clone(), "sha-a".to_owned());
    prior
        .head_seen
        .insert(gt_a.path.clone(), "sha-a".to_owned());
    prior
        .path_repos
        .insert(gt_a.path.clone(), gt_a.repo_key.clone());
    prior.target_seen.insert(gt_a.path.clone(), gt_a.stamp());

    let mut gt_b = gt_target("/repo/work", "branch-b");
    gt_b.head_sha = Some("sha-b".to_owned());
    let gt_b_groups = group_targets(vec![gt_b.clone()]);
    let (gt_repo, gt_b_group) = gt_b_groups.first_key_value().unwrap();
    let gt_failed = probe_gt_repo_group_with(gt_repo, gt_b_group, &prior.states, |_, _, args| {
        if args.starts_with(&["pr", "list", "--state", "open"]) {
            return Ok("[]".to_owned());
        }
        Err(GtCommandErr::Failed(ProbeFailureReason::Error))
    });
    assert!(!gt_failed.ok());
    let gt_failed_set = gt_failed.failed.clone();
    let mut gt_moved = prior.clone();
    apply_repo_probe(&mut gt_moved, &prior, gt_failed, 2_000);
    assert!(!gt_moved.repos[gt_repo].ok);
    assert!(!gt_moved.branch_ci.contains_key(&gt_b.path));
    assert!(!gt_moved.branch_ci_sha.contains_key(&gt_b.path));
    assert_eq!(
        gt_moved.head_seen.get(&gt_b.path).map(String::as_str),
        Some("sha-b")
    );
    assert!(
        super::transitions::transitions(&prior, &gt_moved, &gt_b_groups, &gt_failed_set).is_empty()
    );

    let gt_a_groups = group_targets(vec![gt_a.clone()]);
    let (_, gt_a_group) = gt_a_groups.first_key_value().unwrap();
    let gt_same_failed =
        probe_gt_repo_group_with(gt_repo, gt_a_group, &prior.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
    assert!(!gt_same_failed.ok());
    let mut gt_same = prior.clone();
    apply_repo_probe(&mut gt_same, &prior, gt_same_failed, 2_000);
    assert!(!gt_same.repos[gt_repo].ok);
    assert_eq!(
        gt_same.branch_ci.get(&gt_a.path),
        Some(&WorktreeCi::Passing)
    );
    assert_eq!(
        gt_same.branch_ci_sha.get(&gt_a.path).map(String::as_str),
        Some("sha-a")
    );

    let mut legacy_prior = prior.clone();
    legacy_prior.branch_ci_sha.clear();
    let gt_legacy_failed =
        probe_gt_repo_group_with(gt_repo, gt_b_group, &legacy_prior.states, |_, _, args| {
            if args.starts_with(&["pr", "list", "--state", "open"]) {
                return Ok("[]".to_owned());
            }
            Err(GtCommandErr::Failed(ProbeFailureReason::Error))
        });
    let mut gt_legacy = legacy_prior.clone();
    apply_repo_probe(&mut gt_legacy, &legacy_prior, gt_legacy_failed, 2_000);
    assert_eq!(
        gt_legacy.branch_ci.get(&gt_b.path),
        Some(&WorktreeCi::Passing)
    );
    assert!(!gt_legacy.branch_ci_sha.contains_key(&gt_b.path));

    let mut gh_a = target("/repo/gh-work", "feat");
    gh_a.head_sha = Some("sha-a".to_owned());
    let link = gh_a.pr_link(
        WorktreePrState::Open,
        9,
        PrIdentity::default(),
        Some(WorktreeCi::Passing),
        Some("sha-a".to_owned()),
        None,
    );
    let mut gh_prior = PrStateCache::default();
    gh_prior.states.insert(gh_a.path.clone(), link.clone());
    gh_prior
        .branch_ci
        .insert(gh_a.path.clone(), WorktreeCi::Passing);
    gh_prior
        .branch_ci_sha
        .insert(gh_a.path.clone(), "sha-a".to_owned());
    gh_prior
        .head_seen
        .insert(gh_a.path.clone(), "sha-a".to_owned());
    gh_prior
        .path_repos
        .insert(gh_a.path.clone(), gh_a.repo_key.clone());
    gh_prior.target_seen.insert(gh_a.path.clone(), gh_a.stamp());

    let mut gh_b = gh_a.clone();
    gh_b.head_sha = Some("sha-b".to_owned());
    let gh_b_group = repo_group(vec![gh_b.clone()]);
    let gh_failed = failed_repo_group_probe(&gh_b.repo_key, &gh_b_group, ProbeFailureReason::Error);
    let gh_failed_set = gh_failed.failed.clone();
    let gh_groups = BTreeMap::from([(gh_b.repo_key.clone(), gh_b_group)]);
    let mut gh_moved = gh_prior.clone();
    apply_repo_probe(&mut gh_moved, &gh_prior, gh_failed, 2_000);
    assert!(!gh_moved.repos[&gh_b.repo_key].ok);
    assert_eq!(gh_moved.states.get(&gh_b.path), Some(&link));
    assert!(!gh_moved.branch_ci.contains_key(&gh_b.path));
    assert!(!gh_moved.branch_ci_sha.contains_key(&gh_b.path));
    assert!(
        super::transitions::transitions(&gh_prior, &gh_moved, &gh_groups, &gh_failed_set)
            .is_empty()
    );
}

#[test]
fn produce_pr_states_uses_supplied_probe_demand_and_busy_host_skips_demand_work() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixture = HostPrFixture::new();
    let mut state = super::super::ProducerRefreshState::default();
    let demand = BTreeMap::from([(
        fixture.checkout_key.clone(),
        BTreeSet::from(["demanded-branch".to_owned()]),
    )]);
    let seen_branches = Arc::new(std::sync::Mutex::new(BTreeSet::<String>::new()));
    let seen_branches_probe = Arc::clone(&seen_branches);
    let before = crate::harness::schedule::task_record::testkit::read_counts();
    let seeded = super::produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::OneShot,
        &mut state,
        demand.clone(),
        move |repo, group, _| {
            seen_branches_probe
                .lock()
                .unwrap()
                .extend(group.targets.iter().map(|target| target.branch.clone()));
            ok_group_probe(repo, group, WorktreeCi::Pending, Some(10))
        },
    );
    let after_one_shot = crate::harness::schedule::task_record::testkit::read_counts();
    assert_eq!(after_one_shot.0 - before.0, 0);
    assert!(
        seen_branches.lock().unwrap().contains("demanded-branch"),
        "passed probe_demand branches must reach the PR probe"
    );
    assert_eq!(seeded.states[&fixture.checkout_key].number, Some(10));

    fixture.expire_repo(&seeded);
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let probes = Arc::new(AtomicUsize::new(0));
    let probes_bg = Arc::clone(&probes);
    let _ = super::produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        demand.clone(),
        move |repo, group, _| {
            probes_bg.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
            ok_group_probe(repo, group, WorktreeCi::Passing, Some(11))
        },
    );
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("PR worker must start slow probe");
    assert!(state.pr_worker.is_busy());

    let before_busy = crate::disk::parse_cache::testkit::lane_read_counts();
    let during_busy = super::produce_pr_states_with(
        &fixture.snapshot,
        &fixture.runtime,
        super::super::RefreshPass::Host,
        &mut state,
        demand,
        |_, _, _| panic!("busy host pass must not submit a second probe"),
    );
    let after_busy = crate::disk::parse_cache::testkit::lane_read_counts();
    assert_eq!(
        after_busy.0 - before_busy.0,
        1,
        "busy host pass must return pr-state before reading bookings, launched, or diff-stats"
    );
    assert_eq!(after_busy.1 - before_busy.1, 0);
    assert_eq!(during_busy.states[&fixture.checkout_key].number, Some(10));

    let _ = release_tx.send(());
    wait_until_pr_worker_idle(&state);
    assert_eq!(probes.load(Ordering::SeqCst), 1);
}
