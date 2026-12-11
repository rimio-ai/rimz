//! In-process git ref reads for diff-stats ancestry probes and the trunk lane.
//!
//! This module reads only ref files and `packed-refs`. Any shape that would
//! need git's full revision parser returns `None` and the caller falls back to
//! the existing `git` subprocess chain. A reftable repository keeps its refs in
//! binary tables this module does not decode: [`trunk`] names the stack instead,
//! and [`resolve_reftable_trunk`] resolves the same trunk rule through
//! `git for-each-ref` and `git symbolic-ref`.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GitRefs {
    pub(super) common_dir: PathBuf,
    pub(super) head_sha: String,
    pub(super) head_branch: Option<String>,
    pub(super) trunk_name: String,
    pub(super) trunk_sha: String,
    pub(super) merge_in_progress: bool,
}

pub(super) fn resolve(worktree: &Path) -> Option<GitRefs> {
    let git_dir = crate::worktree::git_admin_dir_from_checkout_metadata(worktree)
        .ok()
        .flatten()?;
    let common_dir = common_dir(&git_dir)?;
    let head = read_head(&git_dir, &common_dir)?;
    let head_branch = match head.branch {
        Some(branch) => Some(branch),
        None => crate::worktree::rebase_branch(&git_dir).ok()?,
    };
    let (trunk_name, trunk_sha) = trunk_ref(&git_dir, &common_dir)?;
    let canonical_common_dir = common_dir
        .canonicalize()
        .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(&common_dir));
    Some(GitRefs {
        common_dir: canonical_common_dir,
        head_sha: head.sha,
        head_branch,
        trunk_name,
        trunk_sha,
        merge_in_progress: merge_in_progress(&git_dir),
    })
}

/// The trunk as the ref store answers it, read without HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TrunkRefs {
    /// Loose refs and `packed-refs` are git's own storage, so a miss is a real
    /// miss (no trunk ref, or a lock held mid `pack-refs`).
    Files(Option<(String, String)>),
    /// The reftable stack's `tables.list` contents, which every ref update
    /// rewrites and a no-op update leaves byte-identical.
    Reftable { stack: String },
}

/// Resolve the trunk ladder of [`resolve`] without reading HEAD, so an unborn
/// or unparseable HEAD still yields the trunk; `None` when `worktree` has no
/// git admin directory.
pub(super) fn trunk(worktree: &Path) -> Option<TrunkRefs> {
    let git_dir = crate::worktree::git_admin_dir_from_checkout_metadata(worktree)
        .ok()
        .flatten()?;
    let common_dir = common_dir(&git_dir)?;
    if let Ok(stack) = std::fs::read_to_string(common_dir.join("reftable/tables.list")) {
        return Some(TrunkRefs::Reftable { stack });
    }
    Some(TrunkRefs::Files(trunk_ref(&git_dir, &common_dir)))
}

const TRUNK_REF_PATTERNS: &[&str] = &[
    crate::worktree::ORIGIN_HEAD_REF,
    "refs/heads/main",
    "refs/remotes/origin/main",
    "refs/heads/master",
    "refs/remotes/origin/master",
];

pub(super) fn resolve_reftable_trunk(repo: &Path) -> Option<Option<(String, String)>> {
    let mut args = vec![
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)",
    ];
    args.extend_from_slice(TRUNK_REF_PATTERNS);
    let output = super::git_output(repo, &args).filter(|output| output.status.success())?;
    let mut symref_failed = false;
    let mut extra_failed = false;
    let resolved = trunk_from_for_each_ref_with(
        &output.stdout,
        || {
            let Some(symref) = super::git_output(
                repo,
                &["symbolic-ref", "-q", crate::worktree::ORIGIN_HEAD_REF],
            ) else {
                symref_failed = true;
                return None;
            };
            if symref.status.success() {
                String::from_utf8_lossy(&symref.stdout)
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
            } else if symref.status.code() == Some(1) {
                None
            } else {
                symref_failed = true;
                None
            }
        },
        |reference| {
            if extra_failed {
                return None;
            }
            let Some(extra) = super::git_output(
                repo,
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)",
                    reference,
                ],
            )
            .filter(|output| output.status.success()) else {
                extra_failed = true;
                return None;
            };
            let text = String::from_utf8_lossy(&extra.stdout);
            text.lines().find_map(|line| {
                let (name, sha) = line.split_once('\0')?;
                (name == reference && is_hex_oid(sha)).then(|| sha.to_owned())
            })
        },
    );
    (!symref_failed && !extra_failed).then_some(resolved)
}

