//! Provider agent files: a fresh launch's composed system prompt, launch reminder, tools, and
//! MCP servers written into a file the provider selects by name. The adapter renders the file
//! ([`LaunchCapability::agent_file`](super::capabilities::LaunchCapability::agent_file)); this
//! module publishes it and prunes the old ones beside it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A file older than this is pruned when a launch publishes beside it. A startup retry
/// replays argv without publishing, and a provider can reread the file after `/clear`.
const PRUNE_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Prefix bytes passed to [`SiblingMigrator::skip_prefix`] before reading the full sibling.
const MIGRATE_PREFIX_LEN: usize = 512;

/// What an adapter renders an agent file from.
pub struct AgentFileInput<'a> {
    pub profile: Option<&'a str>,
    pub prompt: &'a str,
    pub reminder: &'a str,
    /// The definition's tools as canonical base names; `None` when it lists none.
    pub tools: Option<&'a [String]>,
    pub native_subagents: bool,
    /// Whether the provider keeps its own question tool: false on a launched subagent or a
    /// team seat beside the leader, true on every other launch.
    pub native_ask: bool,
    /// The launch env, where the launched provider resolves its home.
    pub env: &'a BTreeMap<String, String>,
    /// RimZ's MCP server when the launch hands it over, and the `mcps` list over the user's
    /// own servers, which a provider whose agent file names its servers applies there.
    pub mcp: super::capabilities::McpLaunch<'a>,
}

/// In-place transform applied to a surviving `rimz-*.md` regular file beside a published
/// agent file.
#[derive(Clone, Copy, Debug)]
pub(super) struct SiblingMigrator {
    /// Fast check over the first [`MIGRATE_PREFIX_LEN`] bytes; returns `true` when the file
    /// needs no migration without reading its remainder.
    pub skip_prefix: fn(&[u8]) -> bool,
    /// Full-file transform; returns `Some(rewritten)` only when the file changes.
    pub rewrite: fn(&[u8]) -> Option<Vec<u8>>,
}

/// A planned agent file: where it goes, the name the provider selects it by, and its bytes.
#[derive(Clone, Debug)]
pub struct AgentFile {
    pub path: PathBuf,
    pub name: String,
    pub bytes: Vec<u8>,
    /// Each mark of the launch's `mcps` list the file cannot apply.
    pub unapplied: Vec<super::capabilities::UnappliedMark>,
    /// Optional transform applied to surviving `rimz-*.md` regular files beside `path` during
    /// [`publish_agent_file`].
    pub(super) migrate_sibling: Option<SiblingMigrator>,
}

/// Directory-only upkeep (prune stale `rimz-*.md` files and migrate surviving siblings) for a
/// launch or hook install that publishes no new [`AgentFile`].
#[derive(Clone, Debug)]
pub struct AgentFileMaintenance {
    pub(super) dir: PathBuf,
    pub(super) migrate_sibling: Option<SiblingMigrator>,
}

impl AgentFileMaintenance {
    pub fn apply(&self) {
        prune(&self.dir, None, self.migrate_sibling, SystemTime::now());
    }
}

/// Why the provider could not read a planned agent file, and the command that fixes it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{reason}; run `{fix}`")]
pub struct AgentFileRefusal {
    pub reason: String,
    pub fix: String,
}

/// Write the file (a fresh mtime even when its bytes are unchanged), remove `rimz-*.md`
/// regular files beside it older than seven days, and apply `file.migrate_sibling` to each
/// surviving `rimz-*.md` regular sibling.
pub fn publish_agent_file(file: &AgentFile) -> crate::disk::atomic::Result<()> {
    // A planned agent file always has a parent: it is joined under the provider's dir.
    let dir = file.path.parent().expect("agent file has a parent dir");
    std::fs::create_dir_all(dir).map_err(|source| crate::disk::atomic::AtomicErr::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    super::provider_file::write_bytes(&file.path, &file.bytes)?;
    prune(
        dir,
        Some(&file.path),
        file.migrate_sibling,
        SystemTime::now(),
    );
    Ok(())
}

fn prune(
    dir: &Path,
    current: Option<&Path>,
    migrate_sibling: Option<SiblingMigrator>,
    now: SystemTime,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let current_name = current.and_then(Path::file_name);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("rimz-") || !name_str.ends_with(".md") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().ok();
        let stale = modified
            .is_some_and(|modified| now.duration_since(modified).unwrap_or_default() > PRUNE_AGE);
        if stale {
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::debug!(%error, path = %entry.path().display(), "agent file prune skipped");
            }
            continue;
        }
        if let Some(migrate) = migrate_sibling
            && current_name != Some(name.as_os_str())
        {
            migrate_file(&entry.path(), modified, migrate);
        }
    }
}

