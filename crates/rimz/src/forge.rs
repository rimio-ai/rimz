//! Pure forge PR and remote parsing; command execution stays in callers.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use crate::store::snapshot::{PrStack, StackPr, WorktreeCi, WorktreePrState};

pub mod pr_state;

/// Signals derived from successful forge probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgeSignal {
    CiPassed,
    CiFailed,
    PrOpened,
    PrMerged,
    PrClosed,
    PrBehind,
    PrConflicted,
    PrQueued,
    PrDequeued,
}

impl ForgeSignal {
    pub const ALL: &[Self] = &[
        Self::CiPassed,
        Self::CiFailed,
        Self::PrOpened,
        Self::PrMerged,
        Self::PrClosed,
        Self::PrBehind,
        Self::PrConflicted,
        Self::PrQueued,
        Self::PrDequeued,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CiPassed => "ci.passed",
            Self::CiFailed => "ci.failed",
            Self::PrOpened => "pr.opened",
            Self::PrMerged => "pr.merged",
            Self::PrClosed => "pr.closed",
            Self::PrBehind => "pr.behind",
            Self::PrConflicted => "pr.conflicted",
            Self::PrQueued => "pr.queued",
            Self::PrDequeued => "pr.dequeued",
        }
    }
}

const GH_HEAD_FIELDS: &str = "headRefName,headRepository,headRepositoryOwner,isCrossRepository";
const GT_LIST_FIELDS: &str = "number,state,head,head_repo,base,created_at";
const LIST_LIMIT: &str = "500";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forge {
    GitHubStyle,
    GitLab,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForgeCli {
    Gh,
    Gt,
}
#[derive(Clone, Debug)]
pub(crate) struct RemoteRepo {
    raw: String,
    host: String,
    repo_slug: Option<String>,
    transport: RemoteTransport,
}

#[derive(Clone, Debug)]
enum RemoteTransport {
    Slash(String),
    Scp(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrTarget {
    pub number: u64,
    pub forge: Option<Forge>,
    pub host: Option<String>,
    pub repo: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrHead {
    pub branch: String,
    pub owner: Option<String>,
    pub repo_full_name: Option<String>,
    pub is_cross_repository: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrCandidate {
    pub number: u64,
    pub state: WorktreePrState,
    pub created_at: Option<jiff::Timestamp>,
    pub head_branch: Option<String>,
    pub cross_repo: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GhBulkPr {
    pub(crate) open: Option<pr_state::OpenPrFacts>,
    pub(crate) number: u64,
    pub(crate) state: WorktreePrState,
    pub(crate) created_at: Option<jiff::Timestamp>,
    pub(crate) head_branch: Option<String>,
    pub(crate) cross_repo: Option<bool>,
    pub(crate) head_ci: Option<WorktreeCi>,
    pub(crate) head_ci_sha: Option<String>,
    pub(crate) merge_sha: Option<String>,
    pub(crate) merge_ci: Option<WorktreeCi>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GhBulkResponse {
    pub(crate) refs: BTreeMap<usize, Option<WorktreeCi>>,
    /// The commit each answered branch ref points at, keyed as `refs` is.
    pub(crate) ref_heads: BTreeMap<usize, String>,
    pub(crate) open: Option<Vec<OpenPr>>,
    pub(crate) prs: Vec<Option<GhBulkPr>>,
    pub(crate) commits: Vec<Option<WorktreeCi>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenPr {
    pub(crate) number: u64,
    pub(crate) head: String,
    pub(crate) base: String,
}

pub(crate) fn pr_stack(
    own: u64,
    open: &[OpenPr],
    is_trunk: impl Fn(&str) -> bool,
    depth: usize,
) -> PrStack {
    let mut stack = PrStack::default();
    let Some(own) = open.iter().find(|pr| pr.number == own) else {
        return stack;
    };
    let mut seen = BTreeSet::from([own.number]);
    let member = |pr: &OpenPr| StackPr {
        number: pr.number,
        url: None,
    };
    let mut current = own;
    for _ in 0..depth {
        if is_trunk(&current.base) {
            break;
        }
        let Some(next) = open
            .iter()
            .filter(|pr| pr.head == current.base)
            .max_by_key(|pr| pr.number)
        else {
            break;
        };
        if !seen.insert(next.number) {
            break;
        }
        stack.below.push(member(next));
        current = next;
    }
    stack.below.reverse();
    current = own;
    for _ in 0..depth {
        let mut next = open
            .iter()
            .filter(|pr| pr.base == current.head)
            .collect::<Vec<_>>();
        if next.is_empty() || next.iter().any(|pr| seen.contains(&pr.number)) {
            break;
        }
        next.sort_by_key(|pr| pr.number);
        seen.extend(next.iter().map(|pr| pr.number));
        stack.above.push(next.iter().map(|pr| member(pr)).collect());
        if next.len() != 1 {
            break;
        }
        current = next[0];
    }
    stack
}

pub(crate) fn parse_gt_open_prs(raw: &str, origin_slug: &str) -> Result<Vec<OpenPr>, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let pulls = value
        .as_array()
        .ok_or_else(|| "gt PR list output must be a JSON array".to_owned())?;
    Ok(pulls
        .iter()
        .filter_map(|pull| {
            let head_repo = pull
                .get("head_repo")
                .and_then(Value::as_str)
                .and_then(nonempty)?;
            if !gt_head_repo_matches(&head_repo, origin_slug) {
                return None;
            }
            let (head, candidate) = gt_pr_candidate(pull, Some(origin_slug))?;
            (candidate.state == WorktreePrState::Open).then_some(OpenPr {
                number: candidate.number,
                head,
                base: pull
                    .get("base")
                    .and_then(Value::as_str)
                    .and_then(nonempty)?,
            })
        })
        .collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GtPrDetail {
    pub(crate) state: Option<WorktreePrState>,
    pub(crate) created_at: Option<jiff::Timestamp>,
    pub(crate) head_branch: Option<String>,
    pub(crate) cross_repo: Option<bool>,
    pub(crate) merged_sha: Option<String>,
    pub(crate) head_sha: Option<String>,
}

pub fn parse(raw: &str) -> Result<PrTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("PR must be a number or a pull-request URL".to_owned());
    }
    if trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(PrTarget {
            number: parse_number(trimmed)?,
            forge: None,
            host: None,
            repo: None,
        });
    }

    let url = url::Url::parse(trimmed).ok();
    let segments = url
        .as_ref()
        .and_then(|url| url.path_segments().map(Iterator::collect::<Vec<_>>))
        .unwrap_or_else(|| trimmed.split('/').collect());
    for (index, segment) in segments.iter().enumerate() {
        let marker = clean_segment(segment);
        let forge = match marker {
            "pull" | "pulls" => Forge::GitHubStyle,
            "merge_requests" => Forge::GitLab,
            _ => continue,
        };
        let Some(number) = segments
            .get(index + 1)
            .map(|segment| clean_segment(segment))
        else {
            return Err(format!("PR URL is missing a number after `{marker}`"));
        };
        let (host, repo) = match url.as_ref() {
            Some(url) => {
                let (host, repo) = pr_url_identity(url, &segments, index, forge)
                    .ok_or_else(|| "PR URL must name a host and repository".to_owned())?;
                (Some(host), Some(repo))
            }
            None => (None, None),
        };
        return Ok(PrTarget {
            number: parse_number(number)?,
            forge: Some(forge),
            host,
            repo,
        });
    }

    Err("PR must be a number or a GitHub, Gitea, Forgejo, or GitLab PR URL".to_owned())
}

fn pr_url_identity(
    url: &url::Url,
    segments: &[&str],
    marker_index: usize,
    forge: Forge,
) -> Option<(String, String)> {
    let host = url.host_str()?.to_ascii_lowercase();
    let mut repo_segments = segments[..marker_index].to_vec();
    if forge == Forge::GitLab && repo_segments.last() == Some(&"-") {
        repo_segments.pop();
    }
    let repo = repo_segments.last_mut()?;
    *repo = repo.strip_suffix(".git").unwrap_or(repo);
    if repo_segments.len() < 2 || repo_segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    Some((host, repo_segments.join("/")))
}

impl RemoteRepo {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if ["/", ".", "~"].iter().any(|prefix| raw.starts_with(prefix))
            || raw.contains('\\')
            || raw.as_bytes().get(1) == Some(&b':')
        {
            return None;
        }
        let (host, path, transport) = if let Some((scheme, rest)) = raw.split_once("://") {
            let url = url::Url::parse(raw).ok()?;
            let (authority, path) = rest.split_once('/')?;
            (!authority.is_empty()).then_some(())?;
            (
                url.host_str()?.to_ascii_lowercase(),
                path,
                RemoteTransport::Slash(format!("{scheme}://{authority}")),
            )
        } else {
            let (authority, path, transport) = if let Some((authority, path)) = raw.split_once(':')
            {
                (!authority.contains('/')).then_some(())?;
                (authority, path, RemoteTransport::Scp(authority.to_owned()))
            } else {
                let (authority, path) = raw.split_once('/')?;
                (
                    authority,
                    path,
                    RemoteTransport::Slash(authority.to_owned()),
                )
            };
            (remote_authority_host(authority)?, path, transport)
        };
        let path = normalized_repo_path(path)?;
        let slug = path.strip_suffix(".git").unwrap_or(path);
        let repo_slug = (slug.split('/').count() >= 2).then(|| slug.to_owned());
        Some(Self {
            raw: raw.to_owned(),
            host,
            repo_slug,
            transport,
        })
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn repo_slug(&self) -> Option<&str> {
        self.repo_slug.as_deref()
    }

    pub(crate) fn origin_url(&self) -> String {
        let Ok(mut url) = url::Url::parse(&self.raw) else {
            return self.raw.clone();
        };
        let http = matches!(url.scheme(), "http" | "https");
        let ssh_alias = matches!(url.scheme(), "git+ssh" | "ssh+git");
        if !http && !ssh_alias && url.password().is_none() {
            return self.raw.clone();
        }
        if ssh_alias {
            let _ = url.set_scheme("ssh");
        }
        if http {
            let _ = url.set_username("");
        }
        let _ = url.set_password(None);
        url.into()
    }

    pub(crate) fn forge(&self) -> Forge {
        if self.host.contains("gitlab") {
            Forge::GitLab
        } else {
            Forge::GitHubStyle
        }
    }

    pub(crate) fn forge_cli(&self) -> Option<ForgeCli> {
        if self.host == "github.com" {
            return Some(ForgeCli::Gh);
        }
        ["gitea", "forgejo", "codeberg"]
            .iter()
            .any(|name| self.host.contains(name))
            .then_some(ForgeCli::Gt)
            .filter(|_| self.repo_slug.is_some())
    }

    pub(crate) fn repo_key(&self, cli: ForgeCli) -> String {
        let repo = self.repo_slug.as_deref().unwrap_or(&self.raw);
        format!("{}:{}:{repo}", cli.program(), self.host())
    }

    pub(crate) fn pr_web_url(&self, number: u64) -> Option<String> {
        let repo = self.repo_slug()?;
        let path = match (self.forge(), self.forge_cli()) {
            (Forge::GitLab, _) => format!("-/merge_requests/{number}"),
            (_, Some(ForgeCli::Gt)) => format!("pulls/{number}"),
            (Forge::GitHubStyle, _) => format!("pull/{number}"),
        };
        Some(format!("https://{}/{repo}/{path}", self.host()))
    }

    pub(crate) fn checks_web_url(&self, head: &str) -> Option<String> {
        let repo = self.repo_slug()?;
        let suffix = match self.forge_cli()? {
            ForgeCli::Gh => "/checks",
            ForgeCli::Gt => "",
        };
        Some(format!(
            "https://{}/{repo}/commit/{head}{suffix}",
            self.host()
        ))
    }

    pub(crate) fn matches_target(&self, target: &PrTarget) -> bool {
        let Some((host, repo)) = target.host.as_deref().zip(target.repo.as_deref()) else {
            return true;
        };
        host.eq_ignore_ascii_case(&self.host)
            && self
                .repo_slug()
                .is_some_and(|origin| repo.eq_ignore_ascii_case(origin))
    }

    pub(crate) fn sibling_url(&self, repo_full_name: &str) -> Option<String> {
        let repo = normalized_repo_path(repo_full_name.trim())?;
        let raw = self.raw.trim_end_matches('/');
        let suffix = if raw.ends_with(".git") { ".git" } else { "" };
        Some(match &self.transport {
            RemoteTransport::Slash(base) => format!("{base}/{repo}{suffix}"),
            RemoteTransport::Scp(authority) => format!("{authority}:{repo}{suffix}"),
        })
    }
}

fn normalized_repo_path(path: &str) -> Option<&str> {
    let path = path.trim_matches('/');
    (!path.is_empty() && path.split('/').all(|segment| !segment.is_empty())).then_some(path)
}

fn remote_authority_host(authority: &str) -> Option<String> {
    let host = authority.rsplit('@').next().unwrap_or_default();
    (!matches!(host, "" | "." | "..") && !host.chars().any(char::is_whitespace))
        .then(|| host.to_ascii_lowercase())
}

fn parse_gh_pr_view_json(raw: &str) -> Result<PrHead, String> {
    #[derive(Deserialize)]
    struct Pull {
        #[serde(rename = "headRefName")]
        head_ref_name: String,
        #[serde(rename = "headRepository")]
        head_repository: Option<Repository>,
        #[serde(rename = "headRepositoryOwner")]
        head_repository_owner: Option<Owner>,
        #[serde(rename = "isCrossRepository", default)]
        is_cross_repository: Option<bool>,
    }

    #[derive(Deserialize)]
    struct Repository {
        name: String,
    }

    #[derive(Deserialize)]
    struct Owner {
        login: String,
    }

    let pull: Pull = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let branch = required_json_text(&pull.head_ref_name, "gh PR head branch")?;
    let owner = pull
        .head_repository_owner
        .and_then(|owner| nonempty(owner.login));
    let repo_full_name = owner
        .as_deref()
        .zip(
            pull.head_repository
                .and_then(|repo| nonempty(repo.name))
                .as_deref(),
        )
        .map(|(owner, repo)| format!("{owner}/{repo}"));
    Ok(PrHead {
        branch,
        owner,
        repo_full_name,
        is_cross_repository: pull.is_cross_repository,
    })
}

/// Parse the Gitea pull request from `gt api repos/<slug>/pulls/<N>`.
fn parse_gt_pr_head_json(raw: &str) -> Result<PrHead, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| format!("gt PR payload: {err}"))?;
    let head = value
        .get("head")
        .and_then(Value::as_object)
        .ok_or_else(|| "gt PR payload: missing head object".to_owned())?;
    let label = head
        .get("label")
        .and_then(Value::as_str)
        .ok_or_else(|| "gt PR payload: missing head.label".to_owned())?;
    let branch = required_json_text(label, "gt PR head branch")?;
    let info = gt_pr_head_info(&value);
    let owner = info
        .repo_full_name
        .as_deref()
        .and_then(|repo| repo.split_once('/'))
        .and_then(|(owner, _)| nonempty(owner));
    let is_cross_repository = gt_pr_cross_repo(
        info.repo_full_name.as_deref(),
        info.base_full_name.as_deref(),
        false,
    );
    Ok(PrHead {
        branch,
        owner,
        repo_full_name: info.repo_full_name,
        is_cross_repository,
    })
}

struct GtPrHeadInfo {
    branch: Option<String>,
    repo_full_name: Option<String>,
    base_full_name: Option<String>,
    head_repo_null: bool,
}

fn strip_gt_owner_prefix(label: &str) -> Option<String> {
    let trimmed = label.trim();
    let branch = trimmed
        .split_once(':')
        .map_or(trimmed, |(_, branch)| branch);
    nonempty(branch)
}

fn gt_pr_head_info(value: &Value) -> GtPrHeadInfo {
    let head = value.get("head");
    let head_repo = head.and_then(|head| head.get("repo"));
    GtPrHeadInfo {
        branch: head
            .and_then(|head| head.get("label"))
            .and_then(Value::as_str)
            .and_then(strip_gt_owner_prefix),
        repo_full_name: head_repo
            .and_then(|repo| repo.get("full_name"))
            .and_then(Value::as_str)
            .and_then(nonempty),
        base_full_name: value
            .get("base")
            .and_then(|base| base.get("repo"))
            .and_then(|repo| repo.get("full_name"))
            .and_then(Value::as_str)
            .and_then(nonempty),
        head_repo_null: head_repo.is_some_and(Value::is_null),
    }
}

fn gt_pr_cross_repo(
    head_repo: Option<&str>,
    base_repo: Option<&str>,
    head_repo_null: bool,
) -> Option<bool> {
    if head_repo_null {
        return Some(true);
    }
    head_repo
        .zip(base_repo)
        .map(|(head, base)| !gt_head_repo_matches(head, base))
}

fn required_json_text(raw: &str, label: &str) -> Result<String, String> {
    nonempty(raw).ok_or_else(|| format!("{label} is empty"))
}

fn nonempty(raw: impl AsRef<str>) -> Option<String> {
    let raw = raw.as_ref().trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

impl Forge {
    pub(crate) fn pr_refspec(self, number: u64) -> String {
        match self {
            Self::GitHubStyle => format!("refs/pull/{number}/head"),
            Self::GitLab => format!("refs/merge-requests/{number}/head"),
        }
    }
}

impl ForgeCli {
    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::Gh => "gh",
            Self::Gt => "gt",
        }
    }

    pub(crate) fn pr_head_args(
        self,
        number: u64,
        remote: &RemoteRepo,
    ) -> Result<Vec<String>, String> {
        Ok(match self {
            Self::Gh => ["pr", "view", &number.to_string(), "--json", GH_HEAD_FIELDS]
                .map(str::to_owned)
                .into(),
            Self::Gt => {
                let repo = remote
                    .repo_slug()
                    .ok_or_else(|| "could not derive the origin repository for gt".to_owned())?;
                let origin_url = remote.origin_url();
                let endpoint = format!("repos/{repo}/pulls/{number}");
                gt_api_args(&endpoint, &origin_url)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            }
        })
    }

    pub(crate) fn decode_pr_head(self, raw: &str) -> Result<PrHead, String> {
        match self {
            Self::Gh => parse_gh_pr_view_json(raw),
            Self::Gt => parse_gt_pr_head_json(raw),
        }
    }
}

fn parse_number(raw: &str) -> Result<u64, String> {
    if raw.is_empty() {
        return Err("PR number cannot be empty".to_owned());
    }
    if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("PR number `{raw}` must contain only digits"));
    }
    raw.parse::<u64>()
        .map_err(|_| format!("PR number `{raw}` is too large"))
}

fn clean_segment(segment: &str) -> &str {
    segment.split(['?', '#']).next().unwrap_or(segment).trim()
}

const GH_COMMIT_CI_FIELDS: &str = "oid statusCheckRollup { state } checkSuites(last: 20) { nodes { status conclusion checkRuns { totalCount } workflowRun { runNumber workflow { id } } } }";

/// Build one aliased GitHub GraphQL query for branch PRs, commit rollups, and commit check suites
/// (queried on `sha` and `ref` aliases only, as the fallback when a commit has no rollup).
pub(crate) fn github_bulk_query(
    include_open: bool,
    repo_slug: &str,
    branches: &[&str],
    oids: &[&str],
    refs: &[usize],
) -> String {
    let (owner, repo) = repo_slug.split_once('/').unwrap_or(("", repo_slug));
    let mut fields = Vec::with_capacity(branches.len() + oids.len() + 1);
    // Keep an empty alias plan valid for a repo whose local HEAD is unavailable.
    fields.push("id".to_owned());
    if include_open {
        fields.push("open: pullRequests(first: 100, states: [OPEN], orderBy: {field: UPDATED_AT, direction: DESC}) { nodes { number headRefName baseRefName isCrossRepository } }".to_owned());
    }
    for (index, branch) in branches.iter().enumerate() {
        if refs.contains(&index) {
            fields.push(format!(
                "ref{index}: ref(qualifiedName: {}) {{ target {{ ... on Commit {{ {GH_COMMIT_CI_FIELDS} }} }} }}",
                graphql_string(&format!("refs/heads/{branch}"))
            ));
        }
        fields.push(format!(
            "pr{index}: pullRequests(first: 10, headRefName: {}, states: [OPEN, MERGED, CLOSED], orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ nodes {{ number state createdAt headRefName isCrossRepository statusCheckRollup {{ state commit {{ oid }} }} mergeCommit {{ oid statusCheckRollup {{ state }} }} }} }}",
            graphql_string(branch)
        ));
        fields.push(format!(
            "facts{index}: pullRequests(first: 1, headRefName: {}, states: [OPEN], orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ nodes {{ number headRefOid mergeable isCrossRepository isDraft reviewDecision baseRef {{ name compare(headRef: {}) {{ behindBy }} }} mergeQueueEntry {{ enqueuedAt }} autoMergeRequest {{ enabledAt }} timelineItems(last: 1, itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) {{ nodes {{ ... on RemovedFromMergeQueueEvent {{ createdAt reason beforeCommit {{ oid }} }} }} }} }} }}",
            graphql_string(branch),
            graphql_string(branch)
        ));
    }
    for (index, oid) in oids.iter().enumerate() {
        fields.push(format!(
            "sha{index}: object(oid: {}) {{ ... on Commit {{ {GH_COMMIT_CI_FIELDS} }} }}",
            graphql_string(oid)
        ));
    }
    format!(
        "query {{ repository(owner: {}, name: {}) {{ {} }} }}",
        graphql_string(owner),
        graphql_string(repo),
        fields.join(" ")
    )
}

fn graphql_string(raw: &str) -> String {
    Value::String(raw.to_owned()).to_string()
}

/// Parse the indexed aliases from a GitHub bulk GraphQL response.
///
/// For `sha` and `ref` commit aliases, CI comes from `statusCheckRollup` when present, falling
/// back to the commit's Actions `checkSuites` only when `statusCheckRollup` is null. Pull-request
/// aliases and their merge commits read only `statusCheckRollup`.
pub(crate) fn parse_github_bulk_response(
    include_open: bool,
    raw: &str,
    branch_count: usize,
    oid_count: usize,
) -> Result<GhBulkResponse, String> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        errors: Option<Vec<Value>>,
        data: Option<Data>,
    }

    #[derive(Deserialize)]
    struct Data {
        repository: Option<serde_json::Map<String, Value>>,
    }

    #[derive(Deserialize)]
    struct PullConnection {
        nodes: Vec<Pull>,
    }

    #[derive(Deserialize)]
    struct FactsConnection {
        nodes: Vec<Option<FactsPull>>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FactsPull {
        number: u64,
        head_ref_oid: String,
        mergeable: String,
        is_cross_repository: bool,
        is_draft: Option<bool>,
        review_decision: Option<String>,
        base_ref: Option<BaseRef>,
        #[serde(default)]
        merge_queue_entry: Option<QueueEntry>,
        #[serde(default)]
        auto_merge_request: Option<AutoMergeRequest>,
        #[serde(default)]
        timeline_items: Option<QueueRemovals>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct QueueEntry {
        enqueued_at: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AutoMergeRequest {
        enabled_at: Option<String>,
    }

    #[derive(Deserialize)]
    struct QueueRemovals {
        nodes: Option<Vec<Option<QueueRemoval>>>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct QueueRemoval {
        created_at: Option<String>,
        reason: Option<String>,
        before_commit: Option<CommitOid>,
    }

    #[derive(Deserialize)]
    struct CommitOid {
        oid: String,
    }

    #[derive(Deserialize)]
    struct BaseRef {
        name: String,
        compare: Option<Comparison>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Comparison {
        behind_by: u64,
    }

    #[derive(Deserialize)]
    struct OpenConnection {
        nodes: Vec<OpenPull>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OpenPull {
        number: u64,
        head_ref_name: String,
        base_ref_name: String,
        is_cross_repository: bool,
    }

    #[derive(Deserialize)]
    struct Pull {
        number: u64,
        state: String,
        #[serde(default, rename = "headRefName")]
        head_ref_name: Option<String>,
        #[serde(default, rename = "isCrossRepository")]
        is_cross_repository: Option<bool>,
        #[serde(rename = "createdAt")]
        created_at: Option<String>,
        #[serde(rename = "statusCheckRollup")]
        status_check_rollup: Option<Rollup>,
        #[serde(rename = "mergeCommit")]
        merge_commit: Option<Commit>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Commit {
        oid: String,
        status_check_rollup: Option<Rollup>,
        check_suites: Option<CheckSuiteConnection>,
    }

    #[derive(Deserialize)]
    struct CheckSuiteConnection {
        nodes: Option<Vec<Option<CheckSuite>>>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CheckSuite {
        status: Option<String>,
        conclusion: Option<String>,
        check_runs: Option<CheckRunCount>,
        workflow_run: Option<WorkflowRun>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CheckRunCount {
        total_count: Option<u64>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WorkflowRun {
        run_number: Option<u64>,
        workflow: Option<Workflow>,
    }

    #[derive(Deserialize)]
    struct Workflow {
        id: Option<String>,
    }

    /// The CI of a commit GitHub gives no rollup, from its Actions suites that ran anything.
    /// Only the newest run of each workflow counts: every dispatch adds a suite of its own, so
    /// an older failed one would otherwise outlive the run that replaced it. A newest run with
    /// no check runs counts for nothing and still hides the runs before it: it may be a
    /// dispatch whose jobs have not started, whose older verdict no longer stands.
    fn ci_from_check_suites(connection: &CheckSuiteConnection) -> Option<WorktreeCi> {
        let mut latest: BTreeMap<Option<&str>, (Option<u64>, &CheckSuite)> = BTreeMap::new();
        for suite in connection.nodes.iter().flatten().flatten() {
            let Some(run) = suite.workflow_run.as_ref() else {
                continue;
            };
            let workflow = run
                .workflow
                .as_ref()
                .and_then(|workflow| workflow.id.as_deref());
            let newest = latest.entry(workflow).or_insert((run.run_number, suite));
            if run.run_number > newest.0 {
                *newest = (run.run_number, suite);
            }
        }

        let mut saw_passing = false;
        let mut saw_failing = false;
        for (_, suite) in latest.into_values() {
            let ran = suite
                .check_runs
                .as_ref()
                .and_then(|runs| runs.total_count)
                .is_some_and(|count| count > 0);
            if !ran {
                continue;
            }
            let finished = suite
                .status
                .as_deref()
                .is_some_and(|status| status.trim().eq_ignore_ascii_case("COMPLETED"));
            let conclusion = suite
                .conclusion
                .as_deref()
                .map(str::trim)
                .filter(|conclusion| !conclusion.is_empty());
            let Some(conclusion) = conclusion.filter(|_| finished) else {
                return Some(WorktreeCi::Pending);
            };
            if conclusion.eq_ignore_ascii_case("SKIPPED")
                || conclusion.eq_ignore_ascii_case("NEUTRAL")
            {
                continue;
            }
            if conclusion.eq_ignore_ascii_case("SUCCESS") {
                saw_passing = true;
            } else {
                saw_failing = true;
            }
        }
        if saw_failing {
            Some(WorktreeCi::Failing)
        } else if saw_passing {
            Some(WorktreeCi::Passing)
        } else {
            None
        }
    }

    fn commit_ci(commit: &Commit) -> Option<WorktreeCi> {
        match &commit.status_check_rollup {
            Some(rollup) => rollup.state.as_deref().and_then(ci_from_gh_rollup_state),
            None => commit.check_suites.as_ref().and_then(ci_from_check_suites),
        }
    }

    #[derive(Deserialize)]
    struct Rollup {
        state: Option<String>,
        #[serde(default)]
        commit: Option<CommitOid>,
    }

    #[derive(Deserialize)]
    struct BranchRef {
        target: Option<Commit>,
    }

    let response: Response = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let mut failed_facts = BTreeSet::new();
    let mut failed_reviews = BTreeSet::new();
    for error in response.errors.iter().flatten() {
        let path = error.get("path").and_then(Value::as_array);
        // Check suites are only the fallback of a commit with no rollup, so an error inside
        // them (a token that cannot read Actions runs) costs that fallback, never the probe.
        if path.is_some_and(|path| path.iter().any(|segment| segment == "checkSuites")) {
            continue;
        }
        let alias = path.and_then(|path| path.get(1)).and_then(Value::as_str);
        let Some(alias) = alias.filter(|alias| {
            path.and_then(|path| path.first()).and_then(Value::as_str) == Some("repository")
                && (0..branch_count).any(|index| *alias == format!("facts{index}"))
        }) else {
            return Err("github GraphQL response contains errors".to_owned());
        };
        // A nulled entry or re-arm request would surface a stale removal.
        let queue_field = |segment: &Value| {
            matches!(
                segment.as_str(),
                Some("mergeQueueEntry" | "autoMergeRequest" | "timelineItems")
            )
        };
        if path.is_some_and(|path| path.iter().any(queue_field)) {
            return Err("github GraphQL response has a merge-queue field error".to_owned());
        }
        if path.is_some_and(|path| path.iter().any(|segment| segment == "reviewDecision")) {
            failed_reviews.insert(alias);
        } else {
            failed_facts.insert(alias);
        }
    }
    let repository = response
        .data
        .and_then(|data| data.repository)
        .ok_or_else(|| "github GraphQL response has no repository data".to_owned())?;

    let mut prs = Vec::with_capacity(branch_count);
    for index in 0..branch_count {
        let alias = format!("pr{index}");
        let value = repository
            .get(&alias)
            .ok_or_else(|| format!("github GraphQL response is missing alias `{alias}`"))?;
        let connection: PullConnection =
            serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
        let mut best = connection
            .nodes
            .into_iter()
            .filter(|pull| {
                !pull.is_cross_repository.unwrap_or(false)
                    || !repository.contains_key(&format!("ref{index}"))
            })
            .filter_map(|pull| {
                let state = parse_pr_state(&pull.state)?;
                let merge_commit = pull
                    .merge_commit
                    .filter(|_| state == WorktreePrState::Merged);
                let head_ci = pull
                    .status_check_rollup
                    .as_ref()
                    .and_then(|rollup| rollup.state.as_deref())
                    .and_then(ci_from_gh_rollup_state);
                Some(GhBulkPr {
                    open: None,
                    number: pull.number,
                    state,
                    created_at: pull
                        .created_at
                        .as_deref()
                        .and_then(|created_at| created_at.parse().ok()),
                    head_branch: pull.head_ref_name.as_deref().and_then(nonempty),
                    cross_repo: pull.is_cross_repository,
                    head_ci,
                    head_ci_sha: head_ci.and_then(|_| {
                        pull.status_check_rollup
                            .and_then(|rollup| rollup.commit)
                            .and_then(|commit| nonempty(commit.oid))
                    }),
                    merge_sha: merge_commit
                        .as_ref()
                        .and_then(|commit| nonempty(&commit.oid)),
                    merge_ci: merge_commit
                        .as_ref()
                        .and_then(|commit| commit.status_check_rollup.as_ref())
                        .and_then(|rollup| rollup.state.as_deref())
                        .and_then(ci_from_gh_rollup_state),
                })
            })
            .fold(None, |current, next| {
                Some(prefer_github_bulk_pr(current, next))
            });
        let alias = format!("facts{index}");
        let value = repository
            .get(&alias)
            .ok_or_else(|| format!("github GraphQL response is missing alias `{alias}`"))?;
        let facts: Option<FactsConnection> =
            serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
        if let Some(pr) = &mut best
            && pr.state == WorktreePrState::Open
            && let Some(facts) = facts
                .into_iter()
                .flat_map(|facts| facts.nodes)
                .flatten()
                .find(|facts| facts.number == pr.number)
            && let Some(head) = nonempty(&facts.head_ref_oid)
        {
            let mergeability = match facts.mergeable.as_str() {
                "MERGEABLE" => Some(pr_state::SettledMergeability::Mergeable(head.clone())),
                "CONFLICTING" => Some(pr_state::SettledMergeability::Conflicting(head.clone())),
                _ => None,
            };
            let review = match (facts.is_draft, failed_reviews.contains(alias.as_str())) {
                (Some(true), _) => Some(pr_state::PrReview::Draft),
                (Some(false), false) => match facts.review_decision.as_deref() {
                    Some("CHANGES_REQUESTED") => Some(pr_state::PrReview::ChangesRequested),
                    Some("REVIEW_REQUIRED") => Some(pr_state::PrReview::Required),
                    Some("APPROVED") => Some(pr_state::PrReview::Approved),
                    None => Some(pr_state::PrReview::None),
                    _ => None,
                },
                _ => None,
            };
            let auto_merge = facts.auto_merge_request.is_some();
            let enabled_at = facts
                .auto_merge_request
                .and_then(|request| request.enabled_at)
                .and_then(|at| at.parse::<jiff::Timestamp>().ok());
            let queue = match facts.merge_queue_entry {
                Some(entry) => Some(pr_state::PrQueueFact::Queued {
                    at: entry.enqueued_at,
                }),
                None => facts
                    .timeline_items
                    .and_then(|removals| removals.nodes)
                    .and_then(|nodes| nodes.into_iter().flatten().next_back())
                    // A removal by merge belongs to `pr.merged`, even while the PR still reads open.
                    .filter(|removal| removal.reason.as_deref() != Some("merged"))
                    .and_then(|removal| {
                        let at = removal.created_at?;
                        // An auto-merge request enabled since re-armed the PR.
                        if let Some(enabled_at) = enabled_at
                            && at
                                .parse::<jiff::Timestamp>()
                                .is_ok_and(|removed_at| enabled_at > removed_at)
                        {
                            return None;
                        }
                        Some(pr_state::PrQueueFact::Dequeued {
                            at,
                            reason: removal.reason,
                            commit: removal.before_commit.and_then(|commit| nonempty(commit.oid)),
                        })
                    }),
            };
            pr.open = Some(pr_state::OpenPrFacts {
                head,
                base: facts.base_ref.as_ref().map(|base| base.name.clone()),
                behind_by: facts
                    .base_ref
                    .filter(|_| {
                        !facts.is_cross_repository && !failed_facts.contains(alias.as_str())
                    })
                    .and_then(|base| base.compare)
                    .map(|compare| compare.behind_by),
                mergeability,
                auto_merge,
                review,
                queue,
            });
        }
        prs.push(best);
    }

    let mut commits = Vec::with_capacity(oid_count);
    for index in 0..oid_count {
        let alias = format!("sha{index}");
        let value = repository
            .get(&alias)
            .ok_or_else(|| format!("github GraphQL response is missing alias `{alias}`"))?;
        let commit = if value.is_null() {
            None
        } else {
            Some(serde_json::from_value::<Commit>(value.clone()).map_err(|err| err.to_string())?)
        };
        commits.push(commit.as_ref().and_then(commit_ci));
    }
    let open = if include_open {
        let value = repository
            .get("open")
            .ok_or_else(|| "github GraphQL response is missing alias `open`".to_owned())?;
        let connection: OpenConnection =
            serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
        Some(
            connection
                .nodes
                .into_iter()
                .filter(|pr| !pr.is_cross_repository)
                .map(|pr| OpenPr {
                    number: pr.number,
                    head: pr.head_ref_name,
                    base: pr.base_ref_name,
                })
                .collect(),
        )
    } else {
        None
    };
    let mut refs = BTreeMap::new();
    let mut ref_heads = BTreeMap::new();
    for index in 0..branch_count {
        if let Some(value) = repository.get(&format!("ref{index}")) {
            let reference: Option<BranchRef> =
                serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
            let target = reference.and_then(|reference| reference.target);
            if let Some(head) = target.as_ref().and_then(|commit| nonempty(&commit.oid)) {
                ref_heads.insert(index, head);
            }
            let ci = target.as_ref().and_then(commit_ci);
            refs.insert(index, ci);
        }
    }
    Ok(GhBulkResponse {
        prs,
        commits,
        open,
        refs,
        ref_heads,
    })
}

fn prefer_github_bulk_pr(current: Option<GhBulkPr>, next: GhBulkPr) -> GhBulkPr {
    match current {
        Some(current)
            if github_bulk_pr_state_rank(current.state)
                >= github_bulk_pr_state_rank(next.state) =>
        {
            current
        }
        _ => next,
    }
}

fn github_bulk_pr_state_rank(state: WorktreePrState) -> u8 {
    match state {
        WorktreePrState::Closed => 0,
        WorktreePrState::Merged => 1,
        WorktreePrState::Open => 2,
    }
}

fn ci_from_gh_rollup_state(raw: &str) -> Option<WorktreeCi> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SUCCESS" => Some(WorktreeCi::Passing),
        "FAILURE" | "ERROR" => Some(WorktreeCi::Failing),
        "PENDING" | "EXPECTED" => Some(WorktreeCi::Pending),
        _ => None,
    }
}

pub(crate) fn parse_gt_pr_list_json(
    raw: &str,
    branch: &str,
    origin_slug: Option<&str>,
) -> Result<Option<PrCandidate>, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let pulls = value
        .as_array()
        .ok_or_else(|| "gt PR list output must be a JSON array".to_owned())?;
    Ok(pulls
        .iter()
        .filter_map(|pull| gt_pr_candidate(pull, origin_slug))
        .filter(|(head, _)| head == branch)
        .map(|(_, candidate)| candidate)
        .fold(None, |current, next| Some(prefer_candidate(current, next))))
}

pub(crate) fn parse_gt_pr_list_links(
    raw: &str,
    origin_slug: Option<&str>,
) -> Result<BTreeMap<String, PrCandidate>, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let pulls = value
        .as_array()
        .ok_or_else(|| "gt PR list output must be a JSON array".to_owned())?;
    let mut links = BTreeMap::new();
    for pull in pulls {
        let Some((branch, candidate)) = gt_pr_candidate(pull, origin_slug) else {
            continue;
        };
        links.insert(
            branch.clone(),
            prefer_candidate(links.get(&branch).cloned(), candidate),
        );
    }
    Ok(links)
}

/// Parse the Gitea payload from `gt api repos/<slug>/pulls/<number>`.
pub(crate) fn parse_gt_pr_detail_json(
    raw: &str,
    origin_slug: Option<&str>,
) -> Result<GtPrDetail, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let info = gt_pr_head_info(&value);
    let target_slug = info.base_full_name.as_deref().or(origin_slug);
    let cross_repo = gt_pr_cross_repo(
        info.repo_full_name.as_deref(),
        target_slug,
        info.head_repo_null,
    );
    Ok(GtPrDetail {
        state: pr_detail_state_from_value(&value),
        created_at: value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|created_at| created_at.parse().ok()),
        head_branch: info.branch,
        cross_repo,
        merged_sha: text(value.get("merge_commit_sha")),
        head_sha: text(value.get("head").and_then(|head| head.get("sha"))),
    })
}

/// Build bounded `gt pr list` argv for open-set and transition probes.
pub(crate) fn gt_pr_list_args<'a>(state: &'a str, repo_url: &'a str) -> Vec<&'a str> {
    vec![
        "pr",
        "list",
        "--state",
        state,
        "--limit",
        LIST_LIMIT,
        "--json",
        GT_LIST_FIELDS,
        "-R",
        repo_url,
        "--no-input",
    ]
}

pub(crate) fn gt_api_args<'a>(endpoint: &'a str, repo_url: &'a str) -> Vec<&'a str> {
    vec!["api", endpoint, "-R", repo_url, "--no-input"]
}

/// Build the Gitea combined commit-status endpoint used for CI enrichment.
pub(crate) fn gt_commit_status_endpoint(repo_slug: &str, branch: &str) -> String {
    let branch = url::form_urlencoded::byte_serialize(branch.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!("repos/{repo_slug}/commits/{branch}/status")
}

/// Parse Gitea's combined commit status and the commit it was resolved at.
///
/// Gitea answers a commit no check reported on with `state: "pending"`, `total_count: 0`, and
/// `statuses` null or empty. That response carries no verdict, so the commit has no CI rather
/// than CI in progress.
pub(crate) fn parse_gt_combined_status(
    raw: &str,
) -> Result<(Option<WorktreeCi>, Option<String>), String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "gt combined commit status must be a JSON object".to_owned())?;
    if reports_no_statuses(object) {
        return Ok((None, None));
    }
    let verdict = object
        .get("state")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .and_then(|state| match state.as_str() {
            "success" => Some(WorktreeCi::Passing),
            "pending" => Some(WorktreeCi::Pending),
            "failure" | "error" | "warning" => Some(WorktreeCi::Failing),
            _ => None,
        });
    let sha = verdict.and_then(|_| object.get("sha").and_then(Value::as_str).and_then(nonempty));
    Ok((verdict, sha))
}

pub(crate) fn parse_gt_error_status(stderr: &str) -> Option<u16> {
    stderr.lines().rev().find_map(|line| {
        let value: Value = serde_json::from_str(line.trim()).ok()?;
        let status = value.get("error")?.get("status")?.as_u64()?;
        u16::try_from(status).ok()
    })
}

/// Whether a combined status says outright that no status was reported: a zero `total_count`
/// and no status record beside it. A response without a count keeps its aggregate state.
fn reports_no_statuses(object: &serde_json::Map<String, Value>) -> bool {
    object.get("total_count").and_then(Value::as_u64) == Some(0)
        && object
            .get("statuses")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
}

fn pr_detail_state_from_value(value: &Value) -> Option<WorktreePrState> {
    if value.get("merged").and_then(Value::as_bool) == Some(true)
        || value
            .get("merged_at")
            .is_some_and(|merged| !merged.is_null())
    {
        return Some(WorktreePrState::Merged);
    }
    value
        .get("state")
        .and_then(Value::as_str)
        .and_then(parse_pr_state)
}

fn parse_pr_state(raw: &str) -> Option<WorktreePrState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => Some(WorktreePrState::Open),
        "closed" => Some(WorktreePrState::Closed),
        "merged" => Some(WorktreePrState::Merged),
        _ => None,
    }
}

