//! PR-based worktree checkout.
//!
//! Strategy selection keeps review-only, same-repository, and fork checkout paths separate. Forge
//! CLI head resolution and fork remote configuration stay here with the PR-specific git plumbing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::config::{WorktreeConfig, WorktreeHooks};
use crate::forge;

use super::{
    Checkout, CreatedWorktree, ExternalCheckout, FreshWorktree, MarkerProvenance, PushDestination,
    Result, WorktreeCreateTarget, WorktreeErr, WorktreeMarker, add_worktree, discover_owned,
    ensure_repo, git_network_output, git_run, git_stdout, is_ancestor, list_worktrees,
    read_marker_for_worktree, resolve_base_commit, resolve_branch, resolve_fresh_worktree,
    resolve_trunk,
};

const PR_HEAD_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
// PR refs are incremental fetches into an existing clone, but still need enough
// room for ordinary remote latency and repository negotiation.
const PR_FETCH_TIMEOUT: Duration = Duration::from_secs(120);
static TEMP_REF_NONCE: AtomicU64 = AtomicU64::new(0);

/// A pull request head that is on no branch of `origin`: code that is not the user's own, so a
/// checkout holds it only on the caller's confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalPrHead {
    pub number: u64,
    /// The fetched head commit.
    pub commit: String,
    /// The repository the forge names as the head's home, when RimZ asked the forge.
    pub repository: Option<String>,
    /// Why the branches of `origin` could not be read, when they could not: the head then counts
    /// as external unchecked.
    pub branches_unread: Option<String>,
}

impl std::fmt::Display for ExternalPrHead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let commit = self.commit.get(..7).unwrap_or(&self.commit);
        let from = self
            .repository
            .as_ref()
            .map(|repository| format!(" from {repository}"))
            .unwrap_or_default();
        match &self.branches_unread {
            None => write!(
                f,
                "PR #{} is external: its head {commit}{from} is on no branch of origin, so its code \
                 is not verified",
                self.number
            ),
            Some(reason) => write!(
                f,
                "PR #{} is external: origin's branches could not be read ({reason}), so its head \
                 {commit}{from} was not checked and its code is not verified",
                self.number
            ),
        }
    }
}

struct PrContext<'a> {
    hooks: &'a WorktreeHooks,
    number: u64,
    remote: String,
    remote_repo: Option<forge::RemoteRepo>,
    refspec: String,
}

