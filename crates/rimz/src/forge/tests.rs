use super::*;

fn open_pr(number: u64, head: &str, base: &str) -> OpenPr {
    OpenPr {
        number,
        head: head.to_owned(),
        base: base.to_owned(),
    }
}

#[test]
fn stack_walks_both_directions_and_stops_at_forks() {
    let mut open = vec![open_pr(522, "lower", "main"), open_pr(530, "own", "lower")];
    let stack = pr_stack(530, &open, |b| b == "main", 8);
    assert_eq!(
        stack.below.iter().map(|p| p.number).collect::<Vec<_>>(),
        [522]
    );
    assert!(stack.above.is_empty());
    open.push(open_pr(540, "upper", "own"));
    let stack = pr_stack(530, &open, |b| b == "main", 8);
    assert_eq!(stack.below[0].number, 522);
    assert_eq!(stack.above[0][0].number, 540);
    open.extend([open_pr(550, "beyond", "upper"), open_pr(541, "fork", "own")]);
    open.reverse();
    let stack = pr_stack(530, &open, |b| b == "main", 8);
    assert_eq!(stack.above.len(), 1);
    assert_eq!(
        stack.above[0].iter().map(|p| p.number).collect::<Vec<_>>(),
        [540, 541]
    );
}

#[test]
fn stack_stops_at_trunk_missing_anchor_cycles_and_depth() {
    let open = vec![
        open_pr(1, "develop", "main"),
        open_pr(2, "own", "develop"),
        open_pr(3, "top", "own"),
    ];
    assert!(pr_stack(99, &open, |_| false, 8).is_empty());
    let stack = pr_stack(2, &open, |b| b == "develop", 8);
    assert!(stack.below.is_empty());
    assert_eq!(stack.above[0][0].number, 3);
    assert!(pr_stack(2, &open, |_| false, 0).is_empty());
    assert_eq!(
        pr_stack(3, &open, |_| false, 1)
            .below
            .iter()
            .map(|p| p.number)
            .collect::<Vec<_>>(),
        [2]
    );
    assert_eq!(pr_stack(1, &open, |_| false, 1).above.len(), 1);
    let cycle = vec![open_pr(1, "a", "b"), open_pr(2, "b", "a")];
    let stack = pr_stack(1, &cycle, |_| false, 8);
    assert_eq!(
        stack.below.iter().map(|p| p.number).collect::<Vec<_>>(),
        [2]
    );
    assert!(stack.above.is_empty());
}

#[test]
fn stack_chooses_highest_duplicate_head_and_orders_bottom_first() {
    let open = vec![
        open_pr(1, "bottom", "main"),
        open_pr(2, "lower", "bottom"),
        open_pr(4, "lower", "bottom"),
        open_pr(5, "own", "lower"),
    ];
    assert_eq!(
        pr_stack(5, &open, |b| b == "main", 8)
            .below
            .iter()
            .map(|p| p.number)
            .collect::<Vec<_>>(),
        [1, 4]
    );
}

#[test]
fn github_stack_open_alias_is_required_and_excludes_forks() {
    let query = github_bulk_query(true, "org/repo", &[], &[], &[]);
    assert!(query.contains("open: pullRequests(first: 100"));
    assert!(query.contains("headRefName baseRefName isCrossRepository"));
    let raw = r#"{"data":{"repository":{"open":{"nodes":[{"number":1,"headRefName":"a","baseRefName":"main","isCrossRepository":false},{"number":2,"headRefName":"b","baseRefName":"a","isCrossRepository":true}]}}}}"#;
    assert_eq!(
        parse_github_bulk_response(true, raw, 0, 0).unwrap().open,
        Some(vec![open_pr(1, "a", "main")])
    );
    assert!(parse_github_bulk_response(true, r#"{"data":{"repository":{}}}"#, 0, 0).is_err());
}

#[test]
fn gt_2_1_0_stack_open_set_excludes_forks_and_deleted_forks() {
    let raw = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"a","head_repo":"org/repo","number":1,"state":"open"},{"base":"a","created_at":"2026-09-25T08:00:00Z","head":"b","head_repo":"ORG/Repo","number":2,"state":"open"},{"base":"b","created_at":"2026-09-25T08:05:00Z","head":"feature","head_repo":"alice/repo","number":3,"state":"open"},{"base":"b","created_at":"2026-09-25T08:10:00Z","head":"deleted-fork","head_repo":"","number":4,"state":"open"},{"base":"b","created_at":"2026-09-25T08:15:00Z","head":"missing-repo","number":5,"state":"open"}]"#;
    let (links, open) = parse_gt_pr_list(raw, Some("org/repo")).unwrap();
    assert_eq!(open, [open_pr(1, "a", "main"), open_pr(2, "b", "a")]);
    assert_eq!(links["feature"].number, 3);
}

#[test]
fn parses_bare_number_without_forge() {
    assert_eq!(
        parse(" 42 ").expect("parse PR number"),
        PrTarget {
            number: 42,
            forge: None,
            host: None,
            repo: None,
        }
    );
}

#[test]
fn parses_github_style_urls() {
    assert_eq!(
        parse("https://github.com/org/repo/pull/123").expect("github URL"),
        PrTarget {
            number: 123,
            forge: Some(Forge::GitHubStyle),
            host: Some("github.com".to_owned()),
            repo: Some("org/repo".to_owned()),
        }
    );
    assert_eq!(
        parse("https://gitea.example.test/org/repo/pulls/7").expect("gitea URL"),
        PrTarget {
            number: 7,
            forge: Some(Forge::GitHubStyle),
            host: Some("gitea.example.test".to_owned()),
            repo: Some("org/repo".to_owned()),
        }
    );
}

#[test]
fn parses_gitlab_urls() {
    assert_eq!(
        parse("https://GitLab.com/org/team/repo.git/-/merge_requests/9").expect("gitlab URL"),
        PrTarget {
            number: 9,
            forge: Some(Forge::GitLab),
            host: Some("gitlab.com".to_owned()),
            repo: Some("org/team/repo".to_owned()),
        }
    );
}

#[test]
fn compares_pr_url_identity_with_origin() {
    let target = parse("https://github.com/Org/Repo/pull/7").unwrap();

    let origin = RemoteRepo::parse("git@github.com:org/repo.git").unwrap();
    assert!(origin.matches_target(&target));
    let origin = RemoteRepo::parse("ssh://git@github.com/other/repo.git").unwrap();
    assert!(!origin.matches_target(&target));
    let origin = RemoteRepo::parse("git@gitlab.com:org/repo.git").unwrap();
    assert!(!origin.matches_target(&target));
    let origin = RemoteRepo::parse("git@gitlab.com:other/repo.git").unwrap();
    assert!(origin.matches_target(&parse("7").unwrap()));
    let origin = RemoteRepo::parse("git@github.com:org/team/repo.git").unwrap();
    assert!(origin.matches_target(&parse("https://GITHUB.com/Org/Team/Repo/pull/7").unwrap()));
}

#[test]
fn maps_remote_hosts_to_forge() {
    for remote in [
        "https://github.com/org/repo.git",
        "git@github.com:org/repo.git",
        "https://gitea.example.test/org/repo.git",
        "git@gitea.example.test:org/repo.git",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).unwrap().forge(),
            Forge::GitHubStyle,
            "{remote}"
        );
    }
    for remote in [
        "https://gitlab.com/org/repo.git",
        "git@gitlab.com:org/repo.git",
        "ssh://git@gitlab.example.test/org/repo.git",
        "ssh://git@gitlab.example.test:2222/org/repo.git",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).unwrap().forge(),
            Forge::GitLab,
            "{remote}"
        );
    }
}

#[test]
fn maps_remote_hosts_to_forge_cli() {
    for remote in [
        "https://github.com/org/repo.git",
        "git@github.com:org/repo.git",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).and_then(|repo| repo.forge_cli()),
            Some(ForgeCli::Gh),
            "{remote}"
        );
    }
    for remote in [
        "https://gitea.example.test/org/repo.git",
        "git@forgejo.example.test:org/repo.git",
        "https://codeberg.org/org/repo.git",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).and_then(|repo| repo.forge_cli()),
            Some(ForgeCli::Gt),
            "{remote}"
        );
    }
    for remote in [
        "https://gitlab.com/org/repo.git",
        "https://example.test/org/repo.git",
        "/tmp/gitea.example.test/org/repo.git",
        "https:///gitea.example.test/org/repo.git",
        "codeberg/repo",
        "https://gitea.example.test/repo.git",
        "not-a-remote",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).and_then(|repo| repo.forge_cli()),
            None,
            "{remote}"
        );
    }
}

#[test]
fn extracts_remote_repo_slug() {
    for (remote, slug) in [
        ("git@gitea-ssh.example.test:owner/repo.git", "owner/repo"),
        ("https://gitea.example.test/owner/repo.git", "owner/repo"),
        ("ssh://git@host:2222/owner/repo.git", "owner/repo"),
        ("git@host:owner/repo", "owner/repo"),
        ("https://host/owner/repo/", "owner/repo"),
        ("git@host:owner/team/repo.git", "owner/team/repo"),
        (
            "ssh://build@host:2222/owner/team/repo.git",
            "owner/team/repo",
        ),
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).unwrap().repo_slug(),
            Some(slug),
            "{remote}"
        );
    }
}

