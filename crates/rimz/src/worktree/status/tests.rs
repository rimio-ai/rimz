use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::*;
use crate::forge::pr_state::{OpenPrFacts, PrLink, TargetStamp};
use crate::store::snapshot::PrStack;

const PATH: &str = "/repo-worktrees/feat";
const GH_REPO: &str = "gh:github.com:org/repo";
const GT_REPO: &str = "gt:codeberg.org:org/repo";

fn checkout(branch: Option<&str>, head: Option<&str>) -> CheckoutInfo {
    CheckoutInfo {
        path: PathBuf::from(PATH),
        branch: branch.map(str::to_owned),
        head: head.map(str::to_owned),
        default_branch: None,
        base: None,
        ahead: None,
        behind: None,
        owned: true,
        dirty: false,
    }
}

fn gh_forge() -> std::result::Result<(ForgeInfo, String), ForgeMissing> {
    resolve_forge(Some("https://github.com/org/repo.git"))
}

fn gt_forge() -> std::result::Result<(ForgeInfo, String), ForgeMissing> {
    resolve_forge(Some("https://codeberg.org/org/repo.git"))
}

#[test]
fn projects_github_open_pr_facts_stack_and_ci_currency() {
    let link = PrLink {
        open: Some(OpenPrFacts {
            head: "head-1".to_owned(),
            base: Some("main".to_owned()),
            behind_by: Some(3),
            mergeability: Some(SettledMergeability::Mergeable("head-1".to_owned())),
            auto_merge: true,
            review: Some(PrReview::None),
            queue: Some(PrQueueFact::Queued {
                at: "2026-10-03T12:28:46Z".to_owned(),
            }),
        }),
        branch: Some("feat".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(42),
        url: Some("https://github.com/org/repo/pull/42".to_owned()),
        ci: Some(WorktreeCi::Passing),
        ci_sha: Some("head-1".to_owned()),
        merge_sha: None,
        stack: PrStack {
            below: vec![StackPr {
                number: 41,
                url: Some("https://github.com/org/repo/pull/41".to_owned()),
            }],
            above: vec![
                vec![StackPr {
                    number: 43,
                    url: Some("https://github.com/org/repo/pull/43".to_owned()),
                }],
                vec![
                    StackPr {
                        number: 44,
                        url: Some("https://github.com/org/repo/pull/44".to_owned()),
                    },
                    StackPr {
                        number: 45,
                        url: Some("https://github.com/org/repo/pull/45".to_owned()),
                    },
                ],
            ],
        },
    };
    let cache = PrStateCache {
        states: BTreeMap::from([(PATH.to_owned(), link)]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        target_seen: BTreeMap::from([(
            PATH.to_owned(),
            TargetStamp {
                branch: "feat".to_owned(),
                incarnation: None,
            },
        )]),
        ..PrStateCache::default()
    };

    let status = project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    );
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(
        value,
        json!({
            "checkout": {
                "path": PATH,
                "branch": "feat",
                "head": "head-1",
                "default_branch": null,
                "base": null,
                "ahead": null,
                "behind": null,
                "owned": true,
                "dirty": false,
            },
            "forge": {
                "kind": "github",
                "host": "github.com",
                "repo": "org/repo",
                "cli": "gh",
            },
            "pr": {
                "number": 42,
                "url": "https://github.com/org/repo/pull/42",
                "state": "open",
                "base": "main",
                "head": "head-1",
                "head_branch": null,
                "cross_repo": null,
                "review": "none",
                "mergeable": "mergeable",
                "behind_by": 3,
                "auto_merge": true,
                "queue": { "state": "queued", "at": "2026-10-03T12:28:46Z" },
                "stack": {
                    "below": [{"number": 41, "url": "https://github.com/org/repo/pull/41"}],
                    "above": [
                        [{"number": 43, "url": "https://github.com/org/repo/pull/43"}],
                        [
                            {"number": 44, "url": "https://github.com/org/repo/pull/44"},
                            {"number": 45, "url": "https://github.com/org/repo/pull/45"},
                        ],
                    ],
                },
            },
            "ci": { "state": "passing", "sha": "head-1", "current": true },
            "freshness": {
                "state": "read",
                "read_at": "2023-11-14T22:13:20Z",
                "last_ok_at": "2023-11-14T22:13:20Z",
                "last_failure": null,
            },
        })
    );

    // Stale CI when local HEAD moved past ci_sha.
    let moved = project_status(
        checkout(Some("feat"), Some("head-2")),
        None,
        gh_forge(),
        Some(&cache),
    );
    let moved_json = serde_json::to_value(&moved).unwrap();
    assert_eq!(moved_json["ci"]["current"], false);
    assert_eq!(moved_json["ci"]["sha"], "head-1");
}

#[test]
fn projects_gitea_base_only_open_pr_with_unknown_github_fields() {
    let link = PrLink {
        open: Some(OpenPrFacts {
            head: String::new(),
            base: Some("main".to_owned()),
            behind_by: None,
            mergeability: None,
            auto_merge: false,
            review: None,
            queue: None,
        }),
        branch: Some("feat".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(7),
        url: Some("https://codeberg.org/org/repo/pulls/7".to_owned()),
        ci: Some(WorktreeCi::Pending),
        ci_sha: Some("gitea-sha".to_owned()),
        merge_sha: None,
        stack: PrStack::default(),
    };
    let cache = PrStateCache {
        states: BTreeMap::from([(PATH.to_owned(), link)]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GT_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GT_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: None, // old file without last_ok_at_ms
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };

    let value = serde_json::to_value(project_status(
        checkout(Some("feat"), Some("gitea-sha")),
        None,
        gt_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(value["forge"]["kind"], "gitea");
    assert_eq!(value["forge"]["cli"], "gt");
    assert_eq!(value["pr"]["base"], "main");
    assert_eq!(value["pr"]["head"], Value::Null);
    assert_eq!(value["pr"]["review"], Value::Null);
    assert_eq!(value["pr"]["mergeable"], "unknown");
    assert_eq!(value["pr"]["behind_by"], Value::Null);
    assert_eq!(value["pr"]["auto_merge"], Value::Null);
    assert_eq!(value["pr"]["queue"], Value::Null);
    assert_eq!(
        value["ci"],
        json!({"state": "pending", "sha": "gitea-sha", "current": true})
    );
    assert_eq!(value["freshness"]["state"], "read");
    assert_eq!(value["freshness"]["read_at"], "2023-11-14T22:13:20Z");
    assert_eq!(value["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");
}

#[test]
fn merged_pr_excludes_merge_sha_ci_and_branch_ci_uses_branch_ci_sha() {
    let merged_with_merge_ci = PrLink {
        open: None,
        branch: Some("feat".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Merged,
        number: Some(9),
        url: Some("https://github.com/org/repo/pull/9".to_owned()),
        ci: Some(WorktreeCi::Passing),
        ci_sha: Some("merge-sha".to_owned()),
        merge_sha: Some("merge-sha".to_owned()),
        stack: PrStack::default(),
    };
    let mut cache = PrStateCache {
        states: BTreeMap::from([(PATH.to_owned(), merged_with_merge_ci.clone())]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };

    let excluded = serde_json::to_value(project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(excluded["pr"]["state"], "merged");
    assert_eq!(excluded["ci"], Value::Null);

    // Merged PR whose CI fell back to PR head keeps that CI reading.
    let mut head_fallback = merged_with_merge_ci;
    head_fallback.ci_sha = Some("head-1".to_owned());
    cache.states.insert(PATH.to_owned(), head_fallback);
    let kept = serde_json::to_value(project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(
        kept["ci"],
        json!({"state": "passing", "sha": "head-1", "current": true})
    );

    // PR-less branch CI uses branch_ci_sha; missing branch_ci_sha leaves sha null / current
    // false.
    cache.states.clear();
    cache.branch_ci.insert(PATH.to_owned(), WorktreeCi::Failing);
    let no_sha = serde_json::to_value(project_status(
        checkout(Some("main"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(no_sha["pr"], Value::Null);
    assert_eq!(
        no_sha["ci"],
        json!({"state": "failing", "sha": null, "current": false})
    );

    cache
        .branch_ci_sha
        .insert(PATH.to_owned(), "head-1".to_owned());
    let with_sha = serde_json::to_value(project_status(
        checkout(Some("main"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(
        with_sha["ci"],
        json!({"state": "failing", "sha": "head-1", "current": true})
    );
}

#[test]
fn freshness_covers_failures_mismatches_no_room_and_no_forge() {
    // Prior success followed by a failed probe keeps the reading and reports last_failure.
    let cache = PrStateCache {
        branch_ci: BTreeMap::from([(PATH.to_owned(), WorktreeCi::Passing)]),
        branch_ci_sha: BTreeMap::from([(PATH.to_owned(), "head-1".to_owned())]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_060_000,
                ok: false,
                consecutive_failures: 1,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: Some(ProbeFailureReason::Auth),
            },
        )]),
        target_seen: BTreeMap::from([(
            PATH.to_owned(),
            TargetStamp {
                branch: "feat".to_owned(),
                incarnation: None,
            },
        )]),
        ..PrStateCache::default()
    };
    let carried_status = project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    );
    assert_eq!(carried_status.summary().unread, None);
    let carried = serde_json::to_value(&carried_status).unwrap();
    assert_eq!(carried["freshness"]["state"], "read");
    assert!(carried["freshness"].get("reason").is_none());
    assert_eq!(carried["freshness"]["read_at"], "2023-11-14T22:13:20Z");
    assert_eq!(carried["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");
    assert_eq!(
        carried["freshness"]["last_failure"],
        json!({"at": "2023-11-14T22:14:20Z", "reason": "auth"})
    );
    assert_eq!(carried["ci"]["state"], "passing");

    // Branch change invalidates reading while preserving last_ok_at and last_failure.
    let switched_status = project_status(
        checkout(Some("other"), Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    );
    assert_eq!(switched_status.summary().unread, Some("branch-changed"));
    let switched = serde_json::to_value(&switched_status).unwrap();
    assert_eq!(switched["pr"], Value::Null);
    assert_eq!(switched["ci"], Value::Null);
    assert_eq!(switched["freshness"]["state"], "unread");
    assert_eq!(switched["freshness"]["reason"], "branch-changed");
    assert_eq!(switched["freshness"]["read_at"], Value::Null);
    assert_eq!(switched["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");
    assert_eq!(switched["freshness"]["last_failure"]["reason"], "auth");

    // Unbound checkout in a probed repository reports not-probed while keeping repo last_ok_at.
    let unbound = PrStateCache {
        repos: cache.repos.clone(),
        ..PrStateCache::default()
    };
    let unbound_json = serde_json::to_value(project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&unbound),
    ))
    .unwrap();
    assert_eq!(unbound_json["freshness"]["state"], "unread");
    assert_eq!(unbound_json["freshness"]["reason"], "not-probed");
    assert_eq!(unbound_json["freshness"]["read_at"], Value::Null);
    assert_eq!(
        unbound_json["freshness"]["last_ok_at"],
        "2023-11-14T22:13:20Z"
    );
    assert_eq!(unbound_json["freshness"]["last_failure"]["reason"], "auth");

    // Worktree incarnation mismatch invalidates a cached reading as not-probed.
    let mut reincarnated = cache.clone();
    reincarnated.target_seen.get_mut(PATH).unwrap().incarnation =
        Some("2026-01-01T00:00:00Z".parse().unwrap());
    let reborn = serde_json::to_value(project_status(
        checkout(Some("feat"), Some("head-1")),
        Some("2026-02-01T00:00:00Z".parse().unwrap()),
        gh_forge(),
        Some(&reincarnated),
    ))
    .unwrap();
    assert_eq!(reborn["pr"], Value::Null);
    assert_eq!(reborn["ci"], Value::Null);
    assert_eq!(reborn["freshness"]["state"], "unread");
    assert_eq!(reborn["freshness"]["reason"], "not-probed");
    assert_eq!(reborn["freshness"]["read_at"], Value::Null);
    assert_eq!(reborn["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");

    // First-ever failure leaves reading unread with last_ok_at=null and last_failure.
    let first_fail = PrStateCache {
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_060_000,
                ok: false,
                consecutive_failures: 1,
                last_ok_at_ms: None,
                failure_reason: Some(ProbeFailureReason::CliMissing),
            },
        )]),
        ..PrStateCache::default()
    };
    let unread_fail_status = project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&first_fail),
    );
    assert_eq!(unread_fail_status.summary().unread, Some("not-probed"));
    let unread_fail = serde_json::to_value(&unread_fail_status).unwrap();
    assert_eq!(unread_fail["freshness"]["state"], "unread");
    assert_eq!(unread_fail["freshness"]["reason"], "not-probed");
    assert_eq!(unread_fail["freshness"]["last_ok_at"], Value::Null);
    assert_eq!(
        unread_fail["freshness"]["last_failure"]["reason"],
        "cli-missing"
    );

    // Detached HEAD with forge and room reports detached while preserving repo last_ok_at and
    // last_failure.
    let det = project_status(
        checkout(None, Some("head-1")),
        None,
        gh_forge(),
        Some(&cache),
    );
    assert_eq!(det.summary().unread, Some("detached"));
    let det = serde_json::to_value(&det).unwrap();
    assert_eq!(
        (&det["pr"], &det["ci"], &det["freshness"]),
        (
            &Value::Null,
            &Value::Null,
            &json!({
                "state": "unread",
                "reason": "detached",
                "read_at": null,
                "last_ok_at": "2023-11-14T22:13:20Z",
                "last_failure": {"at": "2023-11-14T22:14:20Z", "reason": "auth"},
            }),
        )
    );

    // No-room and no-forge precede detached; summary carries forge-missing when no forge.
    for (branch, origin, has_cache, reason, unread) in [
        (
            None,
            Some("https://github.com/org/repo.git"),
            false,
            "no-room",
            "no-room",
        ),
        (
            Some("feat"),
            Some("https://github.com/org/repo.git"),
            false,
            "no-room",
            "no-room",
        ),
        (None, None, true, "no-forge", "no-origin"),
        (Some("feat"), None, true, "no-forge", "no-origin"),
        (
            Some("feat"),
            Some("https://gitlab.com/org/repo.git"),
            true,
            "no-forge",
            "unsupported-host",
        ),
    ] {
        let status = project_status(
            checkout(branch, Some("head-1")),
            None,
            resolve_forge(origin),
            has_cache.then_some(&cache),
        );
        assert_eq!(status.summary().unread, Some(unread));
        let val = serde_json::to_value(&status).unwrap();
        assert_eq!(val["freshness"]["reason"], reason);
        assert_eq!(val["freshness"]["last_ok_at"], Value::Null);
        assert_eq!(val["freshness"]["last_failure"], Value::Null);
        if reason == "no-forge" {
            assert_eq!(
                (&val["forge"], &val["forge_missing"]),
                (&Value::Null, &json!(unread))
            );
        } else {
            assert_eq!(val["forge"]["repo"], "org/repo");
        }
    }
}

#[test]
fn failed_probe_after_branch_switch_with_carried_branch_ci_is_unread() {
    // Shape written by `sidebar::refresh::pr::apply_repo_probe` when a checkout switches from
    // `main` (which had PR-less `branch_ci`) to `feat` and the next probe fails: `target_seen`
    // drops the mismatched stamp while `branch_ci` and `branch_ci_sha` carry by path.
    let post_failure = PrStateCache {
        branch_ci: BTreeMap::from([(PATH.to_owned(), WorktreeCi::Passing)]),
        branch_ci_sha: BTreeMap::from([(PATH.to_owned(), "head-1".to_owned())]),
        head_seen: BTreeMap::from([(PATH.to_owned(), "head-1".to_owned())]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_060_000,
                ok: false,
                consecutive_failures: 1,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: Some(ProbeFailureReason::Auth),
            },
        )]),
        ..PrStateCache::default()
    };

    let status = project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&post_failure),
    );
    assert_eq!(status.summary().unread, Some("not-probed"));
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(value["pr"], Value::Null);
    assert_eq!(value["ci"], Value::Null);
    assert_eq!(value["freshness"]["state"], "unread");
    assert_eq!(value["freshness"]["reason"], "not-probed");
    assert_eq!(value["freshness"]["read_at"], Value::Null);
    assert_eq!(value["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");
    assert_eq!(value["freshness"]["last_failure"]["reason"], "auth");
}

#[test]
fn checkout_status_projects_supplied_cache_ignoring_disk_file() {
    let repo = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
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
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    }
    let canon = repo.path().canonicalize().unwrap();
    let path_key = canon.to_string_lossy().into_owned();
    let head = String::from_utf8(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&canon)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();

    let state_dir = tempfile::tempdir().unwrap();
    let workspace = crate::ids::WorkspaceId::from_project_root(&canon);
    let runtime = RuntimePaths::under(workspace, state_dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();

    // Disk holds a different reading (PR #111, failing) — simulating a peer/host overwrite
    // between `--fresh` returning and `checkout_status` running.
    let disk_cache = PrStateCache {
        states: BTreeMap::from([(
            path_key.clone(),
            PrLink {
                open: None,
                branch: Some("feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Open,
                number: Some(111),
                url: Some("https://github.com/org/repo/pull/111".to_owned()),
                ci: Some(WorktreeCi::Failing),
                ci_sha: Some(head.clone()),
                merge_sha: None,
                stack: Default::default(),
            },
        )]),
        path_repos: BTreeMap::from([(path_key.clone(), GH_REPO.to_owned())]),
        target_seen: BTreeMap::from([(
            path_key.clone(),
            TargetStamp {
                branch: "feature".to_owned(),
                incarnation: None,
            },
        )]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };
    std::fs::write(
        runtime.pr_state_path(),
        serde_json::to_vec(&disk_cache).unwrap(),
    )
    .unwrap();

    // Supplied snapshot holds PR #222, passing.
    let supplied_cache = PrStateCache {
        states: BTreeMap::from([(
            path_key.clone(),
            PrLink {
                open: None,
                branch: Some("feature".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: None,
                state: WorktreePrState::Open,
                number: Some(222),
                url: Some("https://github.com/org/repo/pull/222".to_owned()),
                ci: Some(WorktreeCi::Passing),
                ci_sha: Some(head.clone()),
                merge_sha: None,
                stack: Default::default(),
            },
        )]),
        path_repos: BTreeMap::from([(path_key.clone(), GH_REPO.to_owned())]),
        target_seen: BTreeMap::from([(
            path_key.clone(),
            TargetStamp {
                branch: "feature".to_owned(),
                incarnation: None,
            },
        )]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_060_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_060_000),
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };
    let supplied = PrStateSnapshot(supplied_cache);

    let from_supplied = checkout_status(&canon, None, Some(&runtime), Some(&supplied)).unwrap();
    let val = serde_json::to_value(&from_supplied).unwrap();
    assert_eq!(val["freshness"]["state"], "read");
    assert_eq!(val["pr"]["number"], 222);
    assert_eq!(val["ci"]["state"], "passing");
    assert_eq!(val["freshness"]["read_at"], "2023-11-14T22:14:20Z");

    // Also prove an evicted empty file on disk does not disturb a supplied snapshot.
    std::fs::write(
        runtime.pr_state_path(),
        serde_json::to_vec(&PrStateCache::default()).unwrap(),
    )
    .unwrap();
    let after_eviction = checkout_status(&canon, None, Some(&runtime), Some(&supplied)).unwrap();
    assert_eq!(after_eviction, from_supplied);

    // Without a supplied snapshot, `checkout_status` reads the disk file.
    let from_disk = checkout_status(&canon, None, Some(&runtime), None).unwrap();
    assert_eq!(from_disk.summary().unread, Some("not-probed"));
}

#[test]
fn pr_identity_projects_head_branch_and_cross_repo_without_falling_back_to_lookup_stamp() {
    let legacy_link = PrLink {
        open: Some(OpenPrFacts {
            head: "head-oid".to_owned(),
            base: Some("main".to_owned()),
            behind_by: None,
            mergeability: None,
            auto_merge: false,
            review: None,
            queue: None,
        }),
        branch: Some("local-lookup-stamp".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(42),
        url: Some("https://github.com/org/repo/pull/42".to_owned()),
        ci: None,
        ci_sha: None,
        merge_sha: None,
        stack: PrStack::default(),
    };
    let mut cache = PrStateCache {
        states: BTreeMap::from([(PATH.to_owned(), legacy_link.clone())]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        target_seen: BTreeMap::from([(
            PATH.to_owned(),
            TargetStamp {
                branch: "local-lookup-stamp".to_owned(),
                incarnation: None,
            },
        )]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        ..PrStateCache::default()
    };

    let legacy_json = serde_json::to_value(project_status(
        checkout(Some("local-lookup-stamp"), Some("head-oid")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(legacy_json["pr"]["head"], "head-oid");
    assert_eq!(legacy_json["pr"]["head_branch"], Value::Null);
    assert_eq!(legacy_json["pr"]["cross_repo"], Value::Null);

    let mut populated = legacy_link;
    populated.head_branch = Some("upstream-head-branch".to_owned());
    populated.cross_repo = Some(true);
    cache.states.insert(PATH.to_owned(), populated);

    let populated_json = serde_json::to_value(project_status(
        checkout(Some("local-lookup-stamp"), Some("head-oid")),
        None,
        gh_forge(),
        Some(&cache),
    ))
    .unwrap();
    assert_eq!(populated_json["pr"]["head"], "head-oid");
    assert_eq!(populated_json["pr"]["head_branch"], "upstream-head-branch");
    assert_eq!(populated_json["pr"]["cross_repo"], true);
}

#[test]
fn project_branch_status_projects_stack_ci_and_unread_cases() {
    use crate::forge::pr_state::BranchRow;

    let open_link = PrLink {
        open: Some(OpenPrFacts {
            head: "branch-head".to_owned(),
            base: Some("stack-base".to_owned()),
            behind_by: Some(2),
            mergeability: Some(SettledMergeability::Mergeable("branch-head".to_owned())),
            auto_merge: false,
            review: Some(PrReview::Approved),
            queue: None,
        }),
        branch: Some("feat".to_owned()),
        head_branch: Some("feat".to_owned()),
        cross_repo: Some(false),
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(42),
        url: Some("https://github.com/org/repo/pull/42".to_owned()),
        ci: Some(WorktreeCi::Passing),
        ci_sha: Some("branch-head".to_owned()),
        merge_sha: None,
        stack: PrStack {
            below: vec![StackPr {
                number: 41,
                url: Some("https://github.com/org/repo/pull/41".to_owned()),
            }],
            above: vec![vec![StackPr {
                number: 43,
                url: Some("https://github.com/org/repo/pull/43".to_owned()),
            }]],
        },
    };
    let merged_link = PrLink {
        open: None,
        branch: Some("merged".to_owned()),
        head_branch: Some("merged".to_owned()),
        cross_repo: Some(false),
        incarnation: None,
        state: WorktreePrState::Merged,
        number: Some(9),
        url: Some("https://github.com/org/repo/pull/9".to_owned()),
        ci: Some(WorktreeCi::Passing),
        ci_sha: Some("merge-sha".to_owned()),
        merge_sha: Some("merge-sha".to_owned()),
        stack: PrStack::default(),
    };
    let cache = PrStateCache {
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        branches: BTreeMap::from([(
            GH_REPO.to_owned(),
            BTreeMap::from([
                (
                    "feat".to_owned(),
                    BranchRow {
                        pr: Some(open_link),
                        ci: Some(WorktreeCi::Failing),
                        ci_sha: Some("older-ref".to_owned()),
                        unread: false,
                    },
                ),
                (
                    "merged".to_owned(),
                    BranchRow {
                        pr: Some(merged_link),
                        ci: Some(WorktreeCi::Failing),
                        ci_sha: Some("branch-tip".to_owned()),
                        unread: false,
                    },
                ),
                ("empty".to_owned(), BranchRow::default()),
                (
                    "placeholder".to_owned(),
                    BranchRow {
                        unread: true,
                        ..BranchRow::default()
                    },
                ),
            ]),
        )]),
        ..PrStateCache::default()
    };

    let status = project_branch_status("feat", Some("branch-head"), gh_forge(), Some(&cache));
    let summary = status.summary();
    assert_eq!(summary.path, None);
    assert_eq!(summary.branch, Some("feat"));
    assert_eq!(summary.pr, Some((Some(42), WorktreePrState::Open)));
    assert_eq!(summary.ci, Some((WorktreeCi::Passing, false)));
    assert_eq!(summary.unread, None);
    let val = serde_json::to_value(&status).unwrap();
    assert!(val.get("checkout").is_none());
    assert_eq!(val["branch"], "feat");
    assert_eq!(val["pr"]["number"], 42);
    assert_eq!(val["pr"]["head_branch"], "feat");
    assert_eq!(val["pr"]["cross_repo"], false);
    assert_eq!(val["pr"]["stack"]["below"][0]["number"], 41);
    assert_eq!(val["pr"]["stack"]["above"][0][0]["number"], 43);
    assert_eq!(
        val["ci"],
        json!({"state": "passing", "sha": "branch-head", "current": true})
    );
    assert_eq!(val["freshness"]["state"], "read");

    let stale = project_branch_status("feat", Some("different-head"), gh_forge(), Some(&cache));
    assert_eq!(stale.summary().ci, Some((WorktreeCi::Passing, true)));
    assert_eq!(
        serde_json::to_value(&stale).unwrap()["ci"]["current"],
        false
    );

    let no_local = project_branch_status("feat", None, gh_forge(), Some(&cache));
    assert_eq!(no_local.summary().ci, Some((WorktreeCi::Passing, false)));
    assert_eq!(
        serde_json::to_value(&no_local).unwrap()["ci"]["current"],
        false
    );

    let merged = project_branch_status("merged", Some("branch-tip"), gh_forge(), Some(&cache));
    let merged_val = serde_json::to_value(&merged).unwrap();
    assert_eq!(merged_val["pr"]["state"], "merged");
    assert_eq!(
        merged_val["ci"],
        json!({"state": "failing", "sha": "branch-tip", "current": true})
    );

    let empty = project_branch_status("empty", None, gh_forge(), Some(&cache));
    let empty_val = serde_json::to_value(&empty).unwrap();
    assert_eq!(empty_val["freshness"]["state"], "read");
    assert_eq!(empty_val["pr"], Value::Null);
    assert_eq!(empty_val["ci"], Value::Null);

    let missing = project_branch_status("missing", None, gh_forge(), Some(&cache));
    assert_eq!(missing.summary().unread, Some("not-probed"));
    let missing_val = serde_json::to_value(&missing).unwrap();
    assert_eq!(missing_val["freshness"]["state"], "unread");
    assert_eq!(missing_val["freshness"]["reason"], "not-probed");
    assert_eq!(missing_val["pr"], Value::Null);
    assert_eq!(missing_val["ci"], Value::Null);

    let placeholder = project_branch_status("placeholder", None, gh_forge(), Some(&cache));
    assert_eq!(placeholder.summary().unread, Some("not-probed"));
    assert_eq!(
        serde_json::to_value(&placeholder).unwrap()["freshness"]["reason"],
        "not-probed"
    );

    let unbound_cache = PrStateCache {
        path_repos: BTreeMap::new(),
        ..cache.clone()
    };
    let unprobed_checkout = project_branch_status(
        "feat",
        Some("branch-head"),
        gh_forge(),
        Some(&unbound_cache),
    );
    assert_eq!(unprobed_checkout.summary().unread, None);
    let unprobed_checkout_val = serde_json::to_value(&unprobed_checkout).unwrap();
    assert_eq!(unprobed_checkout_val["freshness"]["state"], "read");
    assert_eq!(unprobed_checkout_val["pr"]["number"], 42);
    assert_eq!(
        unprobed_checkout_val["freshness"]["read_at"],
        unprobed_checkout_val["freshness"]["last_ok_at"]
    );

    let no_repo_probe_cache = PrStateCache {
        repos: BTreeMap::new(),
        ..cache.clone()
    };
    let no_repo_probe = project_branch_status(
        "feat",
        Some("branch-head"),
        gh_forge(),
        Some(&no_repo_probe_cache),
    );
    assert_eq!(no_repo_probe.summary().unread, Some("not-probed"));
    let no_repo_probe_val = serde_json::to_value(&no_repo_probe).unwrap();
    assert_eq!(no_repo_probe_val["freshness"]["state"], "unread");
    assert_eq!(no_repo_probe_val["freshness"]["reason"], "not-probed");
    assert_eq!(no_repo_probe_val["freshness"]["read_at"], Value::Null);
    assert_eq!(no_repo_probe_val["freshness"]["last_ok_at"], Value::Null);
    assert_eq!(no_repo_probe_val["freshness"]["last_failure"], Value::Null);
    assert_eq!(no_repo_probe_val["pr"], Value::Null);
    assert_eq!(no_repo_probe_val["ci"], Value::Null);

    let failed_first_probe_cache = PrStateCache {
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: false,
                consecutive_failures: 1,
                last_ok_at_ms: None,
                failure_reason: Some(ProbeFailureReason::Auth),
            },
        )]),
        ..cache.clone()
    };
    let failed_first_probe = project_branch_status(
        "feat",
        Some("branch-head"),
        gh_forge(),
        Some(&failed_first_probe_cache),
    );
    assert_eq!(failed_first_probe.summary().unread, Some("not-probed"));
    assert_eq!(failed_first_probe.summary().last_failure, Some("auth"));
    let failed_first_val = serde_json::to_value(&failed_first_probe).unwrap();
    assert_eq!(failed_first_val["freshness"]["state"], "unread");
    assert_eq!(failed_first_val["freshness"]["reason"], "not-probed");
    assert_eq!(failed_first_val["freshness"]["read_at"], Value::Null);
    assert_eq!(failed_first_val["freshness"]["last_ok_at"], Value::Null);
    assert_eq!(
        failed_first_val["freshness"]["last_failure"]["reason"],
        "auth"
    );
    assert_eq!(failed_first_val["pr"], Value::Null);
    assert_eq!(failed_first_val["ci"], Value::Null);

    let no_room = project_branch_status("feat", None, gh_forge(), None);
    assert_eq!(no_room.summary().unread, Some("no-room"));

    let no_forge = project_branch_status("feat", None, resolve_forge(None), Some(&cache));
    assert_eq!(no_forge.summary().unread, Some("no-origin"));
    assert_eq!(
        serde_json::to_value(&no_forge).unwrap()["freshness"]["reason"],
        "no-forge"
    );
}

#[test]
fn project_status_unread_reason_precedence() {
    let failed_probe = RepoProbe {
        refreshed_at_ms: 1_700_000_060_000,
        ok: false,
        consecutive_failures: 1,
        last_ok_at_ms: Some(1_700_000_000_000),
        failure_reason: Some(ProbeFailureReason::Auth),
    };
    let detached_unbound_cache = PrStateCache {
        repos: BTreeMap::from([(GH_REPO.to_owned(), failed_probe.clone())]),
        ..PrStateCache::default()
    };
    let detached_unbound = project_status(
        checkout(None, Some("head-1")),
        None,
        gh_forge(),
        Some(&detached_unbound_cache),
    );
    assert_eq!(detached_unbound.summary().unread, Some("detached"));
    let detached_val = serde_json::to_value(&detached_unbound).unwrap();
    assert_eq!(detached_val["pr"], Value::Null);
    assert_eq!(detached_val["ci"], Value::Null);
    assert_eq!(detached_val["freshness"]["state"], "unread");
    assert_eq!(detached_val["freshness"]["reason"], "detached");
    assert_eq!(detached_val["freshness"]["read_at"], Value::Null);
    assert_eq!(
        detached_val["freshness"]["last_ok_at"],
        "2023-11-14T22:13:20Z"
    );
    assert_eq!(
        detached_val["freshness"]["last_failure"],
        json!({"at": "2023-11-14T22:14:20Z", "reason": "auth"})
    );

    let other_branch_link = PrLink {
        open: None,
        branch: Some("other".to_owned()),
        head_branch: None,
        cross_repo: None,
        incarnation: None,
        state: WorktreePrState::Open,
        number: Some(42),
        url: Some("https://github.com/org/repo/pull/42".to_owned()),
        ci: Some(WorktreeCi::Passing),
        ci_sha: Some("head-1".to_owned()),
        merge_sha: None,
        stack: PrStack::default(),
    };
    let failed_without_seen_cache = PrStateCache {
        states: BTreeMap::from([(PATH.to_owned(), other_branch_link)]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(GH_REPO.to_owned(), failed_probe)]),
        ..PrStateCache::default()
    };
    let failed_without_seen = project_status(
        checkout(Some("feat"), Some("head-1")),
        None,
        gh_forge(),
        Some(&failed_without_seen_cache),
    );
    assert_eq!(failed_without_seen.summary().unread, Some("not-probed"));
    let failed_val = serde_json::to_value(&failed_without_seen).unwrap();
    assert_eq!(failed_val["pr"], Value::Null);
    assert_eq!(failed_val["ci"], Value::Null);
    assert_eq!(failed_val["freshness"]["state"], "unread");
    assert_eq!(failed_val["freshness"]["reason"], "not-probed");
    assert_eq!(failed_val["freshness"]["read_at"], Value::Null);
    assert_eq!(
        failed_val["freshness"]["last_ok_at"],
        "2023-11-14T22:13:20Z"
    );
    assert_eq!(failed_val["freshness"]["last_failure"]["reason"], "auth");

    let old_incarnation: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let new_incarnation: Timestamp = "2026-02-01T00:00:00Z".parse().unwrap();
    let both_differ_cache = PrStateCache {
        states: BTreeMap::from([(
            PATH.to_owned(),
            PrLink {
                open: None,
                branch: Some("feat".to_owned()),
                head_branch: None,
                cross_repo: None,
                incarnation: Some(old_incarnation),
                state: WorktreePrState::Open,
                number: Some(42),
                url: Some("https://github.com/org/repo/pull/42".to_owned()),
                ci: Some(WorktreeCi::Passing),
                ci_sha: Some("head-1".to_owned()),
                merge_sha: None,
                stack: PrStack::default(),
            },
        )]),
        path_repos: BTreeMap::from([(PATH.to_owned(), GH_REPO.to_owned())]),
        repos: BTreeMap::from([(
            GH_REPO.to_owned(),
            RepoProbe {
                refreshed_at_ms: 1_700_000_000_000,
                ok: true,
                consecutive_failures: 0,
                last_ok_at_ms: Some(1_700_000_000_000),
                failure_reason: None,
            },
        )]),
        target_seen: BTreeMap::from([(
            PATH.to_owned(),
            TargetStamp {
                branch: "feat".to_owned(),
                incarnation: Some(old_incarnation),
            },
        )]),
        ..PrStateCache::default()
    };
    let both_differ = project_status(
        checkout(Some("other"), Some("head-1")),
        Some(new_incarnation),
        gh_forge(),
        Some(&both_differ_cache),
    );
    assert_eq!(both_differ.summary().unread, Some("branch-changed"));
    let both_val = serde_json::to_value(&both_differ).unwrap();
    assert_eq!(both_val["pr"], Value::Null);
    assert_eq!(both_val["ci"], Value::Null);
    assert_eq!(both_val["freshness"]["state"], "unread");
    assert_eq!(both_val["freshness"]["reason"], "branch-changed");
    assert_eq!(both_val["freshness"]["read_at"], Value::Null);
    assert_eq!(both_val["freshness"]["last_ok_at"], "2023-11-14T22:13:20Z");
}
