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
) -> Result<()> {
    let dir = at.join("root");
    let (from, origin_dir, directory) = match origin {
        Origin::Script(text) => (Some(Source::Text(text.clone())), None, false),
        Origin::Name(name) => {
            let found = room
                .installed(name)
                .ok_or_else(|| anyhow!("no installed workflow is named `{name}`"))?;
            crate::packs::refuse_embedded_trees(&found, Some(name)).map_err(anyhow::Error::msg)?;
            (Some(Source::Dir(found.clone())), Some(found), true)
        }
        Origin::Path(path) => {
            let path = checkout.join(path);
            if path.is_dir() {
                crate::packs::refuse_embedded_trees(&path, None).map_err(anyhow::Error::msg)?;
                (Some(Source::Dir(path.clone())), Some(path), true)
            } else if path.is_file() {
                let parent = path.parent().map(Path::to_path_buf);
                (Some(Source::File(path)), parent, false)
            } else {
                return Err(anyhow!(
                    "{} is no workflow file or directory",
                    path.display()
                ));
            }
        }
    };
    let outcome = Sealed {
        name: "workflow.js".to_owned(),
        origin_dir,
        directory,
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

/// What a script is read from.
enum Source {
    /// A workflow directory, which holds a `workflow.js`.
    Dir(PathBuf),
    File(PathBuf),
    Text(String),
}

/// Where the `workflow` call `calling` leads, read as a run reads it: its own text, the
/// directory an `installed` name leads to, or a path against `calling_dir`, the directory of the
/// script that makes the call. Refused, in the sentence the call fails with, when it leads to no
/// script.
fn callee(
    calling: &Calling<'_>,
    calling_dir: Option<&Path>,
    installed: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<Source, String> {
    let path = match calling.target {
        WorkflowTarget::Script(text) => return Ok(Source::Text(text.to_owned())),
        WorkflowTarget::Name(name) => {
            installed(name).ok_or_else(|| format!("no installed workflow is named `{name}`"))?
        }
        WorkflowTarget::Path(raw) => match calling_dir {
            _ if Path::new(raw).is_absolute() => PathBuf::from(raw),
            Some(base) => base.join(raw),
            None => {
                return Err(format!(
                    "`{raw}` is a relative path, and the script that calls it has no directory to read it against"
                ));
            }
        },
    };
    if path.is_dir() {
        if crate::disk::paths::workflow_spec_file(&path).is_file() {
            crate::packs::require_script(&path)?;
        }
        Ok(Source::Dir(path))
    } else if path.is_file() {
        Ok(Source::File(path))
    } else {
        Err(format!(
            "{} is no workflow file or directory",
            path.display()
        ))
    }
}

/// The script the `workflow` call `calling` names, read in place where a run reads the copy it
/// seals, and the directory the calls that script makes read their paths against: the reader of
/// a replay that starts no run.
pub(crate) fn read_called(
    calling: &Calling<'_>,
    calling_dir: Option<&Path>,
    installed: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<(Called, Option<PathBuf>), String> {
    let installed_name = match calling.target {
        WorkflowTarget::Name(name) => Some(name),
        WorkflowTarget::Path(_) | WorkflowTarget::Script(_) => None,
    };
    let (script, dir, origin) = match callee(calling, calling_dir, installed)? {
        Source::Text(text) => {
            let called = Called {
                name: "workflow.js".into(),
                text,
                dir: None,
            };
            return Ok((called, None));
        }
        Source::Dir(dir) => {
            crate::packs::refuse_embedded_trees(&dir, installed_name)?;
            (dir.join("workflow.js"), Some(dir.clone()), Some(dir))
        }
        Source::File(path) => {
            let origin = path.parent().map(Path::to_path_buf);
            (path, None, origin)
        }
    };
    let text = std::fs::read_to_string(&script)
        .map_err(|error| format!("reading {}: {error}", script.display()))?;
    let called = Called {
        name: "workflow.js".into(),
        text,
        dir,
    };
    Ok((called, origin))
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
    let calling_dir = match calling.parent {
        Some(parent) => store::sealed(&at.join(parent.to_string()))?,
        None => store::sealed(&at.join("root"))?,
    }
    .and_then(|sealed| sealed.origin_dir);
    let (outcome, from) = match callee(calling, calling_dir.as_deref(), &|name| {
        room.installed(name)
    }) {
        Ok(Source::Text(text)) => (
            Sealed {
                name: "workflow.js".to_owned(),
                origin_dir: None,
                directory: false,
                refusal: None,
            },
            Some(Source::Text(text)),
        ),
        Ok(Source::Dir(path)) => {
            let installed_name = match calling.target {
                WorkflowTarget::Name(name) => Some(name),
                WorkflowTarget::Path(_) | WorkflowTarget::Script(_) => None,
            };
            match crate::packs::refuse_embedded_trees(&path, installed_name) {
                Ok(()) => (
                    Sealed {
                        name: "workflow.js".to_owned(),
                        origin_dir: Some(path.clone()),
                        directory: true,
                        refusal: None,
                    },
                    Some(Source::Dir(path)),
                ),
                Err(refusal) => (refused(refusal), None),
            }
        }
        Ok(Source::File(path)) => (
            Sealed {
                name: "workflow.js".to_owned(),
                origin_dir: path.parent().map(Path::to_path_buf),
                directory: false,
                refusal: None,
            },
            Some(Source::File(path)),
        ),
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