#[test]
fn rejects_remote_repo_slug_without_owner_repo_path() {
    for remote in [
        "",
        "git@gitea-ssh.example.test",
        "not-a-remote",
        "/tmp/repo",
        "https://host/repo.git",
        "https:///owner/repo.git",
    ] {
        assert_eq!(
            RemoteRepo::parse(remote).and_then(|repo| repo.repo_slug),
            None,
            "{remote}"
        );
    }
}

#[test]
fn parses_gh_pr_heads() {
    assert_eq!(
        parse_gh_pr_view_json(
            r#"{
                "headRefName":"feature",
                "headRepository":{"name":"repo"},
                "headRepositoryOwner":{"login":"org"},
                "isCrossRepository":false
            }"#
        )
        .unwrap(),
        PrHead {
            branch: "feature".to_owned(),
            owner: Some("org".to_owned()),
            repo_full_name: Some("org/repo".to_owned()),
            is_cross_repository: Some(false),
        }
    );
    assert_eq!(
        parse_gh_pr_view_json(
            r#"{
                "headRefName":"fork-work",
                "headRepository":{"name":"fork"},
                "headRepositoryOwner":{"login":"alice"}
            }"#
        )
        .unwrap()
        .repo_full_name
        .as_deref(),
        Some("alice/fork")
    );
}