/// Check `pr` out into a new tree, or name the tree that already holds it, which checks nothing.
/// A new tree's head on no branch of `origin` refuses with [`WorktreeErr::PrExternal`] unless
/// `external` carries the caller's confirmation, which the tree's marker then records.
pub fn create_from_pr(
    repo_root: &Path,
    config: &WorktreeConfig,
    pr: &forge::PrTarget,
    name: Option<&str>,
    branch: Option<&str>,
    external: Option<ExternalCheckout>,
) -> Result<CreatedWorktree> {
    config.hooks.validate()?;
    ensure_repo(repo_root)?;
    let requested = name.map(super::parse_requested_name).transpose()?;
    let review_branch = branch.or(requested.as_ref().and_then(|name| name.branch.as_deref()));

    let remote = origin_remote(repo_root, pr.number)?;
    let remote_repo = forge::RemoteRepo::parse(&remote);
    validate_pr_origin(pr, &remote, remote_repo.as_ref())?;
    // A tree recording the PR is named whatever NAME or --branch asks for, before the forge
    // CLI or a fetch.
    if let Some(owned) = discover_owned(repo_root)?
        .into_iter()
        .find(|owned| owned.marker.from_pr == Some(pr.number))
    {
        return Ok(existing_tree(owned.marker));
    }
    let default_name = format!("pr-{}", pr.number);
    let target =
        resolve_fresh_worktree(repo_root, config, name, Some(default_name.as_str()), false);
    let remote_forge = pr.forge.unwrap_or_else(|| {
        remote_repo
            .as_ref()
            .map_or(forge::Forge::GitHubStyle, forge::RemoteRepo::forge)
    });
    let context = PrContext {
        hooks: &config.hooks,
        number: pr.number,
        refspec: remote_forge.pr_refspec(pr.number),
        remote,
        remote_repo,
    };

    if let Some(branch) = review_branch {
        let fresh = require_fresh(target)?;
        let branch = resolve_branch(Some(branch), None, &fresh.name)?;
        return review_only_checkout(repo_root, fresh, &context, branch, None, external);
    }

    let Some((remote_repo, cli)) = context
        .remote_repo
        .as_ref()
        .and_then(|remote| remote.forge_cli().map(|cli| (remote, cli)))
    else {
        let fresh = require_fresh(target)?;
        let branch = resolve_branch(None, fresh.branch.as_deref(), &fresh.name)?;
        return review_only_checkout(
            repo_root,
            fresh,
            &context,
            branch,
            Some("origin has no supported forge CLI".to_owned()),
            external,
        );
    };
    let program = cli.program();
    if crate::utils::env::which(program).is_err() {
        let fresh = require_fresh(target)?;
        let branch = resolve_branch(None, fresh.branch.as_deref(), &fresh.name)?;
        return review_only_checkout(
            repo_root,
            fresh,
            &context,
            branch,
            Some(format!("`{program}` is not installed")),
            external,
        );
    }
    let head = resolve_pr_head_with_cli(repo_root, context.number, cli, remote_repo)?;
    let same_repo = match head.is_cross_repository {
        Some(cross_repository) => !cross_repository,
        None => head
            .repo_full_name
            .as_deref()
            .zip(remote_repo.repo_slug())
            .map(|(head_repo, origin_repo)| head_repo.eq_ignore_ascii_case(origin_repo))
            .ok_or_else(|| WorktreeErr::PrHeadUnresolved {
                number: context.number,
                reason: "forge CLI output did not identify the head repository".to_owned(),
            })?,
    };

    if same_repo {
        same_repo_checkout(repo_root, target, &context, head.branch)
    } else {
        fork_checkout(repo_root, require_fresh(target)?, &context, head, external)
    }
}

/// The tree a PR checkout names instead of creating one: reported as reused, left as it is.
fn existing_tree(marker: WorktreeMarker) -> CreatedWorktree {
    CreatedWorktree {
        stale_base: None,
        trunk_fetch: None,
        marker,
        reused: true,
        included: 0,
        linked: 0,
        push_destination: None,
        review_only_reason: None,
    }
}

fn require_fresh(target: Result<WorktreeCreateTarget>) -> Result<FreshWorktree> {
    match target? {
        WorktreeCreateTarget::Fresh(fresh) => Ok(fresh),
        WorktreeCreateTarget::Reuse(reused) => Err(WorktreeErr::Exists {
            name: reused.marker.name,
            path: reused.marker.worktree_path,
        }),
    }
}

fn origin_remote(repo_root: &Path, number: u64) -> Result<String> {
    git_stdout(repo_root, ["config", "--get", "remote.origin.url"]).map_err(|err| match err {
        WorktreeErr::Git { .. } => WorktreeErr::Parse(format!(
            "could not fetch PR #{}: git remote `origin` is not configured",
            number
        )),
        other => other,
    })
}

fn validate_pr_origin(
    pr: &forge::PrTarget,
    remote: &str,
    remote_repo: Option<&forge::RemoteRepo>,
) -> Result<()> {
    if pr.host.is_some() && !remote_repo.is_some_and(|remote| remote.matches_target(pr)) {
        return Err(WorktreeErr::PrRepoMismatch {
            url_repo: pr.repo.clone().unwrap_or_default(),
            origin_repo: remote_repo
                .and_then(forge::RemoteRepo::repo_slug)
                .unwrap_or(remote)
                .to_owned(),
        });
    }
    Ok(())
}

