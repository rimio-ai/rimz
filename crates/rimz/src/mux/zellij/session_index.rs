//! Read-only access to Zellij 0.46's SQLite session index.
//!
//! Since Zellij 0.46.0 a session's IPC socket and `session_info` cache folder
//! are named by a random 12-character hex session ID rather than the display
//! name, with the name ↔ ID mapping stored in SQLite under Zellij's platform
//! cache directory. Every read here is best-effort and read-only: a missing,
//! unreadable, corrupt, or pre-ID index yields "no mapping" (pre-0.46
//! behaviour where the ID is the session name).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::socket::{child_env_path, env_path};
use crate::mux::command::CommandSpec;

/// Length in bytes of a generated Zellij 0.46+ session ID (6 random bytes as
/// lowercase hex), matching `zellij_utils::consts::SESSION_ID_LENGTH`.
pub(super) const SESSION_ID_LENGTH: usize = 12;

pub(super) const CONTRACT_DIR: &str = "contract_version_1";
const SESSION_INDEX_FILE_NAME: &str = "session_index.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);

/// Index file name inside `<zellij_cache_dir>/contract_version_1/`, matching
/// upstream `zellij-utils/src/session_index.rs::index_file_name`.
fn index_file_name(sock_dir_override: Option<&Path>) -> String {
    let Some(sock_dir) = sock_dir_override else {
        return SESSION_INDEX_FILE_NAME.to_owned();
    };
    let digest = Sha256::digest(sock_dir.as_os_str().as_encoded_bytes());
    let hash = hex::encode(&digest[..6]);
    format!("session_index-{hash}.sqlite")
}

/// Zellij's cache directory matching
/// `directories::ProjectDirs::from("org", "Zellij Contributors", "Zellij").cache_dir()`.
fn zellij_cache_dir_for(
    xdg_cache_home: Option<&Path>,
    home: Option<&Path>,
    is_macos: bool,
) -> Option<PathBuf> {
    if is_macos {
        return home.map(|home| home.join("Library/Caches/org.Zellij-Contributors.Zellij"));
    }
    xdg_cache_home
        .filter(|path| path.is_absolute())
        .map(|path| path.join("zellij"))
        .or_else(|| home.map(|home| home.join(".cache").join("zellij")))
}

/// Zellij's cache directory for the child environment `spec` spawns.
pub(super) fn zellij_cache_dir_for_spec(spec: &CommandSpec) -> Option<PathBuf> {
    zellij_cache_dir_for_spec_with(spec, &env_path)
}

fn zellij_cache_dir_for_spec_with(
    spec: &CommandSpec,
    process_env: &dyn Fn(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let xdg_cache_home = child_env_path(spec, "XDG_CACHE_HOME", process_env);
    let home = child_env_path(spec, "HOME", process_env);
    zellij_cache_dir_for(
        xdg_cache_home.as_deref(),
        home.as_deref(),
        cfg!(target_os = "macos"),
    )
}

/// Path of the SQLite session index that the Zellij child `spec` spawns opens.
#[cfg(test)]
pub(super) fn index_path_for_spec(spec: &CommandSpec) -> Option<PathBuf> {
    index_path_for_spec_with(spec, &env_path)
}

fn index_path_for_spec_with(
    spec: &CommandSpec,
    process_env: &dyn Fn(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let cache_dir = zellij_cache_dir_for_spec_with(spec, process_env)?;
    let sock_dir_override =
        child_env_path(spec, "ZELLIJ_SOCKET_DIR", process_env).map(|base| base.join(CONTRACT_DIR));
    let file_name = index_file_name(sock_dir_override.as_deref());
    Some(cache_dir.join(CONTRACT_DIR).join(file_name))
}

fn open_readonly(path: &Path) -> Option<Connection> {
    // Open read-only without `immutable=1` so SQLite merges committed frames
    // from Zellij's active WAL file. Never creates a missing database.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(BUSY_TIMEOUT);
    Some(conn)
}

/// Reject malformed index rows before any path join under `contract_version_1`
/// or `session_info`: only a single normal path component is accepted.
fn is_single_normal_component(id: &str) -> bool {
    if id.is_empty() || id.chars().any(std::path::is_separator) || id.contains('\0') {
        return false;
    }
    let mut components = Path::new(id).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(part)), None) if part == OsStr::new(id)
    )
}