#[test]
fn remote_repo_origin_url_takes_a_form_gt_accepts() {
    let cases = [
        (
            "https://gitea.example.test/org/repo.git",
            "https://gitea.example.test/org/repo.git",
        ),
        (
            "https://user:secret@gitea.example.test/org/repo.git",
            "https://gitea.example.test/org/repo.git",
        ),
        (
            "https://user@gitea.example.test/org/repo.git",
            "https://gitea.example.test/org/repo.git",
        ),
        (
            "https://:secret@gitea.example.test/org/repo.git",
            "https://gitea.example.test/org/repo.git",
        ),
        (
            "https://@gitea.example.test/org/repo.git",
            "https://gitea.example.test/org/repo.git",
        ),
        (
            "http://user:pass@gitea.example.test:3000/base/org/repo.git",
            "http://gitea.example.test:3000/base/org/repo.git",
        ),
        (
            "git@gitea.example.test:org/repo.git",
            "git@gitea.example.test:org/repo.git",
        ),
        (
            "ssh://git@gitea.example.test:22/org/repo.git",
            "ssh://git@gitea.example.test:22/org/repo.git",
        ),
        (
            "ssh://git@gitea.example.test:2222/org/repo.git",
            "ssh://git@gitea.example.test:2222/org/repo.git",
        ),
        (
            "ssh://git:secret@gitea.example.test:22/org/repo.git",
            "ssh://git@gitea.example.test:22/org/repo.git",
        ),
        (
            "git+ssh://git@gitea.example.test/org/repo.git",
            "ssh://git@gitea.example.test/org/repo.git",
        ),
        (
            "ssh+git://git:secret@gitea.example.test/org/repo.git",
            "ssh://git@gitea.example.test/org/repo.git",
        ),
    ];
    let actual: Vec<(&str, String)> = cases
        .iter()
        .map(|(raw, _)| (*raw, RemoteRepo::parse(raw).unwrap().origin_url()))
        .collect();
    let expected: Vec<(&str, String)> = cases
        .iter()
        .map(|(raw, expected)| (*raw, (*expected).to_owned()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn parses_gt_pr_heads() {
    assert_eq!(
        parse_gt_pr_head_json(
            r#"{
                "head":{"label":"feature","ref":"refs/pull/1/head","sha":"abc123","repo_id":1,"repo":{"full_name":"org/repo","owner":{"login":"org"}}},
                "base":{"label":"main","ref":"main","sha":"def456","repo_id":1,"repo":{"full_name":"ORG/Repo"}}
            }"#
        )
        .unwrap(),
        PrHead {
            branch: "feature".to_owned(),
            owner: Some("org".to_owned()),
            repo_full_name: Some("org/repo".to_owned()),
            is_cross_repository: Some(false),
        }
    );
    assert_eq!(
        parse_gt_pr_head_json(
            r#"{
                "head":{"label":"feature","ref":"refs/pull/1/head","sha":"abc123","repo_id":2,"repo":{"full_name":"alice/fork","owner":{"login":"alice"}}},
                "base":{"label":"main","ref":"main","sha":"def456","repo_id":1,"repo":{"full_name":"org/repo"}}
            }"#
        )
        .unwrap(),
        PrHead {
            branch: "feature".to_owned(),
            owner: Some("alice".to_owned()),
            repo_full_name: Some("alice/fork".to_owned()),
            is_cross_repository: Some(true),
        }
    );
    assert_eq!(
        parse_gt_pr_head_json(
            r#"{
                "head":{"label":"feature","ref":"refs/pull/1/head","repo":null},
                "base":{"label":"main","ref":"main","repo":{"full_name":"org/repo"}}
            }"#
        )
        .unwrap(),
        PrHead {
            branch: "feature".to_owned(),
            owner: None,
            repo_full_name: None,
            is_cross_repository: None,
        }
    );
    assert_eq!(
        parse_gt_pr_head_json(r#"{"head":{"label":"feature","repo":{"full_name":"org/repo"}}}"#)
            .unwrap(),
        PrHead {
            branch: "feature".to_owned(),
            owner: Some("org".to_owned()),
            repo_full_name: Some("org/repo".to_owned()),
            is_cross_repository: None,
        }
    );
    assert!(
        parse_gt_pr_head_json(
            r#"{"head":"feat/native-boros-adapter","head_sha":"9c94455afb3cd7a58a6403e8e5cb423e6cdaa52d"}"#
        )
        .unwrap_err()
        .contains("gt PR payload")
    );
    assert_eq!(
        parse_gt_pr_head_json(r#"{"head":{"label":"","ref":"refs/pull/1/head"}}"#).unwrap_err(),
        "gt PR head branch is empty"
    );
}

#[test]
fn builds_sibling_repo_urls() {
    for (origin, expected) in [
        (
            "https://github.com/org/repo.git",
            "https://github.com/alice/fork.git",
        ),
        (
            "ssh://build@host:2222/org/team/repo.git",
            "ssh://build@host:2222/alice/fork.git",
        ),
        ("git@host:org/team/repo.git", "git@host:alice/fork.git"),
        ("host/org/repo", "host/alice/fork"),
    ] {
        assert_eq!(
            RemoteRepo::parse(origin)
                .unwrap()
                .sibling_url("alice/fork")
                .as_deref(),
            Some(expected),
            "{origin}"
        );
    }
    assert_eq!(
        RemoteRepo::parse("https://host/org/repo.git")
            .unwrap()
            .sibling_url(" /alice/fork/ ")
            .as_deref(),
        Some("https://host/alice/fork.git")
    );
    assert!(RemoteRepo::parse("/tmp/origin.git").is_none());
}

#[test]
fn builds_pull_request_web_urls() {
    for (remote, expected) in [
        (
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/pull/91",
        ),
        (
            "git@github.com:org/repo.git",
            "https://github.com/org/repo/pull/91",
        ),
        (
            "git@gitea.example.test:org/repo.git",
            "https://gitea.example.test/org/repo/pulls/91",
        ),
        (
            "git@gitlab.com:org/repo.git",
            "https://gitlab.com/org/repo/-/merge_requests/91",
        ),
    ] {
        assert_eq!(
            RemoteRepo::parse(remote)
                .and_then(|repo| repo.pr_web_url(91))
                .as_deref(),
            Some(expected),
            "{remote}"
        );
    }
    assert_eq!(
        RemoteRepo::parse("https://github.com/repo.git").and_then(|repo| repo.pr_web_url(91)),
        None
    );
}

#[test]
fn builds_checks_web_urls() {
    for (remote, expected) in [
        (
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/commit/abc123/checks",
        ),
        (
            "git@github.com:org/repo.git",
            "https://github.com/org/repo/commit/abc123/checks",
        ),
        (
            "git@gitea.example.test:org/repo.git",
            "https://gitea.example.test/org/repo/commit/abc123",
        ),
        (
            "https://codeberg.org/org/repo.git",
            "https://codeberg.org/org/repo/commit/abc123",
        ),
    ] {
        assert_eq!(
            RemoteRepo::parse(remote)
                .and_then(|repo| repo.checks_web_url("abc123"))
                .as_deref(),
            Some(expected),
            "{remote}"
        );
    }
    for remote in ["https://github.com/repo.git", "git@gitlab.com:org/repo.git"] {
        assert_eq!(
            RemoteRepo::parse(remote).and_then(|repo| repo.checks_web_url("abc123")),
            None
        );
    }
}

#[test]
fn builds_github_bulk_query_with_ordered_escaped_aliases() {
    let query = github_bulk_query(
        false,
        "org/repo",
        &["feature", "quote\"branch"],
        &["head-one", "head\"two"],
        &[],
    );

    assert!(query.starts_with(r#"query { repository(owner: "org", name: "repo") {"#));
    assert!(query.contains(
        r#"pr0: pullRequests(first: 10, headRefName: "feature", states: [OPEN, MERGED, CLOSED]"#
    ));
    assert!(query.contains(
        "nodes { number state createdAt headRefName isCrossRepository statusCheckRollup"
    ));
    assert!(query.contains("statusCheckRollup { state commit { oid } } mergeCommit"));
    assert!(query.contains(r#"pr1: pullRequests(first: 10, headRefName: "quote\"branch""#));
    assert!(query.contains(r#"sha0: object(oid: "head-one")"#));
    assert!(query.contains(r#"sha1: object(oid: "head\"two")"#));
    assert!(
        query.contains(r#"facts0: pullRequests(first: 1, headRefName: "feature", states: [OPEN]"#)
    );
    assert!(query.contains(r#"baseRef { name compare(headRef: "quote\"branch") { behindBy } }"#));
    assert_eq!(
        query
            .matches("headRefOid mergeable isCrossRepository")
            .count(),
        2
    );
    assert_eq!(query.matches("pullRequests(").count(), 4);
    assert_eq!(query.matches(": object(").count(), 2);
    let queue_fields = "mergeQueueEntry { enqueuedAt } autoMergeRequest { enabledAt } timelineItems(last: 1, itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) { nodes { ... on RemovedFromMergeQueueEvent { createdAt reason beforeCommit { oid } } } }";
    let facts = query.split("facts").skip(1).map(|alias| {
        alias
            .split(" pr1:")
            .next()
            .unwrap()
            .split(" sha0:")
            .next()
            .unwrap()
    });
    assert_eq!(facts.clone().count(), 2);
    assert!(facts.clone().all(|alias| alias.contains(queue_fields)));
    assert_eq!(query.matches(queue_fields).count(), 2);
    assert_eq!(query.matches("mergeQueueEntry").count(), 2);
    assert_eq!(query.matches("timelineItems").count(), 2);
    assert_eq!(
        (
            query.matches("isDraft").count(),
            query.matches("reviewDecision").count(),
            facts
                .filter(|alias| alias.contains("isDraft reviewDecision"))
                .count(),
        ),
        (2, 2, 2),
        "review fields belong to each existing facts alias: {query}"
    );
    let suites_fields = "checkSuites(last: 20) { nodes { status conclusion checkRuns { totalCount } workflowRun { runNumber workflow { id } } } }";
    assert_eq!(
        query.matches("checkSuites(").count(),
        2,
        "only sha aliases carry checkSuites when no ref alias is requested: {query}"
    );
    assert_eq!(
        query.matches(suites_fields).count(),
        2,
        "each sha alias requests the last 20 suites with run number and workflow id: {query}"
    );
    for alias in ["pr0:", "pr1:", "facts0:", "facts1:"] {
        let segment = query.split(alias).nth(1).unwrap();
        let next_alias = [" pr1:", " facts0:", " facts1:", " sha0:"]
            .into_iter()
            .filter_map(|marker| segment.find(marker))
            .min()
            .unwrap_or(segment.len());
        assert!(
            !segment[..next_alias].contains("checkSuites"),
            "{alias} must not query checkSuites: {query}"
        );
    }
    let with_ref = github_bulk_query(false, "org/repo", &["feature"], &["head-one"], &[0]);
    let ref_segment = with_ref
        .split("ref0:")
        .nth(1)
        .unwrap()
        .split(" pr0:")
        .next()
        .unwrap();
    let pr_segment = with_ref
        .split("pr0:")
        .nth(1)
        .unwrap()
        .split(" facts0:")
        .next()
        .unwrap();
    let sha_segment = with_ref.split("sha0:").nth(1).unwrap();
    assert!(ref_segment.contains(suites_fields), "{with_ref}");
    assert!(sha_segment.contains(suites_fields), "{with_ref}");
    assert!(!pr_segment.contains("checkSuites"), "{with_ref}");
    assert_eq!(with_ref.matches("checkSuites(").count(), 2, "{with_ref}");
    assert_eq!(
        github_bulk_query(false, "org/repo", &[], &[], &[]),
        r#"query { repository(owner: "org", name: "repo") { id } }"#
    );
}

#[test]
fn parses_github_review_and_auto_merge_facts() {
    use serde_json::json;

    let mut readings = Vec::new();
    let mut expected = Vec::new();
    for (draft, decision, review) in [
        (Some(true), Some("CHANGES_REQUESTED"), Some("draft")),
        (Some(true), Some("REVIEW_REQUIRED"), Some("draft")),
        (Some(true), Some("APPROVED"), Some("draft")),
        (Some(true), None, Some("draft")),
        (
            Some(false),
            Some("CHANGES_REQUESTED"),
            Some("changes_requested"),
        ),
        (Some(false), Some("REVIEW_REQUIRED"), Some("required")),
        (Some(false), Some("APPROVED"), Some("approved")),
        (Some(false), None, Some("none")),
        (None, Some("APPROVED"), None),
        (None, None, None),
    ] {
        for request in [
            json!(null),
            json!({}),
            json!({"enabledAt": "2026-10-03T13:00:00Z"}),
        ] {
            let mut facts = json!({"number": 42, "headRefOid": "head-a",
                "mergeable": "MERGEABLE", "isCrossRepository": false,
                "baseRef": null, "reviewDecision": decision, "autoMergeRequest": request});
            if let Some(draft) = draft {
                facts["isDraft"] = json!(draft);
            }
            let raw = json!({"data": {"repository": {
                "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
                "facts0": {"nodes": [facts]}
            }}});
            let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
            let open = serde_json::to_value(&response.prs[0].as_ref().unwrap().open).unwrap();
            readings.push((open["review"].clone(), open["auto_merge"].clone()));
            expected.push((
                json!(review),
                if request.is_null() {
                    json!(null)
                } else {
                    json!(true)
                },
            ));
        }
    }
    assert_eq!(readings, expected);
}

#[test]
fn github_review_errors_are_scoped() {
    use serde_json::json;

    let mut readings = Vec::new();
    for draft in [false, true] {
        let facts = |number, is_draft| {
            json!({"number": number, "headRefOid": "head-a",
            "mergeable": "CONFLICTING", "isCrossRepository": false,
            "baseRef": {"name": "main", "compare": {"behindBy": 2}},
            "isDraft": is_draft, "reviewDecision": "APPROVED",
            "mergeQueueEntry": {"enqueuedAt": "2026-10-03T13:00:00Z"},
            "autoMergeRequest": {}})
        };
        let raw = json!({"data": {"repository": {
            "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
            "facts0": {"nodes": [facts(42, draft)]},
            "pr1": {"nodes": [{"number": 43, "state": "OPEN"}]},
            "facts1": {"nodes": [facts(43, false)]}
        }}, "errors": [{"path": ["repository", "facts0", "nodes", 0, "reviewDecision"],
            "message": "Review decision is unavailable"}]});
        let response = parse_github_bulk_response(false, &raw.to_string(), 2, 0).unwrap();
        let open = |index: usize| {
            serde_json::to_value(&response.prs[index].as_ref().unwrap().open).unwrap()
        };
        let first = open(0);
        readings.push((
            first["review"].clone(),
            open(1)["review"].clone(),
            first["mergeability"].clone(),
            first["queue"].clone(),
            first["auto_merge"].clone(),
        ));
    }
    let expected = [json!(null), json!("draft")].map(|review| {
        (
            review,
            json!("approved"),
            json!({"state": "conflicting", "head": "head-a"}),
            json!({"state": "queued", "at": "2026-10-03T13:00:00Z"}),
            json!(true),
        )
    });
    assert_eq!(readings, expected);
}

#[test]
fn parses_github_merge_queue_facts() {
    use pr_state::PrQueueFact;
    use serde_json::json;

    let removal = |reason: Value, commit: Value| json!({"nodes": [null, {"createdAt": "2026-10-03T12:46:03Z", "reason": reason, "beforeCommit": commit}]});
    let dequeued = |reason: Option<&str>, commit: Option<&str>| {
        Some(PrQueueFact::Dequeued {
            at: "2026-10-03T12:46:03Z".into(),
            reason: reason.map(str::to_owned),
            commit: commit.map(str::to_owned),
        })
    };
    let queued = Some(PrQueueFact::Queued {
        at: "2026-10-03T12:28:46Z".into(),
    });
    let entry = json!({"enqueuedAt": "2026-10-03T12:28:46Z"});
    for (label, queue_entry, timeline, request, expected) in [
        ("absent fields", None, None, None, None),
        (
            "never queued",
            Some(json!(null)),
            Some(json!({"nodes": []})),
            None,
            None,
        ),
        (
            "null nodes",
            Some(json!(null)),
            Some(json!({"nodes": null})),
            None,
            None,
        ),
        (
            "queued",
            Some(entry.clone()),
            Some(json!({"nodes": []})),
            None,
            queued.clone(),
        ),
        (
            "re-queued after a removal",
            Some(entry.clone()),
            Some(removal(json!("failed_checks"), json!({"oid": "queue-a"}))),
            None,
            queued.clone(),
        ),
        (
            "failed checks",
            Some(json!(null)),
            Some(removal(json!("failed_checks"), json!({"oid": "queue-a"}))),
            None,
            dequeued(Some("failed_checks"), Some("queue-a")),
        ),
        (
            "manual",
            Some(json!(null)),
            Some(removal(json!("manual"), json!(null))),
            None,
            dequeued(Some("manual"), None),
        ),
        (
            "a reason this build has never seen",
            Some(json!(null)),
            Some(removal(json!("queue_cleared"), json!(null))),
            None,
            dequeued(Some("queue_cleared"), None),
        ),
        (
            "no reason",
            Some(json!(null)),
            Some(removal(json!(null), json!(null))),
            None,
            dequeued(None, None),
        ),
        (
            "merged",
            Some(json!(null)),
            Some(removal(json!("merged"), json!({"oid": "queue-a"}))),
            None,
            None,
        ),
        (
            "request enabled before removal",
            None,
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({"enabledAt": "2026-10-03T12:46:02Z"})),
            dequeued(Some("failed_checks"), None),
        ),
        (
            "request enabled at removal",
            None,
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({"enabledAt": "2026-10-03T12:46:03Z"})),
            dequeued(Some("failed_checks"), None),
        ),
        (
            "request with null enabledAt",
            None,
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({"enabledAt": null})),
            dequeued(Some("failed_checks"), None),
        ),
        (
            "request without enabledAt",
            None,
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({})),
            dequeued(Some("failed_checks"), None),
        ),
        (
            "request with unparseable enabledAt",
            None,
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({"enabledAt": "not a timestamp"})),
            dequeued(Some("failed_checks"), None),
        ),
        (
            "removal with unparseable createdAt",
            None,
            Some(json!({"nodes": [{"createdAt": "not a timestamp", "reason": "failed_checks"}]})),
            Some(json!({"enabledAt": "2026-10-03T12:46:04Z"})),
            Some(PrQueueFact::Dequeued {
                at: "not a timestamp".into(),
                reason: Some("failed_checks".into()),
                commit: None,
            }),
        ),
        (
            "queue entry takes precedence over request",
            Some(entry),
            Some(removal(json!("failed_checks"), json!(null))),
            Some(json!({"enabledAt": "2026-10-03T12:46:04Z"})),
            queued,
        ),
        (
            "request without removal",
            None,
            None,
            Some(json!({"enabledAt": "2026-10-03T12:46:04Z"})),
            None,
        ),
        (
            "merged removal followed by request",
            None,
            Some(removal(json!("merged"), json!(null))),
            Some(json!({"enabledAt": "2026-10-03T12:46:04Z"})),
            None,
        ),
        (
            "re-armed after failed checks",
            None,
            Some(removal(json!("failed_checks"), json!({"oid": "queue-a"}))),
            Some(json!({"enabledAt": "2026-10-03T12:46:04Z"})),
            None,
        ),
    ] {
        let mut facts = json!({"number": 42, "headRefOid": "head-a", "mergeable": "MERGEABLE",
            "isCrossRepository": false, "baseRef": null});
        if let Some(queue_entry) = queue_entry {
            facts["mergeQueueEntry"] = queue_entry;
        }
        if let Some(timeline) = timeline {
            facts["timelineItems"] = timeline;
        }
        if let Some(request) = request {
            facts["autoMergeRequest"] = request;
        }
        let raw = json!({"data": {"repository": {
            "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
            "facts0": {"nodes": [facts]}
        }}});
        let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
        let open = response.prs[0].as_ref().unwrap().open.as_ref().unwrap();
        assert_eq!(open.queue, expected, "{label}");
    }
}

#[test]
fn parses_github_open_pr_facts_and_unknown_bases() {
    use pr_state::{OpenPrFacts, SettledMergeability};
    use serde_json::json;

    for (mergeable, expected) in [
        (
            "CONFLICTING",
            Some(SettledMergeability::Conflicting("head-a".into())),
        ),
        (
            "MERGEABLE",
            Some(SettledMergeability::Mergeable("head-a".into())),
        ),
        ("UNKNOWN", None),
    ] {
        for (base_ref, base, behind_by) in [
            (
                json!({"name": "main", "compare": {"behindBy": 3}}),
                Some("main".into()),
                Some(3),
            ),
            (
                json!({"name": "main", "compare": null}),
                Some("main".into()),
                None,
            ),
            (json!(null), None, None),
        ] {
            let raw = json!({"data": {"repository": {
                "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
                "facts0": {"nodes": [{"number": 42, "headRefOid": "head-a", "mergeable": mergeable, "isCrossRepository": false, "baseRef": base_ref}]}
            }}});
            let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
            assert_eq!(
                response.prs[0].as_ref().unwrap().open,
                Some(OpenPrFacts {
                    head: "head-a".into(),
                    base,
                    behind_by,
                    mergeability: expected.clone(),
                    auto_merge: false,
                    review: None,
                    queue: None,
                })
            );
        }
    }
}

#[test]
fn github_facts_errors_are_scoped() {
    use serde_json::json;

    let mut raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 14519, "state": "OPEN"}]},
        "facts0": {"nodes": [{"number": 14519, "headRefOid": "head-a",
            "mergeable": "CONFLICTING", "isCrossRepository": false,
            "isDraft": false, "reviewDecision": "APPROVED",
            "baseRef": {"name": "trunk", "compare": null}}]}
    }}, "errors": [{"type": "NOT_FOUND",
        "path": ["repository", "facts0", "nodes", 0, "baseRef", "compare"],
        "message": "Could not resolve head ref 'document-search-operator-support'."}]});
    let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    let pr = response.prs[0].as_ref().unwrap();
    assert_eq!(pr.number, 14519);
    let facts = pr.open.as_ref().unwrap();
    assert_eq!(serde_json::to_value(facts).unwrap()["review"], "approved");
    assert_eq!(facts.behind_by, None);
    assert_eq!(
        facts.mergeability,
        Some(pr_state::SettledMergeability::Conflicting("head-a".into()))
    );
    raw["data"]["repository"]["facts0"]["nodes"][0]["baseRef"]["compare"] = json!({"behindBy": 7});
    assert_eq!(
        parse_github_bulk_response(false, &raw.to_string(), 1, 0)
            .unwrap()
            .prs[0]
            .as_ref()
            .unwrap()
            .open
            .as_ref()
            .unwrap()
            .behind_by,
        None
    );
    for path in [
        json!(["repository", "pr0"]),
        json!(["repository", "sha0"]),
        json!(["repository", "facts9"]),
        json!(null),
    ] {
        raw["errors"][0]["path"] = path;
        assert!(parse_github_bulk_response(false, &raw.to_string(), 1, 0).is_err());
    }
}

#[test]
fn github_check_suite_errors_cost_only_the_fallback() {
    use serde_json::json;

    let suites = json!({"nodes": [{"status": "COMPLETED", "conclusion": "FAILURE",
        "checkRuns": {"totalCount": 12}, "workflowRun": null}]});
    let forbidden = |alias: &str| {
        json!({"type": "FORBIDDEN",
            "path": ["repository", alias, "checkSuites", "nodes", 0, "workflowRun"],
            "message": "Resource not accessible by personal access token"})
    };
    let mut raw = json!({"data": {"repository": {
        "sha0": {"oid": "head-a", "statusCheckRollup": {"state": "SUCCESS"},
            "checkSuites": suites},
        "sha1": {"oid": "head-b", "statusCheckRollup": null, "checkSuites": suites}
    }}, "errors": [forbidden("sha0"), forbidden("sha1")]});
    let response = parse_github_bulk_response(false, &raw.to_string(), 0, 2).unwrap();
    assert_eq!(response.commits, [Some(WorktreeCi::Passing), None]);

    raw["errors"][0]["path"] = json!(["repository", "sha0", "statusCheckRollup"]);
    assert!(parse_github_bulk_response(false, &raw.to_string(), 0, 2).is_err());
}

#[test]
fn github_queue_field_errors_fail_the_probe() {
    use serde_json::json;

    let mut raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
        "facts0": {"nodes": [{"number": 42, "headRefOid": "head-a",
            "mergeable": "MERGEABLE", "isCrossRepository": false,
            "baseRef": {"name": "main", "compare": null},
            "mergeQueueEntry": {"enqueuedAt": "2026-10-03T13:00:00Z"},
            "timelineItems": {"nodes": [{"createdAt": "2026-10-03T12:46:03Z",
                "reason": "failed_checks", "beforeCommit": {"oid": "queue-a"}}]}}]}
    }}, "errors": [{"type": "NOT_FOUND",
        "path": ["repository", "facts0", "nodes", 0, "baseRef", "compare"],
        "message": "Could not resolve head ref 'feature'."}]});
    let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    assert_eq!(
        response.prs[0]
            .as_ref()
            .unwrap()
            .open
            .as_ref()
            .unwrap()
            .queue,
        Some(pr_state::PrQueueFact::Queued {
            at: "2026-10-03T13:00:00Z".into()
        }),
        "a compare error keeps the healthy queue fact"
    );

    raw["data"]["repository"]["facts0"]["nodes"][0]["mergeQueueEntry"] = json!(null);
    for path in [
        json!(["repository", "facts0", "nodes", 0, "mergeQueueEntry"]),
        json!([
            "repository",
            "facts0",
            "nodes",
            0,
            "mergeQueueEntry",
            "enqueuedAt"
        ]),
        json!(["repository", "facts0", "nodes", 0, "autoMergeRequest"]),
        json!([
            "repository",
            "facts0",
            "nodes",
            0,
            "autoMergeRequest",
            "enabledAt"
        ]),
        json!(["repository", "facts0", "nodes", 0, "timelineItems"]),
        json!([
            "repository",
            "facts0",
            "nodes",
            0,
            "timelineItems",
            "nodes",
            0,
            "beforeCommit"
        ]),
    ] {
        raw["errors"][0]["path"] = path.clone();
        assert!(
            parse_github_bulk_response(false, &raw.to_string(), 1, 0).is_err(),
            "{path}"
        );
    }
}