fn review_only_checkout(
    repo_root: &Path,
    fresh: FreshWorktree,
    context: &PrContext<'_>,
    branch: String,
    review_only_reason: Option<String>,
    external: Option<ExternalCheckout>,
) -> Result<CreatedWorktree> {
    let pr_head = fetch_pr_head(repo_root, context.number, &context.remote, &context.refspec)?;
    let external = external_record(
        context.number,
        &pr_head.oid,
        None,
        origin_branch_tips(repo_root),
        external,
    )?;
    let mut created = add_pr_worktree(
        repo_root,
        fresh,
        branch,
        pr_head.oid.as_str(),
        context.number,
        external,
        context.hooks,
    )?;
    created.review_only_reason = review_only_reason;
    Ok(created)
}

/// Names the checkout already holding the PR's branch, refusing one RimZ cannot hand on, before
/// any fetch; with no holder, fetches the head and creates the tree on the branch.
fn same_repo_checkout(
    repo_root: &Path,
    target: Result<WorktreeCreateTarget>,
    context: &PrContext<'_>,
    branch: String,
) -> Result<CreatedWorktree> {
    validate_pr_branch(repo_root, context.number, &branch)?;
    if let Some((path, main)) = branch_worktree(repo_root, &branch)? {
        return holder_tree(&path, main, branch, context.number);
    }
    let fresh = require_fresh(target)?;
    let remote_ref = format!("origin/{branch}");
    let fetch_refspec = format!("+refs/heads/{branch}:refs/remotes/{remote_ref}");
    git_network_output(
        repo_root,
        [
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "origin",
            fetch_refspec.as_str(),
        ],
        PR_FETCH_TIMEOUT,
    )
    .map_err(pr_fetch_err(context.number, &context.remote))?;
    let remote_head = git_stdout(repo_root, ["rev-parse", remote_ref.as_str()])?;
    let provenance = pr_marker_provenance(repo_root, &remote_head, context.number);
    // A tree that took the branch while the fetch ran stops the checkout as one that held it
    // before, so the branch is not moved under that tree's files.
    if let Some((path, main)) = branch_worktree(repo_root, &branch)? {
        return holder_tree(&path, main, branch, context.number);
    }
    let checkout = match prepare_local_pr_branch(repo_root, &branch, &remote_ref, &remote_head)? {
        LocalPrBranch::New => Checkout::Tracking(&remote_ref),
        LocalPrBranch::Existing => Checkout::Existing,
    };
    add_worktree(
        repo_root,
        fresh.name,
        fresh.path,
        branch,
        provenance,
        checkout,
        context.hooks,
    )
}

/// The answer for a PR whose head branch a tree has checked out: that tree when RimZ manages
/// it and it records no other PR, else the refusal that names the holder.
fn holder_tree(path: &Path, main: bool, branch: String, number: u64) -> Result<CreatedWorktree> {
    if main {
        return Err(WorktreeErr::PrBranchConflict {
            branch,
            detail: format!(
                "it is checked out in the main checkout at {}; switch that checkout to another branch",
                path.display()
            ),
        });
    }
    let marker = read_marker_for_worktree(path)?.ok_or_else(|| WorktreeErr::PrBranchConflict {
        branch: branch.clone(),
        detail: format!(
            "it is checked out at {}, which RimZ does not manage; free the branch there or remove that checkout",
            path.display()
        ),
    })?;
    if let Some(existing) = marker.from_pr.filter(|other| *other != number) {
        return Err(WorktreeErr::PrWorktreeMismatch {
            name: marker.name,
            existing,
            requested: number,
        });
    }
    Ok(existing_tree(marker))
}

