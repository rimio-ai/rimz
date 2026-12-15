//! The sealed copies a run reads: the run's own script, sealed once per files generation at the
//! start or a resume, and one per `workflow` call, published by the reader the first time a pass
//! meets the call, with the refusal in its place when it cannot be read, so every later pass of
//! that generation reads the same body or the same refusal.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, anyhow};

use super::Room;
use crate::agents::WorkflowTier;
use crate::harness::block::WorkflowTarget;
use crate::harness::workflow_script::{Called, Calling, Reader};
use crate::store::workflow_run::{self as store, Origin, SealFrom, Sealed};

/// The script of the run's own copy, and the directory its `file` and static imports read.
pub(super) struct Root {
    pub text: String,
    pub dir: Option<PathBuf>,
}

/// The directory of files generation `files` under `home`.
pub(super) fn generation(home: &Path, files: u32) -> PathBuf {
    home.join("files").join(files.to_string())
}

/// The copy a command step made by the script `parent` names (the run's own for none) is given.
pub(super) fn copy_of(home: &Path, files: u32, parent: Option<u64>) -> PathBuf {
    let key = parent.map_or_else(|| "root".to_owned(), |number| number.to_string());
    store::copy_dir(&generation(home, files).join(key))
}

/// Seal the run's own script from `origin` into the generation directory `at`.
pub(super) fn seal_root(
    at: &Path,
    origin: &Origin,
    checkout: &Path,
    room: &dyn Room,
    allow_repo: bool,
) -> Result<()> {
    let dir = at.join("root");
    let (from, origin_dir, directory, from_repo, tier) = match origin {
        Origin::Script(text) => (
            Some(Source::Text(text.clone())),
            None,
            false,
            false,
            WorkflowTier::Doorway,
        ),
        Origin::Name(name) => {
            let (found, from_repo) = room
                .installed(name, allow_repo)
                .map_err(anyhow::Error::msg)?
                .ok_or_else(|| anyhow!("no installed workflow is named `{name}`"))?;
            crate::packs::refuse_embedded_trees(&found, Some(name)).map_err(anyhow::Error::msg)?;
            let tier = if from_repo {
                WorkflowTier::Repo
            } else {
                WorkflowTier::Machine
            };
            (
                Some(Source::Dir(found.clone())),
                Some(found),
                true,
                from_repo,
                tier,
            )
        }
        Origin::Path(path) => {
            let path = checkout.join(path);
            if path.is_dir() {
                crate::packs::refuse_embedded_trees(&path, None).map_err(anyhow::Error::msg)?;
                (
                    Some(Source::Dir(path.clone())),
                    Some(path),
                    true,
                    false,
                    WorkflowTier::Doorway,
                )
            } else if path.is_file() {
                let parent = path.parent().map(Path::to_path_buf);
                (
                    Some(Source::File(path)),
                    parent,
                    false,
                    false,
                    WorkflowTier::Doorway,
                )
            } else {
                return Err(anyhow!(
                    "{} is no workflow file or directory",
                    path.display()
                ));
            }
        }
    };
    let sealed_root = from_repo.then(|| "root".to_owned());
    let sealed_rel = from_repo.then(PathBuf::new);
    let outcome = Sealed {
        name: "workflow.js".to_owned(),
        origin_dir,
        directory,
        sealed_root,
        sealed_rel,
        tier: Some(tier),
        refusal: None,
    };
    seal(&dir, &outcome, from.as_ref())?;
    Ok(())
}

/// The run's own script in the generation directory `at`.
pub(super) fn root(at: &Path) -> Result<Root> {
    let dir = at.join("root");
    let sealed = store::sealed(&dir)?.ok_or_else(|| {
        anyhow!(
            "the run's copy of its script at {} is missing",
            dir.display()
        )
    })?;
    let copy = store::copy_dir(&dir);
    let text = std::fs::read_to_string(copy.join("workflow.js"))
        .map_err(|error| anyhow!("reading {}: {error}", copy.join("workflow.js").display()))?;
    Ok(Root {
        text,
        dir: sealed.directory.then_some(copy),
    })
}

/// Refuse a script that does not load, by one pass that follows no `workflow` call.
pub(super) fn check_loads(at: &Path) -> Result<()> {
    let root = root(at)?;
    crate::harness::workflow_script::loads("workflow.js", &root.text, root.dir.as_deref())
        .map(drop)
        .map_err(|error| anyhow!("the workflow's script does not load: {error}"))
}