#[test]
fn github_fork_facts_have_unknown_distance() {
    let raw = serde_json::json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "OPEN"}]},
        "facts0": {"nodes": [{"number": 42, "headRefOid": "head-a",
            "mergeable": "CONFLICTING", "isCrossRepository": true,
            "baseRef": {"name": "main", "compare": {"behindBy": 7}}}]}
    }}});
    let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
    let facts = response.prs[0].as_ref().unwrap().open.as_ref().unwrap();
    assert_eq!(facts.behind_by, None);
    assert!(facts.mergeability.is_some());
}

#[test]
fn parses_github_bulk_prs_and_commits_by_alias() {
    let response = parse_github_bulk_response(false,
        r#"{
            "data": {
                "repository": {
                    "facts0": {"nodes": []},
                    "facts1": {"nodes": []},
                    "facts2": {"nodes": []},
                    "facts3": {"nodes": []},
                    "facts4": {"nodes": []},
                    "pr0": {"nodes": [
                        {"number": 10, "state": "CLOSED", "statusCheckRollup": null, "mergeCommit": null},
                        {"number": 11, "state": "MERGED", "statusCheckRollup": {"state": "FAILURE"}, "mergeCommit": {"oid": "old-merge", "statusCheckRollup": {"state": "SUCCESS"}}},
                        {"number": 12, "state": "OPEN", "createdAt": "2026-07-18T01:25:14Z", "statusCheckRollup": {"state": "PENDING"}, "mergeCommit": null},
                        {"number": 13, "state": "OPEN", "statusCheckRollup": {"state": "FAILURE"}, "mergeCommit": null}
                    ]},
                    "pr1": {"nodes": [
                        {"number": 20, "state": "MERGED", "createdAt": "2026-07-18T01:26:14Z", "statusCheckRollup": {"state": "FAILURE"}, "mergeCommit": {"oid": "merge-sha", "statusCheckRollup": {"state": "SUCCESS"}}}
                    ]},
                    "pr2": {"nodes": [
                        {"number": 30, "state": "CLOSED", "createdAt": "not-a-timestamp", "statusCheckRollup": {"state": "ERROR"}, "mergeCommit": null}
                    ]},
                    "pr3": {"nodes": []},
                    "pr4": {"nodes": [
                        {"number": 40, "state": "MERGED", "statusCheckRollup": {"state": "EXPECTED"}, "mergeCommit": {"oid": "", "statusCheckRollup": null}}
                    ]},
                    "sha0": {"oid": "head-a", "statusCheckRollup": {"state": "SUCCESS"}},
                    "sha1": {"oid": "head-b", "statusCheckRollup": {"state": "ERROR"}},
                    "sha2": {"oid": "head-c", "statusCheckRollup": {"state": "UNKNOWN"}},
                    "sha3": null
                }
            }
        }"#,
        5,
        4,
    )
    .unwrap();

    assert_eq!(
        response.prs,
        vec![
            Some(GhBulkPr {
                open: None,
                number: 12,
                state: WorktreePrState::Open,
                created_at: Some("2026-07-18T01:25:14Z".parse().unwrap()),
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Pending),
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
            Some(GhBulkPr {
                open: None,
                number: 20,
                state: WorktreePrState::Merged,
                created_at: Some("2026-07-18T01:26:14Z".parse().unwrap()),
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Failing),
                head_ci_sha: None,
                merge_sha: Some("merge-sha".to_owned()),
                merge_ci: Some(WorktreeCi::Passing),
            }),
            Some(GhBulkPr {
                open: None,
                number: 30,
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
            Some(GhBulkPr {
                open: None,
                number: 40,
                state: WorktreePrState::Merged,
                created_at: None,
                head_branch: None,
                cross_repo: None,
                head_ci: Some(WorktreeCi::Pending),
                head_ci_sha: None,
                merge_sha: None,
                merge_ci: None,
            }),
        ]
    );
    assert_eq!(
        response.commits,
        vec![
            Some(WorktreeCi::Passing),
            Some(WorktreeCi::Failing),
            None,
            None,
        ]
    );
}

#[test]
fn github_pr_rollups_keep_their_own_commits_when_known() {
    for (rollup, expected_ci, expected_sha) in [
        (
            serde_json::json!({"state": "FAILURE", "commit": {"oid": " pushed "}}),
            Some(WorktreeCi::Failing),
            Some("pushed"),
        ),
        (
            serde_json::json!({"state": "SUCCESS"}),
            Some(WorktreeCi::Passing),
            None,
        ),
        (
            serde_json::json!({"state": "PENDING", "commit": null}),
            Some(WorktreeCi::Pending),
            None,
        ),
        (
            serde_json::json!({"state": "FAILURE", "commit": {"oid": " "}}),
            Some(WorktreeCi::Failing),
            None,
        ),
        (
            serde_json::json!({"state": "UNKNOWN", "commit": {"oid": "pushed"}}),
            None,
            None,
        ),
    ] {
        let raw = serde_json::json!({"data": {"repository": {
            "pr0": {"nodes": [{"number": 42, "state": "OPEN", "statusCheckRollup": rollup}]},
            "facts0": null
        }}});
        let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
        let pr = response.prs[0].as_ref().unwrap();
        assert_eq!(pr.head_ci, expected_ci);
        assert_eq!(pr.head_ci_sha.as_deref(), expected_sha);
    }
}

#[test]
fn github_rollup_state_mapping_is_aggregate_only() {
    for (state, expected) in [
        ("SUCCESS", Some(WorktreeCi::Passing)),
        ("failure", Some(WorktreeCi::Failing)),
        ("ERROR", Some(WorktreeCi::Failing)),
        ("PENDING", Some(WorktreeCi::Pending)),
        ("expected", Some(WorktreeCi::Pending)),
        ("NEUTRAL", None),
        ("", None),
    ] {
        assert_eq!(ci_from_gh_rollup_state(state), expected, "{state}");
    }
}

#[test]
fn rejects_incomplete_or_error_github_bulk_responses() {
    assert!(parse_github_bulk_response(false, "{", 0, 0).is_err());
    assert!(
        parse_github_bulk_response(
            false,
            r#"{"errors":[{"message":"rate limited"}],"data":{"repository":{"pr0":{"nodes":[]}}}}"#,
            1,
            0,
        )
        .is_err()
    );
    assert!(parse_github_bulk_response(false, r#"{"data":{"repository":null}}"#, 0, 0).is_err());
    assert!(
        parse_github_bulk_response(
            false,
            r#"{"data":{"repository":{"pr0":{"nodes":[]}}}}"#,
            2,
            0
        )
        .is_err()
    );
    assert!(
        parse_github_bulk_response(false, r#"{"data":{"repository":{"sha0":null}}}"#, 0, 2)
            .is_err()
    );
    assert!(
        parse_github_bulk_response(false, r#"{"data":{"repository":{"sha0":null}}}"#, 0, 1)
            .unwrap()
            .commits[0]
            .is_none()
    );
}

#[test]
fn parses_gt_2_1_0_pr_list_and_detail_json() {
    let list = r#"[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"mill-cli","head_repo":"org/repo","number":916,"state":"merged"}]"#;
    assert_eq!(
        parse_gt_pr_list(list, Some("org/repo"))
            .unwrap()
            .0
            .remove("mill-cli"),
        Some(PrCandidate {
            number: 916,
            state: WorktreePrState::Merged,
            created_at: Some("2026-09-25T07:58:38Z".parse().unwrap()),
            head_branch: Some("mill-cli".to_owned()),
            cross_repo: Some(false),
        })
    );
    assert_eq!(
        parse_gt_pr_detail_json(
            r#"{
                "state":"closed",
                "merged":true,
                "created_at":"2026-09-25T09:58:38+02:00",
                "merged_at":"2026-09-25T10:28:54+02:00",
                "merge_commit_sha":"ed3c062267135fa5195374b7b561c458ac399a98",
                "head":{"label":"mill-cli","ref":"refs/pull/916/head","sha":"4c915ee98590bad6897a7a864cd635b7cdfe937d","repo_id":1,"repo":{"full_name":"org/repo"}}
            }"#,
            Some("org/repo"),
        )
        .unwrap(),
        GtPrDetail {
            state: Some(WorktreePrState::Merged),
            created_at: Some("2026-09-25T09:58:38+02:00".parse().unwrap()),
            head_branch: Some("mill-cli".to_owned()),
            cross_repo: Some(false),
            merged_sha: Some("ed3c062267135fa5195374b7b561c458ac399a98".to_owned()),
            head_sha: Some("4c915ee98590bad6897a7a864cd635b7cdfe937d".to_owned()),
        }
    );
    assert_eq!(
        parse_gt_pr_detail_json(
            r#"{
                "state":"closed",
                "merged":false,
                "merged_at":null,
                "head":{"label":"mill-cli","ref":"mill-cli","sha":"closed-head-sha"}
            }"#,
            Some("org/repo"),
        )
        .unwrap(),
        GtPrDetail {
            state: Some(WorktreePrState::Closed),
            created_at: None,
            head_branch: Some("mill-cli".to_owned()),
            cross_repo: None,
            merged_sha: None,
            head_sha: Some("closed-head-sha".to_owned()),
        }
    );
    assert_eq!(
        parse_gt_pr_list("[]", Some("org/repo"))
            .unwrap()
            .0
            .remove("mill-cli"),
        None
    );
    assert!(parse_gt_pr_list("{}", Some("org/repo")).is_err());
}

#[test]
fn parses_gt_2_1_0_pr_list_links_by_head_branch() {
    let payload = r#"[
        {"base":"main","created_at":"2026-09-20T09:33:19Z","head":"feature","head_repo":"org/repo","number":7,"state":"closed"},
        {"base":"main","created_at":"2026-09-20T12:33:08Z","head":"feature","head_repo":"org/repo","number":8,"state":"open"},
        {"base":"main","created_at":"2026-09-25T07:58:38Z","head":"feature","head_repo":"org/repo","number":9,"state":"merged"},
        {"base":"main","created_at":null,"head":"other","head_repo":"org/repo","number":10,"state":"open"}
    ]"#;
    let (links, _) = parse_gt_pr_list(payload, Some("org/repo")).unwrap();

    assert_eq!(
        links.get("feature"),
        Some(&PrCandidate {
            number: 9,
            state: WorktreePrState::Merged,
            created_at: Some("2026-09-25T07:58:38Z".parse().unwrap()),
            head_branch: Some("feature".to_owned()),
            cross_repo: Some(false),
        })
    );
    assert_eq!(
        links.get("other"),
        Some(&PrCandidate {
            number: 10,
            state: WorktreePrState::Open,
            created_at: None,
            head_branch: Some("other".to_owned()),
            cross_repo: Some(false),
        })
    );
    assert!(parse_gt_pr_list("{}", Some("org/repo")).is_err());
}

#[test]
fn gt_pr_list_and_api_args_pin_origin_url_and_no_input() {
    assert_eq!(
        gt_pr_list_args("open", "git@gitea.example.test:org/repo.git"),
        vec![
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            "500",
            "--json",
            "number,state,head,head_repo,base,created_at",
            "-R",
            "git@gitea.example.test:org/repo.git",
            "--no-input",
        ]
    );
    assert_eq!(
        gt_pr_list_args("all", "https://gitea.example.test/org/repo.git"),
        vec![
            "pr",
            "list",
            "--state",
            "all",
            "--limit",
            "500",
            "--json",
            "number,state,head,head_repo,base,created_at",
            "-R",
            "https://gitea.example.test/org/repo.git",
            "--no-input",
        ]
    );
    assert_eq!(
        gt_api_args(
            "repos/org/repo/commits/main/status",
            "git@gitea.example.test:org/repo.git",
        ),
        vec![
            "api",
            "repos/org/repo/commits/main/status",
            "-R",
            "git@gitea.example.test:org/repo.git",
            "--no-input",
        ]
    );
}

#[test]
fn forge_cli_builds_and_decodes_head_commands() {
    let gh_remote = RemoteRepo::parse("https://github.com/org/repo.git").unwrap();
    let gt_ssh = RemoteRepo::parse("git@gitea.example.test:org/repo.git").unwrap();
    let gt_https_cred =
        RemoteRepo::parse("https://user:secret@gitea.example.test/org/repo.git").unwrap();
    let gt_no_slug = RemoteRepo::parse("https://gitea.example.test/repo.git").unwrap();

    assert_eq!(
        ForgeCli::Gh.pr_head_args(42, &gh_remote).unwrap(),
        vec![
            "pr",
            "view",
            "42",
            "--json",
            "headRefName,headRepository,headRepositoryOwner,isCrossRepository",
        ]
    );
    assert_eq!(
        ForgeCli::Gt.pr_head_args(42, &gt_ssh).unwrap(),
        vec![
            "api",
            "repos/org/repo/pulls/42",
            "-R",
            "git@gitea.example.test:org/repo.git",
            "--no-input",
        ]
    );
    assert_eq!(
        ForgeCli::Gt.pr_head_args(42, &gt_https_cred).unwrap(),
        vec![
            "api",
            "repos/org/repo/pulls/42",
            "-R",
            "https://gitea.example.test/org/repo.git",
            "--no-input",
        ]
    );
    assert_eq!(
        ForgeCli::Gt.pr_head_args(42, &gt_no_slug).unwrap_err(),
        "could not derive the origin repository for gt"
    );
    assert_eq!(
        ForgeCli::Gh
            .decode_pr_head(
                r#"{"headRefName":"feature","headRepository":{"name":"repo"},"headRepositoryOwner":{"login":"org"}}"#,
            )
            .unwrap()
            .branch,
        "feature"
    );
    assert_eq!(
        ForgeCli::Gt
            .decode_pr_head(r#"{"head":{"label":"feature"}}"#)
            .unwrap()
            .branch,
        "feature"
    );
}

#[test]
fn parses_gt_combined_commit_status() {
    for (state, expected) in [
        ("success", WorktreeCi::Passing),
        ("pending", WorktreeCi::Pending),
        ("failure", WorktreeCi::Failing),
        ("error", WorktreeCi::Failing),
        ("warning", WorktreeCi::Failing),
    ] {
        let raw = format!(
            r#"{{"state":"{state}","sha":" pushed ","total_count":1,"statuses":[{{"state":"{state}"}}],"repository":{{}},"commit_url":"https://gitea.example.test/api/v1/repos/org/repo/git/commits/pushed","url":"https://gitea.example.test/api/v1/repos/org/repo/statuses/pushed"}}"#
        );
        assert_eq!(
            parse_gt_combined_status(&raw).unwrap(),
            (Some(expected), Some("pushed".to_owned()))
        );
        for sha in [None, Some(""), Some("  ")] {
            let raw = serde_json::json!({"state": state, "sha": sha, "total_count": 1});
            assert_eq!(
                parse_gt_combined_status(&raw.to_string()).unwrap(),
                (Some(expected), None)
            );
        }
    }

    for raw in [
        r#"{"state":""}"#,
        r#"{"state":"unknown"}"#,
        r#"{}"#,
        r#"{"message":"not found"}"#,
        r#"{"state":"unknown","sha":"pushed"}"#,
    ] {
        assert_eq!(parse_gt_combined_status(raw).unwrap(), (None, None));
    }
    assert!(parse_gt_combined_status("[]").is_err());
}

#[test]
fn gt_combined_status_without_statuses_has_no_verdict() {
    for state in ["pending", "success"] {
        for statuses in [serde_json::Value::Null, serde_json::json!([])] {
            let raw = serde_json::json!({
                "state": state,
                "sha": "head",
                "total_count": 0,
                "statuses": statuses,
            });
            assert_eq!(
                parse_gt_combined_status(&raw.to_string()).unwrap(),
                (None, None),
                "{raw}"
            );
        }
        let raw = serde_json::json!({"state": state, "sha": "head", "total_count": 0});
        assert_eq!(
            parse_gt_combined_status(&raw.to_string()).unwrap(),
            (None, None)
        );
    }

    let pending = serde_json::json!([{"state": "pending", "context": "ci"}]);
    for (count, statuses) in [
        (1, pending.clone()),
        (1, serde_json::Value::Null),
        (0, pending),
    ] {
        let raw = serde_json::json!({
            "state": "pending",
            "sha": "head",
            "total_count": count,
            "statuses": statuses,
        });
        assert_eq!(
            parse_gt_combined_status(&raw.to_string()).unwrap(),
            (Some(WorktreeCi::Pending), Some("head".to_owned())),
            "{raw}"
        );
    }

    for raw in [
        serde_json::json!({"state": "pending", "sha": "head", "statuses": []}),
        serde_json::json!({"state": "pending", "sha": "head", "statuses": serde_json::Value::Null}),
        serde_json::json!({"state": "pending", "sha": "head"}),
    ] {
        assert_eq!(
            parse_gt_combined_status(&raw.to_string()).unwrap(),
            (Some(WorktreeCi::Pending), Some("head".to_owned())),
            "{raw}"
        );
    }
}

#[test]
fn gt_commit_status_endpoint_carries_repo_and_branch() {
    assert_eq!(
        gt_commit_status_endpoint("org/repo", "feat/x"),
        "repos/org/repo/commits/feat%2Fx/status"
    );
    assert_eq!(
        gt_commit_status_endpoint("org/repo", "feat%2Fx"),
        "repos/org/repo/commits/feat%252Fx/status"
    );
}

#[test]
fn renders_forge_refspecs() {
    assert_eq!(
        Forge::GitHubStyle.pr_refspec(5),
        "refs/pull/5/head".to_owned()
    );
    assert_eq!(
        Forge::GitLab.pr_refspec(5),
        "refs/merge-requests/5/head".to_owned()
    );
}

#[test]
fn rejects_unusable_input() {
    assert!(parse("not-a-number").is_err());
    assert!(parse("https://github.com/org/repo/pull/nope").is_err());
    assert!(parse("https://example.test/org/repo/issues/1").is_err());
}

#[test]
fn github_branch_refs_query_and_read_head_ci() {
    let query = github_bulk_query(false, "org/repo", &["feat/x"], &[], &[0]);
    assert!(
        query.contains("ref0: ref(qualifiedName: \"refs/heads/feat/x\")"),
        "{query}"
    );
    for (reference, expected, head) in [
        (
            serde_json::json!({"target": {"oid": "head", "statusCheckRollup": {"state": "SUCCESS"}}}),
            Some(WorktreeCi::Passing),
            Some("head"),
        ),
        (serde_json::Value::Null, None, None),
        (
            serde_json::json!({"target": {"oid": "head", "statusCheckRollup": null}}),
            None,
            Some("head"),
        ),
    ] {
        let raw = serde_json::json!({"data": {"repository": {"pr0": {"nodes": []}, "facts0": {"nodes": []}, "ref0": reference}}});
        let response = parse_github_bulk_response(false, &raw.to_string(), 1, 0).unwrap();
        assert_eq!(response.refs.get(&0), Some(&expected));
        assert_eq!(response.ref_heads.get(&0).map(String::as_str), head);
    }
}

#[test]
fn github_branch_aliases_ignore_fork_prs_but_checkout_aliases_keep_them() {
    let raw = serde_json::json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 42, "state": "MERGED", "isCrossRepository": true}]},
        "facts0": {"nodes": []}, "ref0": null,
        "pr1": {"nodes": [{"number": 42, "state": "MERGED", "isCrossRepository": true}]},
        "facts1": {"nodes": []}
    }}});
    let response = parse_github_bulk_response(false, &raw.to_string(), 2, 0).unwrap();
    assert_eq!(response.prs[0], None);
    assert_eq!(
        response.prs[1].as_ref().map(|pr| (pr.number, pr.state)),
        Some((42, WorktreePrState::Merged))
    );
}