/// Run the trunk ladder over `git for-each-ref
/// --format=%(refname)%00%(objectname)%00%(symref)` output, matching each
/// refname exactly since a literal pattern also matches the refs below it.
fn trunk_from_for_each_ref_with(
    stdout: &[u8],
    mut lookup_dangling_origin_head: impl FnMut() -> Option<String>,
    mut lookup_extra: impl FnMut(&str) -> Option<String>,
) -> Option<(String, String)> {
    let text = String::from_utf8_lossy(stdout);
    let rows: Vec<[&str; 3]> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let row = [fields.next()?, fields.next()?, fields.next()?];
            fields.next().is_none().then_some(row)
        })
        .collect();
    let row = |reference: &str| rows.iter().find(|row| row[0] == reference);
    let origin_head = row(crate::worktree::ORIGIN_HEAD_REF);
    let dangling_origin_target = if origin_head.is_none() {
        lookup_dangling_origin_head()
    } else {
        None
    };
    let origin_target = origin_head
        .map(|row| row[2])
        .filter(|target| !target.is_empty())
        .or(dangling_origin_target.as_deref());
    let origin_oid = origin_head.map(|row| row[1]).filter(|sha| is_hex_oid(sha));
    let (resolved, sha) = crate::worktree::resolve_trunk_with(origin_target, |reference| {
        if let Some(found) = row(reference)
            && is_hex_oid(found[1])
        {
            return Some(found[1].to_owned());
        }
        if origin_target == Some(reference) {
            return origin_oid.map(str::to_owned);
        }
        if !TRUNK_REF_PATTERNS.contains(&reference) {
            return lookup_extra(reference);
        }
        None
    })?;
    Some((resolved.short_ref().to_owned(), sha))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadRef {
    sha: String,
    branch: Option<String>,
}

pub(super) fn common_dir(git_dir: &Path) -> Option<PathBuf> {
    let path = git_dir.join("commondir");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Some(git_dir.to_path_buf());
    };
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let common = Path::new(raw);
    Some(if common.is_absolute() {
        common.to_path_buf()
    } else {
        git_dir.join(common)
    })
}

pub(super) fn head_branch(git_dir: &Path, common_dir: &Path) -> Option<Option<String>> {
    read_head(git_dir, common_dir).map(|head| head.branch)
}

pub(super) fn head_sha(git_dir: &Path, common_dir: &Path) -> Option<String> {
    read_head(git_dir, common_dir).map(|head| head.sha)
}

fn read_head(git_dir: &Path, common_dir: &Path) -> Option<HeadRef> {
    let raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let raw = raw.trim();
    if let Some(reference) = raw.strip_prefix("ref:").map(str::trim) {
        let sha = read_ref(git_dir, common_dir, reference)?;
        return Some(HeadRef {
            sha,
            branch: reference.strip_prefix("refs/heads/").map(ToOwned::to_owned),
        });
    }
    is_hex_oid(raw).then(|| HeadRef {
        sha: raw.to_owned(),
        branch: None,
    })
}

fn trunk_ref(git_dir: &Path, common_dir: &Path) -> Option<(String, String)> {
    let origin_head_target = read_ref_text(common_dir.join(crate::worktree::ORIGIN_HEAD_REF))
        .and_then(|raw| {
            raw.strip_prefix("ref:")
                .map(|target| target.trim().to_owned())
        });
    let (resolved, sha) =
        crate::worktree::resolve_trunk_with(origin_head_target.as_deref(), |reference| {
            read_ref(git_dir, common_dir, reference)
        })?;
    Some((resolved.short_ref().to_owned(), sha))
}

fn read_ref(git_dir: &Path, common_dir: &Path, reference: &str) -> Option<String> {
    if !reference.starts_with("refs/") || reference.contains("..") {
        return None;
    }
    let path = if reference.starts_with("refs/bisect/") {
        git_dir.join(reference)
    } else {
        common_dir.join(reference)
    };
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let raw = raw.trim();
            is_hex_oid(raw).then(|| raw.to_owned())
        }
        Err(_) => read_packed_ref(common_dir, reference),
    }
}

fn read_ref_text(path: PathBuf) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn read_packed_ref(common_dir: &Path, reference: &str) -> Option<String> {
    let text = std::fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let sha = parts.next()?;
        let name = parts.next()?;
        if parts.next().is_none() && name == reference && is_hex_oid(sha) {
            return Some(sha.to_owned());
        }
    }
    None
}