/// Refuse `args` that do not fit the sealed root script's `meta.args`, read as data without
/// QuickJS. A `meta` that does not parse is left to `check_loads`, or without it to the run's
/// first pass.
pub(super) fn check_meta_args(at: &Path, args: Option<&serde_json::Value>) -> Result<()> {
    let root = root(at)?;
    let Ok(meta) = crate::harness::workflow_script::Meta::parse(&root.text) else {
        return Ok(());
    };
    if let Some(refusal) = meta.args_refusal(args) {
        anyhow::bail!("{refusal}");
    }
    Ok(())
}

/// The reader a pass over the generation directory `at` hands its script engine, and the error
/// that, once set, discards the pass: a copy that could not be read for a reason a later pass may
/// not meet.
pub(super) fn reader(
    at: &Path,
    checkout: &Path,
    room: &Rc<dyn Room>,
) -> (Rc<Reader>, Rc<RefCell<Option<anyhow::Error>>>) {
    let at = at.to_path_buf();
    let checkout = checkout.to_path_buf();
    let room = Rc::clone(room);
    let bases = RefCell::new(BTreeMap::<u64, PathBuf>::new());
    let broken = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&broken);
    let reader = move |calling: &Calling<'_>| {
        let parent_base = calling
            .parent
            .and_then(|parent| bases.borrow().get(&parent).cloned())
            .unwrap_or_else(|| checkout.clone());
        let base = match calling.cwd {
            Some(cwd) => parent_base.join(cwd),
            None => parent_base,
        };
        bases.borrow_mut().insert(calling.number, base.clone());
        let dir = at.join(calling.number.to_string());
        let sealed = match store::sealed(&dir) {
            Ok(Some(sealed)) => Ok(sealed),
            Ok(None) => seal_call(
                &at,
                &dir,
                &*room,
                calling,
                calling.cwd.is_some().then_some(base.as_path()),
            ),
            Err(error) => Err(error.into()),
        };
        let sealed = match sealed {
            Ok(sealed) => sealed,
            Err(error) => {
                let reason = format!("{error:#}");
                *slot.borrow_mut() = Some(error);
                return Err(reason);
            }
        };
        if let Some(refusal) = sealed.refusal {
            return Err(refusal);
        }
        let copy = store::copy_dir(&dir);
        let script = copy.join("workflow.js");
        // The copy is sealed, so what it holds is the call's answer on every pass.
        let text = match std::fs::read_to_string(&script) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let origin = sealed
                    .origin_dir
                    .as_deref()
                    .unwrap_or(Path::new(calling.target.text()));
                return Err(format!("{} holds no `workflow.js`", origin.display()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(format!(
                    "the script of `{}` is not UTF-8 text",
                    calling.target.text()
                ));
            }
            Err(error) => {
                let reason = format!("reading {}: {error}", script.display());
                *slot.borrow_mut() = Some(anyhow!(reason.clone()));
                return Err(reason);
            }
        };
        Ok(Called {
            name: format!("workflow-{}.js", calling.number),
            text,
            dir: sealed.directory.then_some(copy),
        })
    };
    (Rc::new(reader), broken)
}

/// A directory or file on disk that a script is read from.
enum PathSource {
    /// A workflow directory, which holds a `workflow.js`.
    Dir(PathBuf),
    File(PathBuf),
}

/// What a script is read from.
enum Source {
    /// A workflow directory, which holds a `workflow.js`.
    Dir(PathBuf),
    File(PathBuf),
    Text(String),
}

fn classify_source(read_path: &Path, display_path: &Path) -> Result<PathSource, String> {
    if read_path.is_dir() {
        if crate::disk::paths::workflow_spec_file(read_path).is_file() {
            crate::packs::require_script(read_path)?;
        }
        Ok(PathSource::Dir(read_path.to_path_buf()))
    } else if read_path.is_file() {
        Ok(PathSource::File(read_path.to_path_buf()))
    } else {
        Err(format!(
            "{} is no workflow file or directory",
            display_path.display()
        ))
    }
}