#[test]
fn github_null_rollup_falls_back_to_actions_check_suites_on_sha_and_ref() {
    use serde_json::{Value, json};

    let actions = |workflow: &str, run: u64, status: &str, conclusion: Option<&str>, runs: u64| {
        json!({
            "status": status,
            "conclusion": conclusion,
            "checkRuns": {"totalCount": runs},
            "workflowRun": {"runNumber": run, "workflow": {"id": workflow}}
        })
    };
    let cursor_empty = || {
        json!({
            "status": "QUEUED",
            "conclusion": null,
            "checkRuns": {"totalCount": 0},
            "workflowRun": null
        })
    };

    for (case, rollup, suites, expected) in [
        (
            "failed dispatch beside empty cursor suite (d68dd43ac3 shape)",
            Value::Null,
            json!({"nodes": [
                cursor_empty(),
                actions("W_ci", 4634, "COMPLETED", Some("FAILURE"), 12)
            ]}),
            Some(WorktreeCi::Failing),
        ),
        (
            "running dispatch with null conclusion (8198ea2cd5 shape)",
            Value::Null,
            json!({"nodes": [
                cursor_empty(),
                actions("W_ci", 4637, "IN_PROGRESS", None, 3)
            ]}),
            Some(WorktreeCi::Pending),
        ),
        (
            "completed suite with null conclusion is pending",
            Value::Null,
            json!({"nodes": [actions("W_ci", 1, "COMPLETED", None, 2)]}),
            Some(WorktreeCi::Pending),
        ),
        (
            "pending workflow beats failed sibling workflow",
            Value::Null,
            json!({"nodes": [
                actions("W_lint", 10, "COMPLETED", Some("FAILURE"), 1),
                actions("W_ci", 11, "IN_PROGRESS", None, 4)
            ]}),
            Some(WorktreeCi::Pending),
        ),
        (
            "newer passed dispatch beats older failed run of same workflow regardless of node order",
            Value::Null,
            json!({"nodes": [
                actions("W_ci", 4505, "COMPLETED", Some("SUCCESS"), 12),
                actions("W_ci", 4504, "COMPLETED", Some("FAILURE"), 12)
            ]}),
            Some(WorktreeCi::Passing),
        ),
        (
            "newer failed dispatch beats older passed run of same workflow regardless of node order",
            Value::Null,
            json!({"nodes": [
                actions("W_ci", 4505, "COMPLETED", Some("FAILURE"), 12),
                actions("W_ci", 4504, "COMPLETED", Some("SUCCESS"), 12)
            ]}),
            Some(WorktreeCi::Failing),
        ),
        (
            "newer skipped dispatch supersedes older failed run of same workflow",
            Value::Null,
            json!({"nodes": [
                actions("W_ci", 4505, "COMPLETED", Some("SKIPPED"), 1),
                actions("W_ci", 4504, "COMPLETED", Some("FAILURE"), 12)
            ]}),
            None,
        ),
        (
            "two workflows with one failed read failed",
            Value::Null,
            json!({"nodes": [
                actions("W_ci", 10, "COMPLETED", Some("SUCCESS"), 12),
                actions("W_docs", 20, "COMPLETED", Some("FAILURE"), 2)
            ]}),
            Some(WorktreeCi::Failing),
        ),
        (
            "zero-run queued workflow_run suite and non-Actions suites alone read no CI",
            Value::Null,
            json!({"nodes": [
                cursor_empty(),
                actions("W_wf_run", 3764, "QUEUED", None, 0),
                {"status": "COMPLETED", "conclusion": "FAILURE", "checkRuns": {"totalCount": 2}, "workflowRun": null}
            ]}),
            None,
        ),
        (
            "re-dispatch with no check runs yet hides the older failed run of its workflow",
            Value::Null,
            json!({"nodes": [
                actions("W_ci", 4504, "COMPLETED", Some("FAILURE"), 12),
                actions("W_ci", 4505, "QUEUED", None, 0)
            ]}),
            None,
        ),
        (
            "skipped-only commit reads no CI (f9d5f962f6 workflow_run shape)",
            Value::Null,
            json!({"nodes": [
                cursor_empty(),
                actions("W_wf_run", 2976, "COMPLETED", Some("SKIPPED"), 1)
            ]}),
            None,
        ),
        (
            "neutral-only commit reads no CI",
            Value::Null,
            json!({"nodes": [actions("W_ci", 1, "COMPLETED", Some("NEUTRAL"), 1)]}),
            None,
        ),
        (
            "cancelled dispatch reads failed (cffb3e65b3 shape)",
            Value::Null,
            json!({"nodes": [actions("W_ci", 3021, "COMPLETED", Some("CANCELLED"), 3)]}),
            Some(WorktreeCi::Failing),
        ),
        (
            "failed dispatch beside a SUCCESS rollup reads passed (464afef79b shape)",
            json!({"state": "SUCCESS"}),
            json!({"nodes": [actions("W_ci", 1, "COMPLETED", Some("FAILURE"), 12)]}),
            Some(WorktreeCi::Passing),
        ),
        (
            "failed dispatch beside a non-null UNKNOWN rollup does not fall back",
            json!({"state": "UNKNOWN"}),
            json!({"nodes": [actions("W_ci", 1, "COMPLETED", Some("FAILURE"), 12)]}),
            None,
        ),
        (
            "null and missing suite fields parse cleanly as no CI",
            Value::Null,
            json!({"nodes": [
                null,
                {},
                {"status": null, "conclusion": null, "checkRuns": null, "workflowRun": null},
                {"status": "COMPLETED", "conclusion": "SUCCESS", "checkRuns": {}, "workflowRun": {}}
            ]}),
            None,
        ),
        (
            "null checkSuites connection parses cleanly as no CI",
            Value::Null,
            Value::Null,
            None,
        ),
        (
            "null checkSuites.nodes parses cleanly as no CI",
            Value::Null,
            json!({"nodes": null}),
            None,
        ),
    ] {
        let commit = json!({
            "oid": "d68dd43ac332b2294acd922366a3547622bf553f",
            "statusCheckRollup": rollup,
            "checkSuites": suites,
        });
        let raw = json!({"data": {"repository": {
            "pr0": {"nodes": []},
            "facts0": {"nodes": []},
            "ref0": {"target": commit},
            "sha0": commit,
        }}});
        let response = parse_github_bulk_response(false, &raw.to_string(), 1, 1)
            .unwrap_or_else(|err| panic!("{case}: {err}"));
        assert_eq!(response.commits[0], expected, "sha alias: {case}");
        assert_eq!(response.refs.get(&0), Some(&expected), "ref alias: {case}");
    }

    let pr_raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{
            "number": 2051,
            "state": "MERGED",
            "statusCheckRollup": null,
            "mergeCommit": {
                "oid": "merge-sha",
                "statusCheckRollup": null,
                "checkSuites": {"nodes": [actions("W_ci", 1, "COMPLETED", Some("FAILURE"), 12)]}
            }
        }]},
        "facts0": {"nodes": []}
    }}});
    let pr_response = parse_github_bulk_response(false, &pr_raw.to_string(), 1, 0).unwrap();
    let pr = pr_response.prs[0].as_ref().unwrap();
    assert_eq!(pr.head_ci, None);
    assert_eq!(pr.merge_ci, None);
}

