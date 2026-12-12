use super::*;

pub(super) const RECORD_FILE: &str = "installed.json";
pub(super) const RECORD_LOCK: &str = "installed.lock";
pub(super) const MANIFEST_FILE: &str = "rimz-packs.toml";
pub(super) const CHECKOUTS_DIR: &str = ".checkouts";
const LOCK_EXTENSION: &str = "lock";

pub(super) fn checkout_lock(checkout: &Path) -> PathBuf {
    checkout.with_extension(LOCK_EXTENSION)
}

pub(super) fn ensure_symlink(target: &Path, entry: &Path) -> Result<()> {
    if !fs::read_link(entry).is_ok_and(|current| current == target) {
        atomic::symlink_atomically(target, entry)?;
    }
    Ok(())
}

pub(super) fn checkout(root: &Path, source: &InstalledSource) -> Result<PathBuf> {
    let target = checkout_target(root, source)?;
    let root = crate::utils::env::absolute_path(root).map_err(|error| io_err(root, error))?;
    Ok(normalize_path_lexical(&root).join(target))
}

pub(super) fn checkout_target(root: &Path, source: &InstalledSource) -> Result<PathBuf> {
    let commit = source
        .commit
        .as_deref()
        .filter(|commit| is_commit(commit))
        .ok_or_else(|| {
            problem(
                &root.join(RECORD_FILE),
                format!("Git source {} needs a full 40-hex commit", source.source),
            )
        })?;
    Ok(Path::new(CHECKOUTS_DIR).join(format!("{}-{commit}", source.entry)))
}

pub(super) fn maintain(root: &Path, record: &Record) -> Result<()> {
    maintain_except(root, record, None)
}

pub(super) fn maintain_except(root: &Path, record: &Record, skip: Option<usize>) -> Result<()> {
    let mut keep = BTreeSet::new();
    for entry in fs::read_dir(root).map_err(|error| io_err(root, error))? {
        let entry = entry.map_err(|error| io_err(root, error))?;
        if let Ok(target) = fs::read_link(entry.path()) {
            let target = crate::utils::env::absolute_path(root.join(target))
                .map_err(|error| io_err(root, error))?;
            keep.insert(normalize_path_lexical(&target));
        }
    }
    for (index, source) in record.sources.iter().enumerate() {
        if source.linked {
            continue;
        }
        if skip == Some(index) {
            if let Ok(path) = checkout(root, source) {
                keep.insert(path);
            }
            continue;
        }
        keep.insert(checkout(root, source)?);
        let target = checkout_target(root, source)?;
        let entry = root.join(&source.entry);
        ensure_symlink(&target, &entry)?;
    }
    let checkouts = root.join(CHECKOUTS_DIR);
    let entries = match fs::read_dir(&checkouts) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_err(&checkouts, error)),
    };
    let mut candidates = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_err(&checkouts, error))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| io_err(&path, error))?;
        if kind.is_dir() {
            candidates.insert(path);
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == LOCK_EXTENSION)
        {
            candidates.insert(path.with_extension(""));
        }
    }
    let mut collected = false;
    for path in candidates {
        let absolute =
            crate::utils::env::absolute_path(&path).map_err(|error| io_err(&path, error))?;
        if keep.contains(&normalize_path_lexical(&absolute)) {
            continue;
        }
        let lock = checkout_lock(&path);
        let Some(_hold) = WorkspaceLock::try_acquire(&lock)? else {
            continue;
        };
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_err(&path, error)),
        }
        fs::remove_file(&lock).map_err(|error| io_err(&lock, error))?;
        collected = true;
    }
    if collected {
        atomic::sync_dir(&checkouts)?;
    }
    Ok(())
}