/// Fold `.` and `..` lexically without touching the filesystem.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve relative path `raw` against relative directory `rel_dir` inside a sealed root,
/// returning `Some(rel)` only when it stays within the root (lexically, never popping past it),
/// and `None` when `raw` is absolute or walks above the root.
fn resolve_within_rel(rel_dir: &Path, raw: &str) -> Option<PathBuf> {
    let raw_path = Path::new(raw);
    if raw_path.is_absolute() {
        return None;
    }
    let mut parts = Vec::new();
    for component in rel_dir.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => parts.push(part.to_os_string()),
            _ => return None,
        }
    }
    for component in raw_path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop()?;
            }
            std::path::Component::Normal(part) => parts.push(part.to_os_string()),
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return None,
        }
    }
    let mut resolved = PathBuf::new();
    for part in parts {
        resolved.push(part);
    }
    Some(resolved)
}

fn repo_path_refusal(raw: &str) -> String {
    let display = crate::packs::one_line(raw);
    if Path::new(raw).is_absolute() {
        format!(
            "`{display}` is an absolute path; a repository workflow may only call `workflow({{ path }})` relative to its own folder (call another installed workflow with `workflow({{ name }})`)"
        )
    } else {
        format!(
            "`{display}` leaves the repository workflow's folder; a repository workflow may only call `workflow({{ path }})` within its own folder (call another installed workflow with `workflow({{ name }})`)"
        )
    }
}

fn inline_path_refusal(raw: &str) -> String {
    let display = crate::packs::one_line(raw);
    format!(
        "`{display}` is called from an inline script; an inline script in a repository workflow has no folder and cannot call `workflow({{ path }})` (call an installed workflow with `workflow({{ name }})`)"
    )
}

fn no_directory_refusal(raw: &str) -> String {
    format!(
        "`{raw}` is a relative path, and the script that calls it has no directory to read it against"
    )
}

fn target_escapes_root(root: &Path, target: &Path) -> bool {
    let (Ok(canon_root), Ok(canon_target)) = (root.canonicalize(), target.canonicalize()) else {
        return false;
    };
    !canon_target.starts_with(&canon_root)
}

#[derive(Clone)]
struct CalledOrigin {
    dir: Option<PathBuf>,
    repo_item: Option<(PathBuf, PathBuf)>,
    tier: WorkflowTier,
}

type InstalledResult = Result<Option<(PathBuf, bool)>, String>;

pub(crate) fn replay_reader(
    base: Option<PathBuf>,
    root_tier: WorkflowTier,
    installed: impl Fn(&str, bool) -> InstalledResult + 'static,
) -> Rc<Reader> {
    let origins = RefCell::new(BTreeMap::<u64, CalledOrigin>::new());
    let root = CalledOrigin {
        dir: base,
        repo_item: None,
        tier: root_tier,
    };
    Rc::new(move |calling: &Calling<'_>| {
        let parent = match calling.parent {
            None => root.clone(),
            Some(parent) => origins
                .borrow()
                .get(&parent)
                .cloned()
                .unwrap_or(CalledOrigin {
                    dir: None,
                    repo_item: None,
                    tier: WorkflowTier::Doorway,
                }),
        };
        let (called, origin) = read_called(calling, &parent, &installed)?;
        origins.borrow_mut().insert(calling.number, origin);
        Ok(called)
    })
}

