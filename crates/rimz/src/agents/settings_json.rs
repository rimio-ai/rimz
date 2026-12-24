use std::path::Path;

use serde_json::{Map, Value};

use crate::disk::atomic;

use super::{AgentErr, Result, provider_file};

pub(super) fn parse_json_object(
    agent: &'static str,
    path: &Path,
    text: &str,
) -> Result<Map<String, Value>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(source) => {
            if let Some(refusal) = super::jsonc::comment_refusal::<Value>(text.as_bytes()) {
                return Err(AgentErr::Install {
                    agent,
                    reason: format!("{} {}", path.display(), refusal.reason()),
                });
            }
            return Err(AgentErr::InstallParse {
                agent,
                path: path.to_path_buf(),
                source: Box::new(source),
            });
        }
    };
    match value {
        Value::Object(root) => Ok(root),
        other => Err(AgentErr::Install {
            agent,
            reason: format!(
                "expected JSON object at the top level of {}; found {}",
                path.display(),
                json_type_name(&other)
            ),
        }),
    }
}

pub(super) fn read_json_object(agent: &'static str, path: &Path) -> Result<Map<String, Value>> {
    match super::locate::read_optional_file(agent, path)? {
        Some(text) => parse_json_object(agent, path, &text),
        None => Ok(Map::new()),
    }
}

pub(super) fn render_json(agent: &'static str, root: &Map<String, Value>) -> Result<String> {
    let text = serde_json::to_string_pretty(root).map_err(|source| AgentErr::InstallSerialize {
        agent,
        source: Box::new(source),
    })?;
    Ok(format!("{text}\n"))
}

pub(super) fn write_json(
    agent: &'static str,
    path: &Path,
    root: &Map<String, Value>,
) -> Result<()> {
    provider_file::write_bytes(path, render_json(agent, root)?.as_bytes())?;
    Ok(())
}

pub(super) fn read_optional_bytes(agent: &'static str, path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AgentErr::InstallIo {
            agent,
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(super) fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingWrite<'a> {
    path: &'a Path,
    candidate: Option<&'a [u8]>,
}

impl<'a> PendingWrite<'a> {
    pub(super) fn required(path: &'a Path, candidate: &'a str) -> Self {
        Self {
            path,
            candidate: Some(candidate.as_bytes()),
        }
    }

    pub(super) fn optional(path: &'a Path, candidate: Option<&'a str>) -> Self {
        Self {
            path,
            candidate: candidate.map(str::as_bytes),
        }
    }

    pub(super) fn optional_bytes(path: &'a Path, candidate: Option<&'a [u8]>) -> Self {
        Self { path, candidate }
    }
}

pub(super) fn commit_pair(
    agent: &'static str,
    first: PendingWrite<'_>,
    second: PendingWrite<'_>,
    first_original: Option<&[u8]>,
    second_original: Option<&[u8]>,
) -> Result<()> {
    commit_writes_with(
        agent,
        &[(first, first_original), (second, second_original)],
        provider_file::write_bytes,
    )
}

#[cfg(test)]
fn commit_pair_with(
    agent: &'static str,
    first: PendingWrite<'_>,
    second: PendingWrite<'_>,
    first_original: Option<&[u8]>,
    second_original: Option<&[u8]>,
    write: impl FnMut(&Path, &[u8]) -> atomic::Result<()>,
) -> Result<()> {
    commit_writes_with(
        agent,
        &[(first, first_original), (second, second_original)],
        write,
    )
}