fn merge_in_progress(git_dir: &Path) -> bool {
    [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .into_iter()
    .any(|name| git_dir.join(name).exists())
}

fn is_hex_oid(raw: &str) -> bool {
    matches!(raw.len(), 40 | 64) && raw.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const MAIN: &str = "2222222222222222222222222222222222222222";
    const PACKED: &str = "3333333333333333333333333333333333333333";

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn resolves_loose_head_and_trunk_refs() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".git/HEAD"), "ref: refs/heads/feature\n");
        write(&dir.path().join(".git/refs/heads/feature"), HEAD);
        write(&dir.path().join(".git/refs/heads/main"), MAIN);

        let refs = resolve(dir.path()).unwrap();

        assert_eq!(refs.head_sha, HEAD);
        assert_eq!(refs.head_branch.as_deref(), Some("feature"));
        assert_eq!(refs.trunk_name, "main");
        assert_eq!(refs.trunk_sha, MAIN);
        assert!(!refs.merge_in_progress);
    }

    #[test]
    fn resolves_packed_and_detached_refs() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".git/HEAD"), HEAD);
        write(
            &dir.path().join(".git/packed-refs"),
            &format!("# pack\n{PACKED} refs/heads/main\n^{}\n", "4".repeat(40)),
        );

        let refs = resolve(dir.path()).unwrap();

        assert_eq!(refs.head_branch, None);
        assert_eq!(refs.trunk_sha, PACKED);
    }

    #[test]
    fn resolves_linked_worktree_gitdir_and_commondir() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo/.git");
        let worktree = dir.path().join("repo/wt");
        let linked = repo.join("worktrees/wt");
        std::fs::create_dir_all(&worktree).unwrap();
        write(&worktree.join(".git"), "gitdir: ../.git/worktrees/wt\n");
        write(&linked.join("commondir"), "../..\n");
        write(&linked.join("HEAD"), "ref: refs/heads/feature\n");
        write(&repo.join("refs/heads/feature"), HEAD);
        write(&repo.join("refs/heads/main"), MAIN);
        write(&linked.join("MERGE_HEAD"), HEAD);

        let refs = resolve(&worktree).unwrap();

        assert_eq!(refs.head_branch.as_deref(), Some("feature"));
        assert_eq!(refs.trunk_sha, MAIN);
        assert!(refs.merge_in_progress);
    }

    #[test]
    fn for_each_ref_output_runs_the_trunk_ladder_by_exact_refname() {
        let row = |name: &str, sha: &str, symref: &str| format!("{name}\0{sha}\0{symref}\n");
        let below = row("refs/heads/main/old", HEAD, "");
        let origin = row(
            "refs/remotes/origin/HEAD",
            PACKED,
            "refs/remotes/origin/trunk",
        );
        let stdout = format!("{below}{origin}");
        assert_eq!(
            trunk_from_for_each_ref_with(stdout.as_bytes(), || None, |_| None),
            Some(("origin/trunk".into(), PACKED.into()))
        );
        let with_main = format!("{stdout}{}", row("refs/heads/main", MAIN, ""));
        assert_eq!(
            trunk_from_for_each_ref_with(with_main.as_bytes(), || None, |_| None),
            Some(("origin/trunk".into(), PACKED.into()))
        );
        let with_local_trunk = format!("{with_main}{}", row("refs/heads/trunk", HEAD, ""));
        assert_eq!(
            trunk_from_for_each_ref_with(with_local_trunk.as_bytes(), || None, |_| None),
            Some(("trunk".into(), HEAD.into()))
        );
        let fallback = format!("{below}{}", row("refs/remotes/origin/master", PACKED, ""));
        assert_eq!(
            trunk_from_for_each_ref_with(fallback.as_bytes(), || None, |_| None),
            Some(("origin/master".into(), PACKED.into()))
        );
        let main_only = row("refs/heads/main", MAIN, "");
        assert_eq!(
            trunk_from_for_each_ref_with(
                main_only.as_bytes(),
                || Some("refs/remotes/origin/develop".into()),
                |reference| (reference == "refs/heads/develop").then(|| HEAD.into()),
            ),
            Some(("develop".into(), HEAD.into()))
        );
        assert_eq!(
            trunk_from_for_each_ref_with(
                main_only.as_bytes(),
                || Some("refs/remotes/origin/gone".into()),
                |_| None,
            ),
            Some(("main".into(), MAIN.into()))
        );
        assert_eq!(
            TRUNK_REF_PATTERNS,
            [
                "refs/remotes/origin/HEAD",
                "refs/heads/main",
                "refs/remotes/origin/main",
                "refs/heads/master",
                "refs/remotes/origin/master",
            ]
        );
    }

    #[test]
    fn resolves_branch_from_rebase_state_when_head_is_detached() {
        let merge = tempfile::tempdir().unwrap();
        write(&merge.path().join(".git/HEAD"), HEAD);
        write(&merge.path().join(".git/refs/heads/main"), MAIN);
        write(
            &merge.path().join(".git/rebase-merge/head-name"),
            "refs/heads/feat/rebase-pr\n",
        );
        let refs = resolve(merge.path()).unwrap();
        assert_eq!(refs.head_branch.as_deref(), Some("feat/rebase-pr"));
        assert!(refs.merge_in_progress);

        // An unreadable head-name (EISDIR) makes `resolve` fail over instead of
        // silently reporting no branch.
        let unreadable = tempfile::tempdir().unwrap();
        write(&unreadable.path().join(".git/HEAD"), HEAD);
        write(&unreadable.path().join(".git/refs/heads/main"), MAIN);
        std::fs::create_dir_all(unreadable.path().join(".git/rebase-merge/head-name")).unwrap();
        assert!(resolve(unreadable.path()).is_none());
    }

    #[test]
    fn returns_none_for_unborn_or_unparseable_refs() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".git/HEAD"), "ref: refs/heads/feature\n");
        write(&dir.path().join(".git/refs/heads/main"), MAIN);
        assert!(resolve(dir.path()).is_none());

        write(
            &dir.path().join(".git/refs/heads/feature"),
            "ref: refs/heads/other\n",
        );
        assert!(resolve(dir.path()).is_none());

        write(
            &dir.path().join(".git/packed-refs"),
            &format!("{PACKED} refs/heads/feature\n"),
        );
        assert!(
            resolve(dir.path()).is_none(),
            "a loose symbolic ref shadows its stale packed entry"
        );
    }

    #[test]
    fn resolve_follows_origin_head_before_main_and_master_by_exact_ref() {
        let mut results = Vec::new();
        let dev_local = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let dev_remote = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        {
            let dir = tempfile::tempdir().unwrap();
            write(&dir.path().join(".git/HEAD"), "ref: refs/heads/feature\n");
            write(&dir.path().join(".git/refs/heads/feature"), HEAD);
            write(&dir.path().join(".git/refs/heads/main"), MAIN);
            write(&dir.path().join(".git/refs/heads/develop"), dev_local);
            write(
                &dir.path().join(".git/refs/remotes/origin/develop"),
                dev_remote,
            );
            write(
                &dir.path().join(".git/refs/remotes/origin/HEAD"),
                "ref: refs/remotes/origin/develop\n",
            );
            results.push((
                "origin_head_develop_with_local_develop_and_main",
                resolve(dir.path()).map(|r| (r.trunk_name, r.trunk_sha)),
            ));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            write(&dir.path().join(".git/HEAD"), "ref: refs/heads/feature\n");
            write(&dir.path().join(".git/refs/heads/feature"), HEAD);
            write(&dir.path().join(".git/refs/heads/main"), MAIN);
            write(
                &dir.path().join(".git/refs/remotes/origin/develop"),
                dev_remote,
            );
            write(
                &dir.path().join(".git/refs/remotes/origin/HEAD"),
                "ref: refs/remotes/origin/develop\n",
            );
            results.push((
                "origin_head_develop_remote_only_with_local_main",
                resolve(dir.path()).map(|r| (r.trunk_name, r.trunk_sha)),
            ));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            write(&dir.path().join(".git/HEAD"), "ref: refs/heads/feature\n");
            write(&dir.path().join(".git/refs/heads/feature"), HEAD);
            write(&dir.path().join(".git/refs/tags/main"), MAIN);
            write(&dir.path().join(".git/refs/remotes/origin/master"), PACKED);
            write(
                &dir.path().join(".git/refs/remotes/origin/HEAD"),
                "ref: refs/remotes/origin/gone\n",
            );
            results.push((
                "dangling_origin_head_and_tag_main_fall_through_to_origin_master",
                resolve(dir.path()).map(|r| (r.trunk_name, r.trunk_sha)),
            ));
        }

        let expected = vec![
            (
                "origin_head_develop_with_local_develop_and_main",
                Some(("develop".to_owned(), dev_local.to_owned())),
            ),
            (
                "origin_head_develop_remote_only_with_local_main",
                Some(("origin/develop".to_owned(), dev_remote.to_owned())),
            ),
            (
                "dangling_origin_head_and_tag_main_fall_through_to_origin_master",
                Some(("origin/master".to_owned(), PACKED.to_owned())),
            ),
        ];
        assert_eq!(results, expected);
    }
}
