use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::store::snapshot::{PrStack, WorktreeCi, WorktreePrState};

pub(crate) const UNSUPPORTED_REPO_KEY: &str = "<unsupported>";

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct PrStateCache {
    #[serde(default)]
    pub states: BTreeMap<String, PrLink>,
    #[serde(default)]
    pub branch_ci: BTreeMap<String, WorktreeCi>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) branch_ci_sha: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) branches: BTreeMap<String, BTreeMap<String, BranchRow>>,
    #[serde(default)]
    pub(crate) repos: BTreeMap<String, RepoProbe>,
    #[serde(default)]
    pub(crate) head_seen: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) path_repos: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) target_seen: BTreeMap<String, TargetStamp>,
    #[serde(default)]
    pub(crate) discovery_failures: BTreeMap<String, RepoProbe>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) detached: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct PrStateSnapshot(pub(crate) PrStateCache);

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BranchRow {
    #[serde(default)]
    pub(crate) pr: Option<PrLink>,
    #[serde(default)]
    pub(crate) ci: Option<WorktreeCi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ci_sha: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unread: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TargetStamp {
    pub(crate) branch: String,
    #[serde(default)]
    pub(crate) incarnation: Option<jiff::Timestamp>,
}

impl TargetStamp {
    pub(crate) fn owns_link(&self, link: &PrLink) -> bool {
        Self::owns(&self.branch, self.incarnation, link)
    }

    pub(crate) fn owns(branch: &str, incarnation: Option<jiff::Timestamp>, link: &PrLink) -> bool {
        link.branch.as_deref() == Some(branch) && link.incarnation == incarnation
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) open: Option<OpenPrFacts>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) head_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cross_repo: Option<bool>,
    #[serde(default)]
    pub incarnation: Option<jiff::Timestamp>,
    pub state: WorktreePrState,
    #[serde(default)]
    pub number: Option<u64>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub ci: Option<WorktreeCi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_sha: Option<String>,
    #[serde(default)]
    pub merge_sha: Option<String>,
    #[serde(default, skip_serializing_if = "PrStack::is_empty")]
    pub stack: PrStack,
}

impl PrLink {
    pub(crate) fn current_mergeability(&self) -> Option<&SettledMergeability> {
        if self.state != WorktreePrState::Open {
            return None;
        }
        let facts = self.open.as_ref()?;
        if facts.head.is_empty() {
            return None;
        }
        let settled = facts.mergeability.as_ref()?;
        match settled {
            SettledMergeability::Mergeable(head) | SettledMergeability::Conflicting(head)
                if head == &facts.head =>
            {
                Some(settled)
            }
            _ => None,
        }
    }