fn fork_checkout(
    repo_root: &Path,
    fresh: FreshWorktree,
    context: &PrContext<'_>,
    head: forge::PrHead,
    external: Option<ExternalCheckout>,
) -> Result<CreatedWorktree> {
    validate_pr_branch(repo_root, context.number, &head.branch)?;
    let owner = head
        .owner
        .filter(|owner| !owner.trim().is_empty())
        .ok_or_else(|| WorktreeErr::PrHeadUnresolved {
            number: context.number,
            reason: "forge CLI output did not identify the head repository owner".to_owned(),
        })?;
    let repo_full_name = head
        .repo_full_name
        .ok_or_else(|| WorktreeErr::PrHeadUnresolved {
            number: context.number,
            reason: "forge CLI output did not identify the head repository".to_owned(),
        })?;
    let fork_url = context
        .remote_repo
        .as_ref()
        .and_then(|remote| remote.sibling_url(&repo_full_name))
        .ok_or_else(|| WorktreeErr::PrHeadUnresolved {
            number: context.number,
            reason: "could not build the fork clone URL from origin".to_owned(),
        })?;
    let pr_head = fetch_pr_head(repo_root, context.number, &context.remote, &context.refspec)?;
    let head_branch = head.branch;
    let branch = if local_branch_tip(repo_root, &head_branch).is_none() {
        head_branch.clone()
    } else {
        let prefixed = format!("{owner}/{head_branch}");
        validate_pr_branch(repo_root, context.number, &prefixed)?;
        if local_branch_tip(repo_root, &prefixed).is_some() {
            return Err(WorktreeErr::PrBranchConflict {
                branch: prefixed,
                detail: "both the bare and owner-prefixed branch names already exist".to_owned(),
            });
        }
        prefixed
    };
    let external = external_record(
        context.number,
        &pr_head.oid,
        Some(&repo_full_name),
        origin_branch_tips(repo_root),
        external,
    )?;
    let mut created = add_pr_worktree(
        repo_root,
        fresh,
        branch.clone(),
        pr_head.oid.as_str(),
        context.number,
        external,
        context.hooks,
    )?;
    let remote_key = format!("branch.{branch}.remote");
    git_run(
        repo_root,
        ["config", remote_key.as_str(), fork_url.as_str()],
    )?;
    let merge_key = format!("branch.{branch}.merge");
    let merge_ref = format!("refs/heads/{head_branch}");
    git_run(
        repo_root,
        ["config", merge_key.as_str(), merge_ref.as_str()],
    )?;
    created.push_destination = Some(PushDestination {
        remote: fork_url,
        merge_ref,
    });
    Ok(created)
}

fn pr_fetch_err(number: u64, remote: &str) -> impl FnOnce(WorktreeErr) -> WorktreeErr + '_ {
    move |err| match err {
        WorktreeErr::Git { stderr, .. } => WorktreeErr::PrFetch {
            number,
            remote: remote.to_owned(),
            stderr,
        },
        other => other,
    }
}

struct TempPrHead<'a> {
    repo_root: &'a Path,
    ref_name: String,
    oid: String,
}

impl Drop for TempPrHead<'_> {
    fn drop(&mut self) {
        let _ = git_run(self.repo_root, ["update-ref", "-d", self.ref_name.as_str()]);
    }
}

fn fetch_pr_head<'a>(
    repo_root: &'a Path,
    number: u64,
    remote: &str,
    refspec: &str,
) -> Result<TempPrHead<'a>> {
    let nonce = TEMP_REF_NONCE.fetch_add(1, Ordering::Relaxed);
    let ref_name = format!("refs/rimz/pr/{number}-{}-{nonce}", std::process::id());
    let mut head = TempPrHead {
        repo_root,
        ref_name,
        oid: String::new(),
    };
    let fetch_refspec = format!("+{refspec}:{}", head.ref_name);
    git_network_output(
        repo_root,
        [
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "origin",
            fetch_refspec.as_str(),
        ],
        PR_FETCH_TIMEOUT,
    )
    .map_err(pr_fetch_err(number, remote))?;
    head.oid = git_stdout(repo_root, ["rev-parse", head.ref_name.as_str()])?;
    Ok(head)
}