pub(super) fn commit_writes_with(
    agent: &'static str,
    writes: &[(PendingWrite<'_>, Option<&[u8]>)],
    mut write: impl FnMut(&Path, &[u8]) -> atomic::Result<()>,
) -> Result<()> {
    let mut attempted = Vec::new();
    for &(pending, original) in writes {
        let Some(candidate) = pending.candidate else {
            continue;
        };
        attempted.push((pending.path, original));
        let Err(error) = write(pending.path, candidate) else {
            continue;
        };
        let rollback_errors = attempted
            .iter()
            .rev()
            .filter_map(|(path, original)| restore(path, *original, &mut write).err())
            .map(|error| error.to_string())
            .collect::<Vec<_>>();
        return if rollback_errors.is_empty() {
            Err(error.into())
        } else {
            Err(AgentErr::Install {
                agent,
                reason: format!(
                    "writing {} failed ({error}); rollback also failed ({})",
                    pending.path.display(),
                    rollback_errors.join("; "),
                ),
            })
        };
    }
    Ok(())
}

fn restore(
    path: &Path,
    original: Option<&[u8]>,
    write: &mut impl FnMut(&Path, &[u8]) -> atomic::Result<()>,
) -> atomic::Result<()> {
    let untouched = match std::fs::read(path) {
        Ok(current) => original == Some(current.as_slice()),
        Err(error) => original.is_none() && error.kind() == std::io::ErrorKind::NotFound,
    };
    if untouched {
        Ok(())
    } else if let Some(original) = original {
        write(path, original)
    } else {
        provider_file::remove_file(path)
    }
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn read_json_object_reads_a_missing_file_as_empty_and_reports_a_directory_as_install_io() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_json_object("claude", &dir.path().join("settings.json"))
                .unwrap()
                .is_empty()
        );

        let error = read_json_object("claude", dir.path()).unwrap_err();
        assert!(
            matches!(
                &error,
                AgentErr::InstallIo { agent: "claude", path, .. } if path == dir.path()
            ),
            "{error:?}"
        );
    }

    #[test]
    fn second_write_failure_restores_first_file_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("hooks.json");
        let second_path = dir.path().join("settings.json");
        let original = b"{  \"user\": true }\n";
        std::fs::write(&first_path, original).unwrap();
        let mut writes = 0;
        let error = commit_pair_with(
            "antigravity",
            PendingWrite {
                path: &first_path,
                candidate: Some(b"first candidate"),
            },
            PendingWrite {
                path: &second_path,
                candidate: Some(b"second candidate"),
            },
            Some(original),
            None,
            |path, bytes| {
                writes += 1;
                if writes == 2 {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("injected second-write failure"),
                    });
                }
                provider_file::write_bytes(path, bytes)
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains("injected second-write failure"));
        assert_eq!(std::fs::read(first_path).unwrap(), original);
        assert!(!second_path.exists());
    }

    #[test]
    fn a_first_write_that_fails_after_publishing_is_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("hooks.json");
        let second_path = dir.path().join("settings.json");
        let original = b"{  \"user\": true }\n";
        std::fs::write(&first_path, original).unwrap();
        let mut writes = 0;
        let error = commit_pair_with(
            "antigravity",
            PendingWrite::required(&first_path, "first candidate"),
            PendingWrite::required(&second_path, "second candidate"),
            Some(original),
            None,
            |path, bytes| {
                writes += 1;
                provider_file::write_bytes(path, bytes)?;
                if writes == 1 {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("injected sync failure"),
                    });
                }
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("injected sync failure"), "{error}");
        assert_eq!(std::fs::read(first_path).unwrap(), original);
        assert!(!second_path.exists());
    }

    #[test]
    fn a_published_first_file_that_cannot_be_read_back_is_still_removed() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("hooks.json");
        commit_pair_with(
            "antigravity",
            PendingWrite::required(&first_path, "first candidate"),
            PendingWrite::optional(&dir.path().join("settings.json"), None),
            None,
            None,
            |path, bytes| {
                provider_file::write_bytes(path, bytes)?;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
                Err(atomic::AtomicErr::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::other("injected sync failure"),
                })
            },
        )
        .unwrap_err();
        assert!(!first_path.exists());
    }

    #[test]
    fn a_second_file_that_never_changed_needs_no_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("hooks.json");
        let second_path = dir.path().join("settings.json");
        std::fs::write(&first_path, b"first").unwrap();
        std::fs::write(&second_path, b"second").unwrap();
        let error = commit_pair_with(
            "antigravity",
            PendingWrite::required(&first_path, "first candidate"),
            PendingWrite::required(&second_path, "second candidate"),
            Some(b"first"),
            Some(b"second"),
            |path, bytes| {
                if path == second_path {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("unwritable directory"),
                    });
                }
                provider_file::write_bytes(path, bytes)
            },
        )
        .unwrap_err()
        .to_string();

        assert!(
            error.contains("unwritable directory") && !error.contains("rollback also failed"),
            "{error}"
        );
        assert_eq!(std::fs::read(first_path).unwrap(), b"first");
    }

    #[test]
    fn uninstall_second_write_failure_restores_both_files_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("hooks.json");
        let second_path = dir.path().join("settings.json");
        let first_original = b"{  \"hooks\": {\"user\": []} }\n";
        let second_original = b"{\n  \"statusLine\": \"user status\"\n}\n";
        std::fs::write(&first_path, first_original).unwrap();
        std::fs::write(&second_path, second_original).unwrap();
        let mut writes = 0;
        let error = commit_pair_with(
            "antigravity",
            PendingWrite {
                path: &first_path,
                candidate: Some(b"uninstalled hooks"),
            },
            PendingWrite {
                path: &second_path,
                candidate: Some(b"restored statusline"),
            },
            Some(first_original),
            Some(second_original),
            |path, bytes| {
                writes += 1;
                if writes == 2 {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("injected uninstall failure"),
                    });
                }
                provider_file::write_bytes(path, bytes)
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains("injected uninstall failure"));
        assert_eq!(std::fs::read(first_path).unwrap(), first_original);
        assert_eq!(std::fs::read(second_path).unwrap(), second_original);
    }

    #[track_caller]
    fn assert_symlink_rollback(
        first_chain: bool,
        first_original: Option<&[u8]>,
        publish_second: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let first_target = dir.path().join("first-target.json");
        let first_link = dir.path().join("hooks.json");
        let first_hop = first_chain.then(|| dir.path().join("first-hop"));
        if let Some(original) = first_original {
            std::fs::write(&first_target, original).unwrap();
        }
        let expected_first_target = if let Some(hop) = &first_hop {
            symlink("first-target.json", hop).unwrap();
            symlink("first-hop", &first_link).unwrap();
            Path::new("first-hop")
        } else {
            symlink(&first_target, &first_link).unwrap();
            first_target.as_path()
        };
        let second_target = dir.path().join("second-target.json");
        let second_link = dir.path().join("settings.json");
        symlink(&second_target, &second_link).unwrap();

        let mut writes = 0;
        let error = commit_pair_with(
            "antigravity",
            PendingWrite::required(&first_link, "first candidate"),
            PendingWrite::required(&second_link, "second candidate"),
            first_original,
            None,
            |path, bytes| {
                writes += 1;
                if writes == 2 && !publish_second {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("injected second-write failure"),
                    });
                }
                provider_file::write_bytes(path, bytes)?;
                if writes == 2 {
                    return Err(atomic::AtomicErr::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::other("injected second-write failure"),
                    });
                }
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();

        assert!(
            error.contains("injected second-write failure")
                && !error.contains("rollback also failed"),
            "unexpected error: {error}"
        );
        assert_eq!(
            std::fs::read_link(&first_link).ok().as_deref(),
            Some(expected_first_target)
        );
        if let Some(hop) = &first_hop {
            assert_eq!(
                std::fs::read_link(hop).ok().as_deref(),
                Some(Path::new("first-target.json"))
            );
        }
        match first_original {
            Some(original) => assert_eq!(std::fs::read(&first_target).unwrap(), original),
            None => assert!(!first_target.exists()),
        }
        assert_eq!(
            std::fs::read_link(&second_link).ok().as_deref(),
            Some(second_target.as_path())
        );
        assert!(!second_target.exists());
    }

    #[test]
    fn second_write_failure_preserves_dangling_symlinks_and_removes_created_target() {
        assert_symlink_rollback(true, None, false);
    }

    #[test]
    fn post_publish_second_failure_preserves_both_symlinks_and_removes_second_target() {
        assert_symlink_rollback(false, Some(b"{  \"user\": true }\n"), true);
    }

    #[test]
    fn parse_json_object_skips_one_bom_treats_blank_as_empty_and_rejects_non_objects() {
        let path = Path::new("/tmp/settings.json");

        for blank in ["", "   \n\t ", "\u{feff}", "\u{feff}  \n"] {
            let parsed = parse_json_object("claude", path, blank).expect("blank parses as empty");
            assert!(parsed.is_empty(), "{blank:?}");
        }

        let bom = parse_json_object("claude", path, "\u{feff}{\"a\":1}").expect("single BOM");
        assert_eq!(bom.get("a"), Some(&serde_json::json!(1)));

        let double_bom =
            parse_json_object("claude", path, "\u{feff}\u{feff}{\"a\":1}").unwrap_err();
        assert!(matches!(double_bom, AgentErr::InstallParse { .. }));

        for (raw, expected_type) in [
            ("[]", "array"),
            ("null", "null"),
            ("42", "number"),
            ("true", "bool"),
            ("\"text\"", "string"),
        ] {
            let err = parse_json_object("claude", path, raw).unwrap_err();
            match err {
                AgentErr::Install { reason, .. } => {
                    assert_eq!(
                        reason,
                        format!(
                            "expected JSON object at the top level of /tmp/settings.json; found {expected_type}"
                        ),
                        "{raw}"
                    );
                }
                other => panic!("expected AgentErr::Install for {raw}, got {other:?}"),
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "\u{feff}{\"key\":\"value\"}").unwrap();
        let read = read_json_object("claude", &file).unwrap();
        assert_eq!(read.get("key"), Some(&serde_json::json!("value")));
        let rendered = render_json("claude", &read).unwrap();
        assert!(!rendered.starts_with('\u{feff}'));
        assert!(rendered.ends_with('\n'));
    }

    #[test]
    fn parse_json_object_names_comments_when_refusing_commented_json() {
        let path = Path::new("/tmp/settings.json");

        for (label, raw, expected_suffix) in [
            (
                "line comment",
                "// comment\n{\"a\": 1}",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "block comment",
                "{\"a\": /* comment */ 1}",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "bom + comment",
                "\u{feff}{\n  // note\n  \"a\": 1\n}",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "comment only",
                "// just a note\n",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "block comment only",
                "/* just a note */",
                "contains JSON comments; remove the comments before RimZ rewrites it",
            ),
            (
                "comment and trailing comma",
                "{\"a\": 1, // note\n}",
                "contains JSON comments and trailing commas; remove them before RimZ rewrites it",
            ),
        ] {
            let err = parse_json_object("antigravity", path, raw).unwrap_err();
            match err {
                AgentErr::Install { reason, .. } => {
                    assert_eq!(
                        reason,
                        format!("{} {expected_suffix}", path.display()),
                        "{label}"
                    );
                }
                other => panic!("{label}: expected AgentErr::Install, got {other:?}"),
            }
        }

        for (label, raw) in [
            ("broken with comment", "// comment\n{\"a\": [1,,]}"),
            ("unterminated block comment", "{\"a\": 1} /* open"),
            ("trailing comma only", "{\"a\": 1,}"),
        ] {
            let err = parse_json_object("antigravity", path, raw).unwrap_err();
            assert!(
                matches!(err, AgentErr::InstallParse { .. }),
                "{label}: expected AgentErr::InstallParse, got {err:?}"
            );
            assert!(
                !err.to_string().contains("JSON comments"),
                "{label}: unexpected comment refusal in {err}"
            );
        }
    }
}