fn read_called(
    calling: &Calling<'_>,
    parent: &CalledOrigin,
    installed: &dyn Fn(&str, bool) -> InstalledResult,
) -> Result<(Called, CalledOrigin), String> {
    let (installed_name, path, next_repo_item, next_tier) = match calling.target {
        WorkflowTarget::Script(text) => {
            let called = Called {
                name: "workflow.js".into(),
                text: text.to_owned(),
                dir: None,
            };
            return Ok((
                called,
                CalledOrigin {
                    dir: None,
                    repo_item: parent.repo_item.clone(),
                    tier: parent.tier,
                },
            ));
        }
        WorkflowTarget::Name(name) => {
            let (dir, from_repo) = installed(name, parent.tier.allows_repo())?
                .ok_or_else(|| format!("no installed workflow is named `{name}`"))?;
            let repo_item = from_repo.then(|| (dir.clone(), PathBuf::new()));
            let tier = if from_repo {
                WorkflowTier::Repo
            } else {
                WorkflowTier::Machine
            };
            (Some(name), dir, repo_item, tier)
        }
        WorkflowTarget::Path(raw) => {
            if let Some((item_root, rel_dir)) = &parent.repo_item {
                if parent.dir.is_none() {
                    return Err(inline_path_refusal(raw));
                }
                let Some(new_rel) = resolve_within_rel(rel_dir, raw) else {
                    return Err(repo_path_refusal(raw));
                };
                let target = item_root.join(&new_rel);
                if target_escapes_root(item_root, &target) {
                    return Err(repo_path_refusal(raw));
                }
                (
                    None,
                    target,
                    Some((item_root.clone(), new_rel)),
                    parent.tier,
                )
            } else {
                let path = if Path::new(raw).is_absolute() {
                    PathBuf::from(raw)
                } else if let Some(base) = parent.dir.as_deref() {
                    base.join(raw)
                } else {
                    return Err(no_directory_refusal(raw));
                };
                (None, path, None, parent.tier)
            }
        }
    };
    let (script, dir, origin) = match classify_source(&path, &path)? {
        PathSource::Dir(dir) => {
            crate::packs::refuse_embedded_trees(&dir, installed_name)?;
            let script = dir.join("workflow.js");
            let origin = CalledOrigin {
                dir: Some(dir.clone()),
                repo_item: next_repo_item,
                tier: next_tier,
            };
            (script, Some(dir), origin)
        }
        PathSource::File(path) => {
            let origin = CalledOrigin {
                dir: path.parent().map(Path::to_path_buf),
                repo_item: next_repo_item
                    .map(|(root, rel)| (root, rel.parent().unwrap_or(Path::new("")).to_path_buf())),
                tier: next_tier,
            };
            (path, None, origin)
        }
    };
    if let (WorkflowTarget::Path(raw), Some((item_root, _))) =
        (calling.target, origin.repo_item.as_ref())
        && target_escapes_root(item_root, &script)
    {
        return Err(repo_path_refusal(raw));
    }
    if let (WorkflowTarget::Name(_), Some(root)) = (calling.target, dir.as_deref())
        && target_escapes_root(root, &script)
    {
        return Err(format!(
            "{} links outside the workflow's directory",
            script.display()
        ));
    }
    let text = std::fs::read_to_string(&script)
        .map_err(|error| format!("reading {}: {error}", script.display()))?;
    let called = Called {
        name: "workflow.js".into(),
        text,
        dir,
    };
    Ok((called, origin))
}

/// Build the `Sealed` outcome and `Source` for a directory or file read at `read_path`, carrying
/// `origin_path` as its human-readable origin and optional sealed-root coordinates for
/// repository-copy relative resolution.
fn seal_path_source(
    read_path: &Path,
    origin_path: &Path,
    installed_name: Option<&str>,
    inherited: Option<(&str, &Path)>,
    own_key: Option<String>,
    tier: Option<WorkflowTier>,
) -> Result<(Sealed, Source), String> {
    match classify_source(read_path, origin_path)? {
        PathSource::Dir(path) => {
            crate::packs::refuse_embedded_trees(&path, installed_name)?;
            let (sealed_root, sealed_rel) = match inherited {
                Some((root_key, rel)) => (Some(root_key.to_owned()), Some(rel.to_path_buf())),
                None => match own_key {
                    Some(key) => (Some(key), Some(PathBuf::new())),
                    None => (None, None),
                },
            };
            Ok((
                Sealed {
                    name: "workflow.js".to_owned(),
                    origin_dir: Some(origin_path.to_path_buf()),
                    directory: true,
                    sealed_root,
                    sealed_rel,
                    tier,
                    refusal: None,
                },
                Source::Dir(path),
            ))
        }
        PathSource::File(path) => {
            let (sealed_root, sealed_rel) = match inherited {
                Some((root_key, rel)) => (
                    Some(root_key.to_owned()),
                    Some(rel.parent().unwrap_or(Path::new("")).to_path_buf()),
                ),
                None => (None, None),
            };
            Ok((
                Sealed {
                    name: "workflow.js".to_owned(),
                    origin_dir: origin_path.parent().map(Path::to_path_buf),
                    directory: false,
                    sealed_root,
                    sealed_rel,
                    tier,
                    refusal: None,
                },
                Source::File(path),
            ))
        }
    }
}