/// The `git ls-remote --heads` listing of `origin`, or why it could not be read. Callers read it
/// after the PR fetch, so a branch that moved in between reads as external, the side that asks.
fn origin_branch_tips(repo_root: &Path) -> std::result::Result<String, String> {
    match git_network_output(
        repo_root,
        ["ls-remote", "--heads", "origin"],
        PR_FETCH_TIMEOUT,
    ) {
        Ok(output) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Err(WorktreeErr::Git { stderr, .. }) => Err(stderr),
        Err(err) => Err(err.to_string()),
    }
}

/// The record a tree holding `commit` carries: none when `commit` is the tip of a branch in
/// `branch_tips`, which makes it the user's own code, else the caller's confirmation, or the
/// refusal that asks for one. Tips that could not be read count as external, the side that asks.
fn external_record(
    number: u64,
    commit: &str,
    repository: Option<&str>,
    branch_tips: std::result::Result<String, String>,
    confirmed: Option<ExternalCheckout>,
) -> Result<Option<ExternalCheckout>> {
    let branches_unread = match branch_tips {
        Ok(tips)
            if tips
                .lines()
                .any(|line| line.split('\t').next() == Some(commit)) =>
        {
            return Ok(None);
        }
        Ok(_) => None,
        Err(reason) => Some(reason),
    };
    confirmed
        .ok_or_else(|| WorktreeErr::PrExternal {
            head: ExternalPrHead {
                number,
                commit: commit.to_owned(),
                repository: repository.map(str::to_owned),
                branches_unread,
            },
        })
        .map(Some)
}

fn add_pr_worktree(
    repo_root: &Path,
    fresh: FreshWorktree,
    branch: String,
    pr_head: &str,
    pr_number: u64,
    external: Option<ExternalCheckout>,
    hooks: &WorktreeHooks,
) -> Result<CreatedWorktree> {
    add_worktree(
        repo_root,
        fresh.name,
        fresh.path,
        branch,
        MarkerProvenance {
            external,
            ..pr_marker_provenance(repo_root, pr_head, pr_number)
        },
        Checkout::NewBranch(pr_head),
        hooks,
    )
}

fn pr_marker_provenance(repo_root: &Path, pr_head: &str, pr_number: u64) -> MarkerProvenance {
    let trunk = resolve_trunk(repo_root);
    let base_branch = trunk.as_ref().map(|trunk| trunk.short_ref().to_owned());
    let base_ref_name = trunk
        .as_ref()
        .map(|trunk| trunk.full_ref.as_str())
        .unwrap_or(super::ORIGIN_HEAD_REF);
    let base_ref =
        resolve_base_commit(repo_root, base_ref_name).unwrap_or_else(|_| pr_head.to_owned());
    MarkerProvenance {
        base_branch,
        base_ref,
        from_pr: Some(pr_number),
        external: None,
        pr_head: Some(pr_head.to_owned()),
    }
}

fn resolve_pr_head_with_cli(
    repo_root: &Path,
    number: u64,
    cli: forge::ForgeCli,
    remote: &forge::RemoteRepo,
) -> Result<forge::PrHead> {
    let parsed = (|| {
        let args = cli.pr_head_args(number, remote)?;
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let raw = pr_command_stdout(repo_root, cli.program(), &args)?;
        cli.decode_pr_head(&raw)
    })();
    parsed.map_err(|reason| WorktreeErr::PrHeadUnresolved { number, reason })
}