#[test]
fn github_bulk_query_and_parser_record_head_branch_and_cross_repo() {
    use serde_json::json;

    let query = github_bulk_query(false, "org/repo", &["feat"], &[], &[]);
    assert!(
        query.contains("nodes { number state createdAt headRefName isCrossRepository"),
        "{query}"
    );

    let raw = json!({"data": {"repository": {
        "pr0": {"nodes": [{"number": 10, "state": "OPEN", "headRefName": "feat", "isCrossRepository": false}]},
        "facts0": {"nodes": []},
        "pr1": {"nodes": [{"number": 11, "state": "MERGED", "headRefName": "fork-branch", "isCrossRepository": true}]},
        "facts1": {"nodes": []},
        "pr2": {"nodes": [{"number": 12, "state": "CLOSED"}]},
        "facts2": {"nodes": []}
    }}});
    let response = parse_github_bulk_response(false, &raw.to_string(), 3, 0).unwrap();
    let p0 = response.prs[0].as_ref().unwrap();
    let p1 = response.prs[1].as_ref().unwrap();
    let p2 = response.prs[2].as_ref().unwrap();
    assert_eq!(p0.head_branch.as_deref(), Some("feat"));
    assert_eq!(p0.cross_repo, Some(false));
    assert_eq!(p1.head_branch.as_deref(), Some("fork-branch"));
    assert_eq!(p1.cross_repo, Some(true));
    assert_eq!(p2.head_branch, None);
    assert_eq!(p2.cross_repo, None);
}