fn prefer_candidate(current: Option<PrCandidate>, next: PrCandidate) -> PrCandidate {
    match current {
        Some(current) if pr_state_rank(current.state) >= pr_state_rank(next.state) => current,
        _ => next,
    }
}

fn pr_state_rank(state: WorktreePrState) -> u8 {
    match state {
        WorktreePrState::Closed => 0,
        WorktreePrState::Open => 1,
        WorktreePrState::Merged => 2,
    }
}

fn gt_head_repo_matches(head_repo: &str, origin_slug: &str) -> bool {
    head_repo.eq_ignore_ascii_case(origin_slug)
}

fn gt_list_cross_repo(value: &Value, origin_slug: Option<&str>) -> Option<bool> {
    let head_repo = value.get("head_repo")?.as_str()?;
    let Some(head_repo) = nonempty(head_repo) else {
        return Some(true);
    };
    let origin_slug = origin_slug?;
    Some(!gt_head_repo_matches(&head_repo, origin_slug))
}

fn gt_pr_candidate(value: &Value, origin_slug: Option<&str>) -> Option<(String, PrCandidate)> {
    let head = value
        .get("head")
        .and_then(Value::as_str)
        .and_then(nonempty)?;
    let candidate = PrCandidate {
        number: value.get("number").and_then(Value::as_u64)?,
        state: value
            .get("state")
            .and_then(Value::as_str)
            .and_then(parse_pr_state)?,
        created_at: value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|created_at| created_at.parse().ok()),
        head_branch: Some(head.clone()),
        cross_repo: gt_list_cross_repo(value, origin_slug),
    };
    Some((head, candidate))
}

#[cfg(test)]
mod tests;