fn pr_command_stdout(
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> std::result::Result<String, String> {
    let mut command = crate::child_process::command(program);
    command.current_dir(cwd).args(args).env("LC_ALL", "C");
    let output = crate::proc::run_bounded_output(&mut command, PR_HEAD_COMMAND_TIMEOUT)
        .map_err(|err| format!("could not run {program}: {err}"))?;
    if output.timed_out {
        return Err(format!("{program} timed out"));
    }
    if !output.status.success() {
        return Err(format!(
            "{program} exited with {} (install it and log in)",
            output.status
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn validate_pr_branch(repo_root: &Path, number: u64, branch: &str) -> Result<()> {
    git_run(repo_root, ["check-ref-format", "--branch", branch]).map_err(|_| {
        WorktreeErr::PrHeadUnresolved {
            number,
            reason: format!("forge reported invalid branch name `{branch}`"),
        }
    })
}

enum LocalPrBranch {
    New,
    Existing,
}

/// Readies the unheld local `branch` for a new tree: absent, the tree creates it tracking
/// `remote_ref`; at or behind the PR head, it moves forward to the head; with commits the head
/// lacks, it refuses before anything moves.
fn prepare_local_pr_branch(
    repo_root: &Path,
    branch: &str,
    remote_ref: &str,
    remote_head: &str,
) -> Result<LocalPrBranch> {
    let Some(local_head) = local_branch_tip(repo_root, branch) else {
        return Ok(LocalPrBranch::New);
    };
    if local_head != remote_head {
        if !is_ancestor(repo_root, &local_head, remote_head) {
            return Err(WorktreeErr::PrBranchConflict {
                branch: branch.to_owned(),
                detail: "it has commits the PR head lacks; rename or delete it, or check it out yourself"
                    .to_owned(),
            });
        }
        let ref_name = format!("refs/heads/{branch}");
        git_run(
            repo_root,
            [
                "update-ref",
                ref_name.as_str(),
                remote_head,
                local_head.as_str(),
            ],
        )?;
    }
    git_run(
        repo_root,
        ["branch", "--set-upstream-to", remote_ref, branch],
    )?;
    Ok(LocalPrBranch::Existing)
}

fn local_branch_tip(repo_root: &Path, branch: &str) -> Option<String> {
    let ref_name = format!("refs/heads/{branch}^{{commit}}");
    git_stdout(
        repo_root,
        ["rev-parse", "--verify", "--quiet", ref_name.as_str()],
    )
    .ok()
}

fn branch_worktree(repo_root: &Path, branch: &str) -> Result<Option<(PathBuf, bool)>> {
    let rows = list_worktrees(repo_root)?;
    Ok(rows
        .into_iter()
        .enumerate()
        .find(|(_, row)| row.branch.as_deref() == Some(branch))
        .map(|(index, row)| (row.path, index == 0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::read_marker_for_worktree;

    #[test]
    fn adopted_local_tip_survives_failed_creation_hook() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_run(&repo, ["init"]).unwrap();
        git_run(&repo, ["config", "user.email", "rimz@example.test"]).unwrap();
        git_run(&repo, ["config", "user.name", "Test"]).unwrap();
        git_run(&repo, ["commit", "--allow-empty", "-m", "local work"]).unwrap();
        git_run(&repo, ["branch", "feature"]).unwrap();
        let head = git_stdout(&repo, ["rev-parse", "feature"]).unwrap();
        let path = dir.path().join("feature");
        let result = add_worktree(
            &repo,
            "feature".into(),
            path.clone(),
            "feature".into(),
            pr_marker_provenance(&repo, &head, 1),
            Checkout::Existing,
            &WorktreeHooks {
                created: Some("exit 1".into()),
                ..WorktreeHooks::default()
            },
        );
        assert!(matches!(result, Err(WorktreeErr::CreatedHook { .. })));
        assert!(!path.exists());
        assert_eq!(local_branch_tip(&repo, "feature"), Some(head));
    }

    /// A head on no branch of `origin` refuses until the caller confirms it, and the tree records
    /// the confirmation; once the head is a branch tip there, the checkout needs none.
    #[test]
    fn external_pr_head_needs_a_confirmation_and_the_tree_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let origin = dir.path().join("origin.git");
        std::fs::create_dir(&repo).unwrap();
        git_run(&repo, ["init", "-b", "main"]).unwrap();
        git_run(&repo, ["config", "user.email", "rimz@example.test"]).unwrap();
        git_run(&repo, ["config", "user.name", "Test"]).unwrap();
        git_run(&repo, ["commit", "--allow-empty", "-m", "base"]).unwrap();
        git_run(&repo, ["init", "--bare", origin.to_str().unwrap()]).unwrap();
        git_run(&repo, ["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
        git_run(&repo, ["push", "origin", "main"]).unwrap();
        git_run(&repo, ["commit", "--allow-empty", "-m", "outside work"]).unwrap();
        let head = git_stdout(&repo, ["rev-parse", "HEAD"]).unwrap();
        git_run(&repo, ["push", "origin", "HEAD:refs/pull/1/head"]).unwrap();
        git_run(&repo, ["reset", "--hard", "HEAD~1"]).unwrap();
        let config = WorktreeConfig::default();
        let checkout = |number, name, external| {
            let pr = forge::parse(number).unwrap();
            create_from_pr(&repo, &config, &pr, Some(name), None, external)
        };

        let refused =
            checkout("1", "pr-1", None).expect_err("an external head needs a confirmation");
        assert_eq!(
            refused.to_string(),
            format!(
                "PR #1 is external: its head {} is on no branch of origin, so its code is not \
                 verified",
                &head[..7]
            )
        );
        assert!(!dir.path().join("repo-worktrees/pr-1").exists());
        assert_eq!(local_branch_tip(&repo, "pr-1"), None);
        assert_eq!(
            git_stdout(&repo, ["for-each-ref", "refs/rimz/"]).unwrap(),
            ""
        );

        let confirmed = ExternalCheckout {
            confirmed_by: super::super::ConfirmedBy::Flag,
            agent: Some("young-cable".to_owned()),
        };
        let created = checkout("1", "pr-1", Some(confirmed.clone())).expect("confirmed checkout");
        assert_eq!(created.marker.external, Some(confirmed.clone()));
        let path = created.marker.worktree_path;
        assert_eq!(git_stdout(&path, ["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(
            read_marker_for_worktree(&path).unwrap().unwrap().external,
            Some(confirmed.clone()),
            "the record is durable on the marker"
        );

        for refspec in ["refs/heads/feature", "refs/pull/2/head"] {
            git_run(&repo, ["push", "origin", &format!("{head}:{refspec}")]).unwrap();
        }
        let own = checkout("2", "own", Some(confirmed)).expect("own checkout");
        assert_eq!(
            own.marker.external, None,
            "a branch tip on origin is the user's own"
        );
    }

    /// Branches of `origin` that could not be read leave the head unchecked: it counts as external,
    /// and the warning says why it was not checked.
    #[test]
    fn unreadable_origin_branches_count_as_external() {
        let unread = || Err("fatal: could not read from remote repository".to_owned());
        let refused = external_record(3, "1234567890ab", Some("alice/fork"), unread(), None)
            .expect_err("an unchecked head needs a confirmation");
        assert_eq!(
            refused.to_string(),
            "PR #3 is external: origin's branches could not be read (fatal: could not read from \
             remote repository), so its head 1234567 from alice/fork was not checked and its code \
             is not verified"
        );
        let confirmed = ExternalCheckout {
            confirmed_by: super::super::ConfirmedBy::Prompt,
            agent: None,
        };
        assert_eq!(
            external_record(3, "1234567890ab", None, unread(), Some(confirmed.clone()))
                .expect("a confirmed unchecked head"),
            Some(confirmed)
        );
    }

    #[test]
    fn pr_worktree_marker_records_pr_number() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        git_run(&repo, ["init"]).expect("git init");
        git_run(&repo, ["config", "user.email", "rimz@example.test"]).expect("git email");
        git_run(&repo, ["config", "user.name", "RimZ Test"]).expect("git name");
        git_run(&repo, ["commit", "--allow-empty", "-m", "base"]).expect("initial commit");
        let head = git_stdout(&repo, ["rev-parse", "HEAD"]).expect("head");
        let path = dir.path().join("review-69");

        add_pr_worktree(
            &repo,
            FreshWorktree {
                name: "review-69".to_owned(),
                path: path.clone(),
                branch: None,
            },
            "review-69".to_owned(),
            &head,
            69,
            None,
            &WorktreeHooks::default(),
        )
        .expect("PR worktree");

        let marker = read_marker_for_worktree(&path)
            .expect("read marker")
            .expect("marker");
        assert_eq!(marker.version, 4);
        assert_eq!(marker.from_pr, Some(69));
        assert_eq!(marker.pr_head.as_deref(), Some(head.as_str()));
        let contains = |marker: &WorktreeMarker| crate::worktree::head_is_published(&path, marker);
        assert!(
            contains(&marker),
            "a tree at its PR head has nothing of its own"
        );
        let before_the_record = WorktreeMarker {
            pr_head: None,
            ..marker.clone()
        };
        assert!(
            !contains(&before_the_record),
            "a marker without the head reads as work"
        );
        std::fs::write(path.join("on-top.txt"), "local\n").expect("write");
        git_run(&path, ["add", "on-top.txt"]).expect("add");
        git_run(&path, ["commit", "-m", "on top"]).expect("commit on top");
        assert!(!contains(&marker), "a commit on top is the tree's own");
    }

    #[test]
    fn same_repo_checkout_prefers_branch_holder_over_taken_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        git_run(&repo, ["init", "-b", "main"]).expect("git init");
        git_run(&repo, ["config", "user.email", "rimz@example.test"]).expect("git email");
        git_run(&repo, ["config", "user.name", "RimZ Test"]).expect("git name");
        git_run(&repo, ["commit", "--allow-empty", "-m", "base"]).expect("initial commit");

        let config = WorktreeConfig {
            dir: dir.path().join("worktrees").display().to_string(),
            ..WorktreeConfig::default()
        };
        let holder = crate::worktree::create(
            &repo,
            &config,
            Some("holder"),
            None,
            Some("feature"),
            false,
            crate::worktree::LaunchBase::Configured,
        )
        .expect("managed holder");
        let unmanaged = dir.path().join("unmanaged-holder");
        git_run(
            &repo,
            [
                "worktree",
                "add",
                "-b",
                "unmanaged-feat",
                unmanaged.to_str().expect("utf8 path"),
                "main",
            ],
        )
        .expect("unmanaged holder");

        let hooks = WorktreeHooks::default();
        let context = PrContext {
            hooks: &hooks,
            number: 1,
            remote: "https://github.com/org/repo.git".to_owned(),
            remote_repo: forge::RemoteRepo::parse("https://github.com/org/repo.git"),
            refspec: "refs/pull/1/head".to_owned(),
        };
        let taken = || {
            Err(WorktreeErr::Exists {
                name: "pr-1".to_owned(),
                path: dir.path().join("worktrees/pr-1"),
            })
        };

        let reused = same_repo_checkout(&repo, taken(), &context, "feature".to_owned())
            .expect("managed holder must win over taken pr-N name");
        assert!(reused.reused);
        assert_eq!(reused.marker, holder.marker);

        let conflict = same_repo_checkout(&repo, taken(), &context, "unmanaged-feat".to_owned())
            .expect_err("unmanaged holder must report branch conflict before taken pr-N name");
        assert!(
            matches!(
                conflict,
                WorktreeErr::PrBranchConflict { ref branch, .. } if branch == "unmanaged-feat"
            ),
            "expected PrBranchConflict, got {conflict:?}"
        );
    }
}