    pub(crate) fn queue(&self) -> Option<&PrQueueFact> {
        (self.state == WorktreePrState::Open)
            .then_some(self.open.as_ref()?.queue.as_ref())
            .flatten()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OpenPrFacts {
    #[serde(default)]
    pub(crate) head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) behind_by: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mergeability: Option<SettledMergeability>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) auto_merge: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<PrReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) queue: Option<PrQueueFact>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PrReview {
    Draft,
    ChangesRequested,
    Required,
    Approved,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub(crate) enum PrQueueFact {
    Queued {
        at: String,
    },
    Dequeued {
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "head")]
pub(crate) enum SettledMergeability {
    Mergeable(String),
    Conflicting(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ProbeFailureReason {
    CliMissing,
    Auth,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoProbe {
    pub refreshed_at_ms: u64,
    #[serde(default = "pr_state_probe_ok_default")]
    pub ok: bool,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<ProbeFailureReason>,
}

impl RepoProbe {
    pub(crate) fn last_ok_at_ms(&self) -> Option<u64> {
        self.last_ok_at_ms
            .or_else(|| self.ok.then_some(self.refreshed_at_ms))
    }
}

impl Default for RepoProbe {
    fn default() -> Self {
        Self {
            refreshed_at_ms: 0,
            ok: true,
            consecutive_failures: 0,
            last_ok_at_ms: None,
            failure_reason: None,
        }
    }
}

impl<'de> Deserialize<'de> for PrStateCache {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct DiskCache {
            #[serde(default)]
            states: BTreeMap<String, PrLink>,
            #[serde(default)]
            branch_ci: Option<BTreeMap<String, WorktreeCi>>,
            #[serde(default)]
            branch_ci_sha: BTreeMap<String, String>,
            #[serde(default)]
            branches: BTreeMap<String, BTreeMap<String, BranchRow>>,
            #[serde(default)]
            repos: BTreeMap<String, RepoProbe>,
            #[serde(default)]
            head_seen: BTreeMap<String, String>,
            #[serde(default)]
            path_repos: BTreeMap<String, String>,
            #[serde(default)]
            target_seen: BTreeMap<String, TargetStamp>,
            #[serde(default)]
            discovery_failures: BTreeMap<String, RepoProbe>,
            #[serde(default)]
            detached: BTreeSet<String>,
        }

        let disk = DiskCache::deserialize(deserializer)?;
        let legacy = disk.branch_ci.is_none();
        let mut cache = Self {
            states: disk.states,
            branch_ci: disk.branch_ci.unwrap_or_default(),
            branch_ci_sha: disk.branch_ci_sha,
            branches: disk.branches,
            repos: disk.repos,
            head_seen: disk.head_seen,
            path_repos: disk.path_repos,
            target_seen: disk.target_seen,
            discovery_failures: disk.discovery_failures,
            detached: disk.detached,
        };
        if legacy {
            cache.repos.clear();
            cache.head_seen.clear();
            cache.path_repos.clear();
            cache.target_seen.clear();
            cache.detached.clear();
        }
        cache
            .branch_ci_sha
            .retain(|path, _| cache.branch_ci.contains_key(path));
        Ok(cache)
    }
}

fn pr_state_probe_ok_default() -> bool {
    true
}

pub(crate) fn read_pr_state_cache(path: &Path) -> Arc<PrStateCache> {
    crate::disk::parse_cache::read_json_cache_matching::<PrStateCache>(path, |_| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn current_mergeability_requires_a_settled_answer_at_the_current_open_head() {
        let mut readings = Vec::new();
        let mut expected = Vec::new();
        for (state, head, settled, reading) in [
            (
                "open",
                Some("head"),
                Some(("conflicting", "head")),
                Some("conflicting"),
            ),
            ("open", Some("head"), Some(("conflicting", "older")), None),
            (
                "open",
                Some("head"),
                Some(("mergeable", "head")),
                Some("mergeable"),
            ),
            ("open", Some("head"), Some(("mergeable", "older")), None),
            ("open", Some("head"), None, None),
            ("open", Some(""), Some(("conflicting", "")), None),
            ("closed", Some("head"), Some(("conflicting", "head")), None),
            ("merged", Some("head"), Some(("conflicting", "head")), None),
            ("open", None, None, None),
        ] {
            let open = head.map(|head| json!({
                "head": head,
                "mergeability": settled.map(|(state, head)| json!({"state": state, "head": head})),
            }));
            let link: PrLink =
                serde_json::from_value(json!({"state": state, "open": open})).unwrap();
            readings.push(link.current_mergeability().map(|answer| match answer {
                SettledMergeability::Mergeable(_) => "mergeable",
                SettledMergeability::Conflicting(_) => "conflicting",
            }));
            expected.push(reading);
        }
        assert_eq!(readings, expected);
    }

    #[test]
    fn cache_written_before_new_fields_decodes_non_legacy_with_them_empty() {
        let old_json = json!({
            "states": {
                "/repo/feat": {
                    "branch": "feat",
                    "state": "open",
                    "number": 12,
                    "url": "https://github.com/org/repo/pull/12",
                    "ci": "passing",
                    "ci_sha": "abc123"
                }
            },
            "branch_ci": {"/repo/main": "passing"},
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_500,
                    "ok": true,
                    "consecutive_failures": 0
                },
                "gt:codeberg.org:org/repo": {
                    "refreshed_at_ms": 2_000,
                    "ok": false,
                    "consecutive_failures": 2
                }
            },
            "head_seen": {"/repo/main": "def456"},
            "path_repos": {
                "/repo/feat": "gh:github.com:org/repo",
                "/repo/main": "gh:github.com:org/repo"
            }
        });
        let old: PrStateCache = serde_json::from_value(old_json).unwrap();
        assert_eq!(old.branch_ci.get("/repo/main"), Some(&WorktreeCi::Passing));
        assert!(old.branch_ci_sha.is_empty());
        assert_eq!(
            old.head_seen.get("/repo/main").map(String::as_str),
            Some("def456")
        );
        assert_eq!(
            old.path_repos.get("/repo/main").map(String::as_str),
            Some("gh:github.com:org/repo")
        );
        assert_eq!(
            old.repos["gh:github.com:org/repo"].last_ok_at_ms(),
            Some(1_500),
            "old ok=true RepoProbe reports refreshed_at_ms as last success"
        );
        assert_eq!(old.repos["gh:github.com:org/repo"].last_ok_at_ms, None);
        assert_eq!(old.repos["gh:github.com:org/repo"].failure_reason, None);
        assert_eq!(
            old.repos["gt:codeberg.org:org/repo"].last_ok_at_ms(),
            None,
            "old ok=false RepoProbe has no known last success"
        );
        assert_eq!(old.repos["gt:codeberg.org:org/repo"].failure_reason, None);
    }

    #[test]
    fn pr_state_cache_new_fields_round_trip_and_drop_orphan_sha() {
        let populated = PrStateCache {
            branch_ci: BTreeMap::from([("/repo/main".to_owned(), WorktreeCi::Passing)]),
            branch_ci_sha: BTreeMap::from([("/repo/main".to_owned(), "abc123".to_owned())]),
            repos: BTreeMap::from([
                (
                    "gh:github.com:org/repo".to_owned(),
                    RepoProbe {
                        refreshed_at_ms: 3_000,
                        ok: false,
                        consecutive_failures: 1,
                        last_ok_at_ms: Some(1_500),
                        failure_reason: Some(ProbeFailureReason::Auth),
                    },
                ),
                (
                    "gt:codeberg.org:org/repo".to_owned(),
                    RepoProbe {
                        refreshed_at_ms: 4_000,
                        ok: true,
                        consecutive_failures: 0,
                        last_ok_at_ms: Some(4_000),
                        failure_reason: None,
                    },
                ),
            ]),
            ..PrStateCache::default()
        };
        let encoded: serde_json::Value = serde_json::to_value(&populated).unwrap();
        assert_eq!(
            encoded["repos"]["gh:github.com:org/repo"]["failure_reason"],
            "auth"
        );
        assert!(
            encoded["repos"]["gt:codeberg.org:org/repo"]
                .get("failure_reason")
                .is_none(),
            "failure_reason is omitted when None"
        );
        let decoded: PrStateCache = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.branch_ci_sha, populated.branch_ci_sha);
        assert_eq!(decoded.repos, populated.repos);

        let orphan: PrStateCache = serde_json::from_value(json!({
            "branch_ci": {},
            "branch_ci_sha": {"/repo/orphan": "deadbeef"}
        }))
        .unwrap();
        assert!(orphan.branch_ci_sha.is_empty());
    }
}