#[test]
fn gt_2_1_0_pr_list_and_detail_record_head_branch_and_cross_repo() {
    let payload = r#"[
        {"base":"main","created_at":"2026-09-25T07:58:38Z","head":"same","head_repo":"ORG/REPO","number":1,"state":"open"},
        {"base":"main","created_at":"2026-09-25T07:58:38Z","head":"forked","head_repo":"alice/repo","number":2,"state":"open"},
        {"base":"main","created_at":"2026-09-25T07:58:38Z","head":"deleted-fork","head_repo":"","number":3,"state":"merged"},
        {"base":"main","created_at":"2026-09-25T07:58:38Z","head":"missing-repo","number":4,"state":"closed"}
    ]"#;
    let (links, _) = parse_gt_pr_list(payload, Some("org/repo")).unwrap();
    assert_eq!(links["same"].head_branch.as_deref(), Some("same"));
    assert_eq!(links["same"].cross_repo, Some(false));
    assert_eq!(links["forked"].head_branch.as_deref(), Some("forked"));
    assert_eq!(links["forked"].cross_repo, Some(true));
    assert_eq!(
        links["deleted-fork"].head_branch.as_deref(),
        Some("deleted-fork")
    );
    assert_eq!(links["deleted-fork"].cross_repo, Some(true));
    assert_eq!(
        links["missing-repo"].head_branch.as_deref(),
        Some("missing-repo")
    );
    assert_eq!(links["missing-repo"].cross_repo, None);

    let fork_detail = parse_gt_pr_detail_json(
        r#"{
            "state":"open",
            "head":{"label":"forked","ref":"refs/pull/2/head","sha":"sha-2","repo":{"full_name":"alice/repo"}},
            "base":{"label":"main","repo":{"full_name":"org/repo"}}
        }"#,
        Some("org/repo"),
    )
    .unwrap();
    assert_eq!(fork_detail.head_branch.as_deref(), Some("forked"));
    assert_eq!(fork_detail.cross_repo, Some(true));

    let deleted_fork_detail = parse_gt_pr_detail_json(
        r#"{
            "state":"closed",
            "merged":true,
            "head":{"label":"deleted-fork","ref":"refs/pull/3/head","sha":"sha-3","repo":null},
            "base":{"label":"main","repo":{"full_name":"org/repo"}}
        }"#,
        Some("org/repo"),
    )
    .unwrap();
    assert_eq!(
        deleted_fork_detail.head_branch.as_deref(),
        Some("deleted-fork")
    );
    assert_eq!(deleted_fork_detail.cross_repo, Some(true));

    let owner_prefixed_detail = parse_gt_pr_detail_json(
        r#"{
            "state":"closed",
            "merged":true,
            "head":{"label":"fork-owner:feat","ref":"refs/pull/5/head","sha":"sha-5","repo":{"full_name":"fork-owner/repo"}},
            "base":{"label":"main","repo":{"full_name":"org/repo"}}
        }"#,
        Some("org/repo"),
    )
    .unwrap();
    assert_eq!(owner_prefixed_detail.head_branch.as_deref(), Some("feat"));
    assert_eq!(owner_prefixed_detail.cross_repo, Some(true));

    let owner_prefixed_slash_detail = parse_gt_pr_detail_json(
        r#"{
            "state":"open",
            "head":{"label":"fork-owner:feat/sub","ref":"refs/pull/6/head","sha":"sha-6","repo":{"full_name":"fork-owner/repo"}},
            "base":{"label":"main","repo":{"full_name":"org/repo"}}
        }"#,
        Some("org/repo"),
    )
    .unwrap();
    assert_eq!(
        owner_prefixed_slash_detail.head_branch.as_deref(),
        Some("feat/sub")
    );

    let owner_only_detail = parse_gt_pr_detail_json(
        r#"{
            "state":"closed",
            "head":{"label":"fork-owner:","ref":"refs/pull/7/head","sha":"sha-7","repo":null},
            "base":{"label":"main","repo":{"full_name":"org/repo"}}
        }"#,
        Some("org/repo"),
    )
    .unwrap();
    assert_eq!(owner_only_detail.head_branch, None);
    assert_eq!(owner_only_detail.cross_repo, Some(true));
}