fn session_id_in(index_path: &Path, name: &str) -> Option<String> {
    let conn = open_readonly(index_path)?;
    conn.query_row(
        "SELECT COALESCE(id, name) FROM sessions WHERE name = ?1",
        params![name],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .filter(|id| is_single_normal_component(id))
}

fn names_by_id_in(index_path: &Path) -> HashMap<String, String> {
    let Some(conn) = open_readonly(index_path) else {
        return HashMap::new();
    };
    let Ok(mut stmt) = conn.prepare("SELECT COALESCE(id, name), name FROM sessions") else {
        return HashMap::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return HashMap::new();
    };
    rows.filter_map(std::result::Result::ok)
        .filter(|(id, name)| is_single_normal_component(id) && !name.is_empty())
        .collect()
}

pub(super) fn session_id_for_spec(spec: &CommandSpec, name: &str) -> Option<String> {
    session_id_for_spec_with(spec, name, &env_path)
}

pub(super) fn session_id_for_spec_with(
    spec: &CommandSpec,
    name: &str,
    process_env: &dyn Fn(&str) -> Option<PathBuf>,
) -> Option<String> {
    let index_path = index_path_for_spec_with(spec, process_env)?;
    session_id_in(&index_path, name)
}

pub(super) fn names_by_id_for_spec(spec: &CommandSpec) -> HashMap<String, String> {
    index_path_for_spec_with(spec, &env_path)
        .map(|path| names_by_id_in(&path))
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) fn seed_for_test(index_path: &Path, entries: &[(&str, Option<&str>)]) {
    if let Some(parent) = index_path.parent() {
        std::fs::create_dir_all(parent).expect("create session index parent dir");
    }
    let conn = Connection::open(index_path).expect("open test session index");
    let _: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .expect("enable WAL");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            name TEXT PRIMARY KEY,
            folder TEXT,
            repo TEXT,
            worktree TEXT,
            branch TEXT,
            facts TEXT NOT NULL DEFAULT '{}',
            created_at INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL,
            id TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS sessions_id ON sessions(id);",
    )
    .expect("create sessions schema");
    for (name, id) in entries {
        conn.execute(
            "INSERT OR REPLACE INTO sessions (name, created_at, last_used_at, id)
             VALUES (?1, 1, 1, ?2)",
            params![name, id],
        )
        .expect("insert test session row");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_file_name_uses_default_when_unset_and_hashes_sock_dir_when_overridden() {
        let bench_dir = Path::new("/tmp/bench/s-1/contract_version_1");
        let other_bench_dir = Path::new("/tmp/bench/s-2/contract_version_1");

        assert_eq!(index_file_name(None), "session_index.sqlite");
        // Verified against `printf '/tmp/bench/s-1/contract_version_1' | sha256sum`
        // and upstream `zellij-utils/src/session_index.rs::index_file_name`.
        assert_eq!(
            index_file_name(Some(bench_dir)),
            "session_index-0d08f72bf7e0.sqlite"
        );
        assert_ne!(
            index_file_name(Some(bench_dir)),
            index_file_name(Some(other_bench_dir))
        );
    }

    #[test]
    fn zellij_cache_dir_matches_platform_project_dirs() {
        assert_eq!(
            zellij_cache_dir_for(
                Some(Path::new("/xdg-cache")),
                Some(Path::new("/home/u")),
                false
            ),
            Some(PathBuf::from("/xdg-cache/zellij")),
            "Linux uses absolute XDG_CACHE_HOME/zellij"
        );
        assert_eq!(
            zellij_cache_dir_for(
                Some(Path::new("relative")),
                Some(Path::new("/home/u")),
                false
            ),
            Some(PathBuf::from("/home/u/.cache/zellij")),
            "Linux ignores relative XDG_CACHE_HOME like directories::ProjectDirs"
        );
        assert_eq!(
            zellij_cache_dir_for(None, Some(Path::new("/home/u")), false),
            Some(PathBuf::from("/home/u/.cache/zellij"))
        );
        assert_eq!(zellij_cache_dir_for(None, None, false), None);

        assert_eq!(
            zellij_cache_dir_for(
                Some(Path::new("/xdg-cache")),
                Some(Path::new("/Users/u")),
                true
            ),
            Some(PathBuf::from(
                "/Users/u/Library/Caches/org.Zellij-Contributors.Zellij"
            )),
            "macOS uses Library/Caches/org.Zellij-Contributors.Zellij and ignores XDG_CACHE_HOME"
        );
        assert_eq!(
            zellij_cache_dir_for(Some(Path::new("/xdg-cache")), None, true),
            None
        );
    }

    #[test]
    fn reader_maps_session_names_and_ids_including_null_ids_and_wal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session_index.sqlite");
        seed_for_test(
            &path,
            &[("probe-room", Some("ee17a3f16811")), ("legacy-room", None)],
        );

        // Keep an open WAL writer that commits a third row without checkpointing,
        // ensuring our read-only reader sees committed WAL frames.
        let writer = Connection::open(&path).expect("open writer");
        writer
            .execute(
                "INSERT INTO sessions (name, created_at, last_used_at, id)
                 VALUES ('wal-room', 1, 1, '112233445566')",
                [],
            )
            .expect("insert WAL row");

        assert_eq!(
            session_id_in(&path, "probe-room").as_deref(),
            Some("ee17a3f16811")
        );
        assert_eq!(
            session_id_in(&path, "legacy-room").as_deref(),
            Some("legacy-room"),
            "NULL id falls back to name via COALESCE(id, name)"
        );
        assert_eq!(
            session_id_in(&path, "wal-room").as_deref(),
            Some("112233445566")
        );
        assert_eq!(session_id_in(&path, "absent"), None);

        let all = names_by_id_in(&path);
        assert_eq!(
            all.get("ee17a3f16811").map(String::as_str),
            Some("probe-room")
        );
        assert_eq!(
            all.get("legacy-room").map(String::as_str),
            Some("legacy-room")
        );
        assert_eq!(
            all.get("112233445566").map(String::as_str),
            Some("wal-room")
        );
        assert_eq!(all.get("unknown"), None);

        drop(writer);
    }

    #[test]
    fn reader_rejects_ids_that_are_not_a_single_normal_path_component() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session_index.sqlite");
        seed_for_test(
            &path,
            &[
                ("valid-hex", Some("ee17a3f16811")),
                ("valid-legacy", None),
                ("empty", Some("")),
                ("dot", Some(".")),
                ("parent", Some("..")),
                ("absolute", Some("/tmp/escape")),
                ("traversal", Some("../escape")),
                ("nested", Some("a/b")),
                ("trailing-slash", Some("abc/")),
                ("trailing-dot", Some("abc/.")),
                ("nul", Some("abc\0def")),
                ("../bad-null-name", None),
            ],
        );

        let cases = [
            ("valid-hex", Some("ee17a3f16811")),
            ("valid-legacy", Some("valid-legacy")),
            ("empty", None),
            ("dot", None),
            ("parent", None),
            ("absolute", None),
            ("traversal", None),
            ("nested", None),
            ("trailing-slash", None),
            ("trailing-dot", None),
            ("nul", None),
            ("../bad-null-name", None),
        ];
        let actual: Vec<(&str, Option<String>)> = cases
            .iter()
            .map(|(name, _)| (*name, session_id_in(&path, name)))
            .collect();
        let expected: Vec<(&str, Option<String>)> = cases
            .iter()
            .map(|(name, want)| (*name, want.map(str::to_owned)))
            .collect();
        assert_eq!(actual, expected);

        let all = names_by_id_in(&path);
        assert_eq!(
            all.get("ee17a3f16811").map(String::as_str),
            Some("valid-hex")
        );
        assert_eq!(
            all.get("valid-legacy").map(String::as_str),
            Some("valid-legacy")
        );
        for bad in [
            "..",
            ".",
            "/tmp/escape",
            "../escape",
            "a/b",
            "abc/",
            "abc/.",
        ] {
            assert_eq!(all.get(bad), None, "malformed id {bad:?} must be ignored");
        }
    }

    #[test]
    fn missing_corrupt_or_pre_id_index_returns_no_mapping() {
        let dir = tempfile::tempdir().expect("tempdir");

        let missing = dir.path().join("missing.sqlite");
        assert_eq!(session_id_in(&missing, "room"), None);
        assert!(names_by_id_in(&missing).is_empty());
        assert!(
            !missing.exists(),
            "read-only open must never create a missing index file"
        );

        let corrupt = dir.path().join("corrupt.sqlite");
        std::fs::write(&corrupt, b"not a sqlite database").expect("write corrupt");
        assert_eq!(session_id_in(&corrupt, "room"), None);
        assert!(names_by_id_in(&corrupt).is_empty());

        let empty_db = dir.path().join("empty.sqlite");
        Connection::open(&empty_db).expect("create empty db");
        assert_eq!(session_id_in(&empty_db, "room"), None);
        assert!(names_by_id_in(&empty_db).is_empty());

        let pre_id = dir.path().join("pre-id.sqlite");
        let conn = Connection::open(&pre_id).expect("create pre-id db");
        conn.execute_batch(
            "CREATE TABLE sessions (name TEXT PRIMARY KEY, created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL);
             INSERT INTO sessions VALUES ('room', 1, 1);",
        )
        .expect("seed pre-id schema");
        drop(conn);
        assert_eq!(session_id_in(&pre_id, "room"), None);
        assert!(names_by_id_in(&pre_id).is_empty());
    }

    #[test]
    fn index_path_for_spec_follows_child_env_overrides() {
        let base = CommandSpec::new("zellij")
            .env("HOME", "/home/u")
            .env("XDG_CACHE_HOME", "/xdg-cache")
            .env_remove("ZELLIJ_SOCKET_DIR");
        let expected_cache = if cfg!(target_os = "macos") {
            PathBuf::from("/home/u/Library/Caches/org.Zellij-Contributors.Zellij")
        } else {
            PathBuf::from("/xdg-cache/zellij")
        };

        assert_eq!(
            index_path_for_spec(&base),
            Some(expected_cache.join("contract_version_1/session_index.sqlite"))
        );

        let overridden = base.clone().env("ZELLIJ_SOCKET_DIR", "/tmp/bench/s-1");
        assert_eq!(
            index_path_for_spec(&overridden),
            Some(expected_cache.join("contract_version_1/session_index-0d08f72bf7e0.sqlite"))
        );
    }
}