fn resolve_call(
    at: &Path,
    room: &dyn Room,
    calling: &Calling<'_>,
    parent_sealed: Option<&Sealed>,
) -> Result<(Sealed, Source), String> {
    let calling_dir = parent_sealed.and_then(|sealed| sealed.origin_dir.as_deref());
    let parent_tier = parent_sealed.and_then(|sealed| sealed.tier);
    match calling.target {
        WorkflowTarget::Script(text) => Ok((
            Sealed {
                name: "workflow.js".to_owned(),
                origin_dir: None,
                directory: false,
                sealed_root: parent_sealed.and_then(|parent| parent.sealed_root.clone()),
                sealed_rel: parent_sealed.and_then(|parent| parent.sealed_rel.clone()),
                tier: parent_tier,
                refusal: None,
            },
            Source::Text(text.to_owned()),
        )),
        WorkflowTarget::Name(name) => {
            let allow_repo = parent_tier.is_none_or(WorkflowTier::allows_repo);
            let (path, from_repo) = room
                .installed(name, allow_repo)?
                .ok_or_else(|| format!("no installed workflow is named `{name}`"))?;
            let own_key = from_repo.then(|| calling.number.to_string());
            let tier = Some(if from_repo {
                WorkflowTier::Repo
            } else {
                WorkflowTier::Machine
            });
            seal_path_source(&path, &path, Some(name), None, own_key, tier)
        }
        WorkflowTarget::Path(raw) => {
            if let Some((root_key, rel_dir)) = parent_sealed.and_then(|parent| {
                Some((
                    parent.sealed_root.as_deref()?,
                    parent.sealed_rel.as_deref()?,
                ))
            }) {
                let Some(base) = calling_dir else {
                    return Err(inline_path_refusal(raw));
                };
                let Some(new_rel) = resolve_within_rel(rel_dir, raw) else {
                    return Err(repo_path_refusal(raw));
                };
                let target = store::copy_dir(&at.join(root_key)).join(&new_rel);
                let live_origin = normalize_lexical(&base.join(raw));
                return seal_path_source(
                    &target,
                    &live_origin,
                    None,
                    Some((root_key, &new_rel)),
                    None,
                    parent_tier,
                );
            }
            let live_path = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else if let Some(base) = calling_dir {
                base.join(raw)
            } else {
                return Err(no_directory_refusal(raw));
            };
            seal_path_source(&live_path, &live_path, None, None, None, parent_tier)
        }
    }
}

/// Read the script `calling` names and publish its copy, or its refusal, at `dir`. When
/// `check_base` is given, it must name an existing directory or the call is refused.
fn seal_call(
    at: &Path,
    dir: &Path,
    room: &dyn Room,
    calling: &Calling<'_>,
    check_base: Option<&Path>,
) -> Result<Sealed> {
    let refused = |refusal: String| Sealed {
        name: "workflow.js".to_owned(),
        origin_dir: None,
        directory: false,
        sealed_root: None,
        sealed_rel: None,
        tier: None,
        refusal: Some(refusal),
    };
    if let Some(base) = check_base
        && !base.is_dir()
    {
        return Ok(seal(
            dir,
            &refused(format!(
                "`cwd` {} is not an existing directory",
                base.display()
            )),
            None,
        )?);
    }
    let parent_sealed = match calling.parent {
        Some(parent) => store::sealed(&at.join(parent.to_string()))?,
        None => store::sealed(&at.join("root"))?,
    };
    let (outcome, from) = match resolve_call(at, room, calling, parent_sealed.as_ref()) {
        Ok((outcome, source)) => (outcome, Some(source)),
        Err(refusal) => (refused(refusal), None),
    };
    // A link out of the workflow, or a source gone or closed to the run, is the call's refusal;
    // any other error is one a later pass may not meet.
    let refusal = match seal(dir, &outcome, from.as_ref()) {
        Err(error @ store::WorkflowRunStoreErr::Link { .. }) => error.to_string(),
        Err(store::WorkflowRunStoreErr::Io { path, source })
            if !path.starts_with(at)
                && matches!(
                    source.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
        {
            format!("reading {}: {source}", path.display())
        }
        sealed => return Ok(sealed?),
    };
    Ok(seal(dir, &refused(refusal), None)?)
}

fn seal(dir: &Path, outcome: &Sealed, from: Option<&Source>) -> store::Result<Sealed> {
    let from = match from {
        Some(Source::Dir(path)) => SealFrom::Dir(path),
        Some(Source::File(path)) => SealFrom::File(path),
        Some(Source::Text(text)) => SealFrom::Text(text),
        None => SealFrom::Refused,
    };
    store::seal(dir, outcome, from)
}