#[test]
fn gt_2_1_0_error_json_extracts_http_status_only_when_server_answered() {
    let not_found = r#"{"error":{"code":1,"kind":"failure","message":"not found (HTTP 404 GET /api/v1/repos/org/repo/commits/missing/status): GetCommit: object does not exist [id: missing, rel_path: ]","status":404}}"#;
    let server_error = r#"{"error":{"code":1,"kind":"failure","message":"Gitea API returned HTTP 500 for GET /api/v1/repos/org/repo/commits/err500/status: internal server error","status":500}}"#;
    let unauthorized = r#"{"error":{"code":4,"kind":"authentication","message":"GITEA_TOKEN was rejected by http://127.0.0.1:42255; fix or unset GITEA_TOKEN","status":401}}"#;
    let conn_refused = r#"{"error":{"code":1,"kind":"failure","message":"cannot reach http://127.0.0.1:58217 (connection refused); check --host or your network"}}"#;
    let http_timeout = r#"{"error":{"code":1,"kind":"failure","message":"http://127.0.0.1:40867 did not respond within http_timeout (100ms); raise GITEA_CLI_HTTP_TIMEOUT"}}"#;
    let human_text = "Error: not found (HTTP 404 GET /api/v1/repos/org/repo/commits/missing/status): GetCommit: object does not exist\n";

    assert_eq!(parse_gt_error_status(&format!("{not_found}\n")), Some(404));
    assert_eq!(
        parse_gt_error_status(&format!("{server_error}\n")),
        Some(500)
    );
    assert_eq!(
        parse_gt_error_status(&format!("{unauthorized}\n")),
        Some(401)
    );
    assert_eq!(parse_gt_error_status(&format!("{conn_refused}\n")), None);
    assert_eq!(parse_gt_error_status(&format!("{http_timeout}\n")), None);
    assert_eq!(parse_gt_error_status(human_text), None);
    assert_eq!(parse_gt_error_status(r#"{"error":{"status":"404"}}"#), None);
    assert_eq!(parse_gt_error_status(r#"{"error":{"status":null}}"#), None);
    assert_eq!(parse_gt_error_status(r#"{"status":404}"#), None);
    assert_eq!(parse_gt_error_status(""), None);
    assert_eq!(
        parse_gt_error_status(&format!("warning: something\n{not_found}\n")),
        Some(404)
    );
}

#[test]
fn gt_2_1_0_pr_list_ranks_rows_and_filters_open_set() {
    let payload = r#"[
        {"base":"main","created_at":"2026-09-20T09:00:00Z","head":"multi","head_repo":"org/repo","number":1,"state":"closed"},
        {"base":"main","created_at":"2026-09-20T10:00:00Z","head":"multi","head_repo":"org/repo","number":2,"state":"open"},
        {"base":"main","created_at":"2026-09-20T11:00:00Z","head":"multi","head_repo":"ORG/Repo","number":3,"state":"merged"},
        {"base":"main","created_at":"2026-09-20T12:00:00Z","head":"multi","head_repo":"org/repo","number":4,"state":"merged"},
        {"base":"main","created_at":"2026-09-20T13:00:00Z","head":"forked","head_repo":"alice/repo","number":5,"state":"open"},
        {"base":"main","created_at":"2026-09-20T14:00:00Z","head":"null-repo","head_repo":null,"number":6,"state":"open"},
        {"base":"main","created_at":"2026-09-20T15:00:00Z","head":"empty-repo","head_repo":"","number":7,"state":"open"},
        {"base":"","created_at":"2026-09-20T16:00:00Z","head":"empty-base","head_repo":"org/repo","number":8,"state":"open"},
        {"base":"main","created_at":"2026-09-20T17:00:00Z","head":"reopened","head_repo":"org/repo","number":9,"state":"closed"},
        {"base":"main","created_at":"2026-09-20T18:00:00Z","head":"reopened","head_repo":"org/repo","number":10,"state":"open"}
    ]"#;

    let (links, open) = parse_gt_pr_list(payload, Some("org/repo")).unwrap();
    assert_eq!(
        links.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "empty-base",
            "empty-repo",
            "forked",
            "multi",
            "null-repo",
            "reopened"
        ]
    );
    assert_eq!(links["reopened"].number, 10);
    assert_eq!(
        links["multi"],
        PrCandidate {
            number: 3,
            state: WorktreePrState::Merged,
            created_at: Some("2026-09-20T11:00:00Z".parse().unwrap()),
            head_branch: Some("multi".to_owned()),
            cross_repo: Some(false),
        }
    );
    assert_eq!(links["forked"].number, 5);
    assert_eq!(links["forked"].cross_repo, Some(true));
    assert_eq!(links["null-repo"].number, 6);
    assert_eq!(links["null-repo"].cross_repo, None);
    assert_eq!(links["empty-repo"].number, 7);
    assert_eq!(links["empty-repo"].cross_repo, Some(true));
    assert_eq!(links["empty-base"].number, 8);
    assert_eq!(links["empty-base"].cross_repo, Some(false));
    assert_eq!(
        open,
        vec![open_pr(2, "multi", "main"), open_pr(10, "reopened", "main")]
    );

    let (links_no_slug, open_no_slug) = parse_gt_pr_list(payload, None).unwrap();
    assert_eq!(links_no_slug["multi"].number, 3);
    assert_eq!(links_no_slug["multi"].cross_repo, None);
    assert_eq!(links_no_slug["forked"].cross_repo, None);
    assert_eq!(links_no_slug["null-repo"].cross_repo, None);
    assert_eq!(links_no_slug["empty-repo"].cross_repo, Some(true));
    assert_eq!(links_no_slug["empty-base"].cross_repo, None);
    assert!(open_no_slug.is_empty());
    assert!(parse_gt_pr_list(payload, Some("")).unwrap().1.is_empty());
}