fn migrate_file(path: &Path, modified: Option<SystemTime>, migrate: SiblingMigrator) {
    use std::io::Read as _;

    let mut reader = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "agent file migration open skipped");
            return;
        }
    };
    let mut bytes = Vec::with_capacity(MIGRATE_PREFIX_LEN);
    if let Err(error) = reader
        .by_ref()
        .take(MIGRATE_PREFIX_LEN as u64)
        .read_to_end(&mut bytes)
    {
        tracing::debug!(%error, path = %path.display(), "agent file migration read skipped");
        return;
    }
    if (migrate.skip_prefix)(&bytes) {
        return;
    }
    if let Err(error) = reader.read_to_end(&mut bytes) {
        tracing::debug!(%error, path = %path.display(), "agent file migration read skipped");
        return;
    }
    drop(reader);
    let Some(rewritten) = (migrate.rewrite)(&bytes) else {
        return;
    };
    if let Err(error) = super::provider_file::write_cache_bytes(path, &rewritten) {
        tracing::debug!(%error, path = %path.display(), "agent file migration write skipped");
        return;
    }
    if let Some(modified) = modified
        && let Err(error) = std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(modified))
    {
        tracing::debug!(%error, path = %path.display(), "agent file migration mtime restore skipped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aged(path: &Path, age: Duration) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    #[test]
    fn publish_writes_through_a_linked_dir_and_prunes_only_old_rimz_files() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir_all(real.join("agents")).unwrap();
        let plugin = root.path().join("plugin");
        std::os::unix::fs::symlink(&real, &plugin).unwrap();
        let old = real.join("agents/rimz-old-000000000000.md");
        let young = real.join("agents/rimz-young-000000000000.md");
        let foreign = real.join("agents/mine.md");
        let old_dir = real.join("agents/rimz-dir.md");
        for path in [&old, &young, &foreign] {
            std::fs::write(path, "x").unwrap();
        }
        std::fs::create_dir(&old_dir).unwrap();
        let week = Duration::from_secs(8 * 24 * 60 * 60);
        aged(&old, week);
        aged(&young, Duration::from_secs(6 * 24 * 60 * 60));
        aged(&foreign, week);
        let file = AgentFile {
            path: plugin.join("agents/rimz-new-111111111111.md"),
            name: "rimz-new-111111111111".to_owned(),
            bytes: b"---\nname: rimz-new-111111111111\n---\nBody.\n".to_vec(),
            unapplied: Vec::new(),
            migrate_sibling: None,
        };
        publish_agent_file(&file).unwrap();
        let written = real.join("agents/rimz-new-111111111111.md");
        assert_eq!(std::fs::read(&written).unwrap(), file.bytes);
        assert!(!old.exists());
        assert!(young.exists() && foreign.exists() && old_dir.is_dir());
        aged(&written, Duration::from_secs(60));
        publish_agent_file(&file).unwrap();
        assert_eq!(std::fs::read(&written).unwrap(), file.bytes);
        let mtime = std::fs::metadata(&written).unwrap().modified().unwrap();
        assert!(SystemTime::now().duration_since(mtime).unwrap() < Duration::from_secs(30));
    }

    #[test]
    fn publish_creates_the_agents_dir() {
        let root = tempfile::tempdir().unwrap();
        let file = AgentFile {
            path: root.path().join("plugin/agents/rimz-a-000000000000.md"),
            name: "rimz-a-000000000000".to_owned(),
            bytes: b"x".to_vec(),
            unapplied: Vec::new(),
            migrate_sibling: None,
        };
        publish_agent_file(&file).unwrap();
        assert_eq!(std::fs::read(&file.path).unwrap(), b"x");
    }

    #[test]
    fn publish_migrates_young_siblings_preserving_mtime() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static REWRITE_CALLS: AtomicUsize = AtomicUsize::new(0);
        fn test_skip_prefix(prefix: &[u8]) -> bool {
            let head = prefix
                .windows(b"\n---\n".len())
                .position(|window| window == b"\n---\n")
                .map_or(prefix, |end| &prefix[..end]);
            head.windows(b"\nmigrated: true".len())
                .any(|window| window == b"\nmigrated: true")
        }
        fn test_rewrite(bytes: &[u8]) -> Option<Vec<u8>> {
            REWRITE_CALLS.fetch_add(1, Ordering::Relaxed);
            let text = std::str::from_utf8(bytes).ok()?;
            let (head, tail) = text.split_once("\n---\n")?;
            if head.lines().any(|line| line == "migrated: true") {
                panic!("skip_prefix should bypass already-migrated frontmatter: {text}");
            }
            let updated = head.replacen("legacy: true", "legacy: true\nmigrated: true", 1);
            (updated != head).then(|| format!("{updated}\n---\n{tail}").into_bytes())
        }
        const TEST_MIGRATOR: SiblingMigrator = SiblingMigrator {
            skip_prefix: test_skip_prefix,
            rewrite: test_rewrite,
        };

        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir_all(real.join("agents")).unwrap();
        let plugin = root.path().join("plugin");
        std::os::unix::fs::symlink(&real, &plugin).unwrap();

        let young = real.join("agents/rimz-young-000000000000.md");
        let body_mentions_marker = real.join("agents/rimz-body-000000000000.md");
        let already_migrated = real.join("agents/rimz-done-000000000000.md");
        let old = real.join("agents/rimz-old-000000000000.md");
        let foreign = real.join("agents/mine.md");
        let dir_entry = real.join("agents/rimz-dir.md");
        let symlink_target = root.path().join("outside.md");
        let symlink_entry = real.join("agents/rimz-link-000000000000.md");

        let legacy = "---\nname: rimz-young-000000000000\nlegacy: true\n---\nBody.\n";
        let legacy_with_body_marker =
            "---\nname: rimz-body-000000000000\nlegacy: true\n---\nExample:\nmigrated: true\n";
        let migrated_text =
            "---\nname: rimz-done-000000000000\nlegacy: true\nmigrated: true\n---\nBody.\n";
        let foreign_text = "---\nname: mine\nlegacy: true\n---\nMine.\n";

        std::fs::write(&young, legacy).unwrap();
        std::fs::set_permissions(&young, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&body_mentions_marker, legacy_with_body_marker).unwrap();
        std::fs::write(&already_migrated, migrated_text).unwrap();
        std::fs::write(&old, legacy).unwrap();
        std::fs::write(&foreign, foreign_text).unwrap();
        std::fs::create_dir(&dir_entry).unwrap();
        std::fs::write(&symlink_target, legacy).unwrap();
        std::os::unix::fs::symlink(&symlink_target, &symlink_entry).unwrap();

        let six_days = Duration::from_secs(6 * 24 * 60 * 60);
        let eight_days = Duration::from_secs(8 * 24 * 60 * 60);
        aged(&young, six_days);
        aged(&body_mentions_marker, six_days);
        aged(&already_migrated, six_days);
        aged(&old, eight_days);
        aged(&foreign, six_days);

        let young_before_mtime = std::fs::metadata(&young).unwrap().modified().unwrap();
        let migrated_before_mtime = std::fs::metadata(&already_migrated)
            .unwrap()
            .modified()
            .unwrap();

        // Keep the current published file unmigrated to prove `&file.path` is skipped.
        let file = AgentFile {
            path: plugin.join("agents/rimz-current-111111111111.md"),
            name: "rimz-current-111111111111".to_owned(),
            bytes: b"---\nname: rimz-current-111111111111\nlegacy: true\n---\nCurrent.\n".to_vec(),
            unapplied: Vec::new(),
            migrate_sibling: Some(TEST_MIGRATOR),
        };
        REWRITE_CALLS.store(0, Ordering::Relaxed);
        publish_agent_file(&file).unwrap();

        assert_eq!(
            std::fs::read_to_string(&young).unwrap(),
            "---\nname: rimz-young-000000000000\nlegacy: true\nmigrated: true\n---\nBody.\n"
        );
        assert_eq!(
            std::fs::metadata(&young).unwrap().permissions().mode() & 0o777,
            0o600,
            "migration must keep the file's own mode"
        );
        let young_after_mtime = std::fs::metadata(&young).unwrap().modified().unwrap();
        let mtime_drift = young_after_mtime
            .duration_since(young_before_mtime)
            .or_else(|_| young_before_mtime.duration_since(young_after_mtime))
            .unwrap();
        assert!(
            mtime_drift < Duration::from_secs(2),
            "expected preserved ~6d mtime, drift={mtime_drift:?}"
        );
        let young_age = SystemTime::now().duration_since(young_after_mtime).unwrap();
        assert!(
            young_age > Duration::from_secs(5 * 24 * 60 * 60),
            "migrated file must keep its original age, got {young_age:?}"
        );

        assert_eq!(
            std::fs::read_to_string(&body_mentions_marker).unwrap(),
            "---\nname: rimz-body-000000000000\nlegacy: true\nmigrated: true\n---\nExample:\nmigrated: true\n"
        );
        assert_eq!(
            std::fs::read_to_string(&already_migrated).unwrap(),
            migrated_text
        );
        assert_eq!(
            std::fs::metadata(&already_migrated)
                .unwrap()
                .modified()
                .unwrap(),
            migrated_before_mtime
        );
        assert!(!old.exists(), "files older than 7 days are still pruned");
        assert_eq!(std::fs::read_to_string(&foreign).unwrap(), foreign_text);
        assert!(dir_entry.is_dir());
        assert!(
            std::fs::symlink_metadata(&symlink_entry)
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&symlink_target).unwrap(), legacy);
        assert_eq!(
            std::fs::read(real.join("agents/rimz-current-111111111111.md")).unwrap(),
            file.bytes
        );
        assert_eq!(
            REWRITE_CALLS.load(Ordering::Relaxed),
            2,
            "rewrite should run only on the two unmigrated young siblings"
        );
    }

    #[test]
    fn maintenance_migrates_many_siblings_with_zero_fsyncs() {
        fn skip_prefix(prefix: &[u8]) -> bool {
            prefix
                .windows(b"\nhidden: true".len())
                .any(|window| window == b"\nhidden: true")
        }
        fn rewrite(bytes: &[u8]) -> Option<Vec<u8>> {
            let text = std::str::from_utf8(bytes).ok()?;
            let updated = text.replacen("mainAgent: true", "mainAgent: true\nhidden: true", 1);
            (updated != text).then(|| updated.into_bytes())
        }
        const MIGRATOR: SiblingMigrator = SiblingMigrator {
            skip_prefix,
            rewrite,
        };

        let root = tempfile::tempdir().unwrap();
        let agents_dir = root.path().join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let four_days = Duration::from_secs(4 * 24 * 60 * 60);
        let eight_days = Duration::from_secs(8 * 24 * 60 * 60);
        let mut young_files = Vec::new();
        for index in 0..25 {
            let path = agents_dir.join(format!("rimz-seat-{index:012x}.md"));
            std::fs::write(
                &path,
                format!("---\nname: rimz-seat-{index:012x}\nmainAgent: true\n---\nPrompt.\n"),
            )
            .unwrap();
            aged(&path, four_days);
            let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
            young_files.push((path, mtime));
        }
        let stale = agents_dir.join("rimz-stale-000000000000.md");
        std::fs::write(
            &stale,
            "---\nname: rimz-stale-000000000000\nmainAgent: true\n---\nOld.\n",
        )
        .unwrap();
        aged(&stale, eight_days);

        let maintenance = AgentFileMaintenance {
            dir: agents_dir,
            migrate_sibling: Some(MIGRATOR),
        };
        let before = crate::disk::atomic::testkit::fsync_count();
        maintenance.apply();
        let syncs = crate::disk::atomic::testkit::fsync_count() - before;
        assert_eq!(syncs, 0, "sibling migration must skip fsync");
        assert!(!stale.exists(), "files older than 7 days are pruned");
        for (path, before_mtime) in young_files {
            let content = std::fs::read_to_string(&path).unwrap();
            assert!(content.contains("\nhidden: true\n"), "{content}");
            let after_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
            let drift = after_mtime
                .duration_since(before_mtime)
                .or_else(|_| before_mtime.duration_since(after_mtime))
                .unwrap();
            assert!(drift < Duration::from_secs(2), "drift={drift:?}");
        }
    }
}
