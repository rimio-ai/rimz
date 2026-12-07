//! Grok Build 2.0.x `trusted_folders.toml` decisions and lossless grant previews.
//!
//! Grok checks `GROK_FOLDER_TRUST`, `$GROK_HOME/{managed_config,config}.toml`
//! `[folder_trust].enabled`, exact `$HOME` / `/`, and `$GROK_HOME/trusted_folders.toml`.
//! Keys are canonical paths: exact cwd outside Git, repo root inside Git, main
//! checkout root inside a linked worktree, and the inner repo root for nested
//! checkouts. `trusted = false` behaves like undecided because Grok asks again at
//! startup, and grants flip it in place while preserving comments and unrelated
//! tables.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserialize;

use super::paths;
use crate::agents::{FolderTrust, FolderTrustGap, FolderTrustPreview};

const TRUST_FILE_NAME: &str = "trusted_folders.toml";
const TRUST_FILE_CREATE_MODE: u32 = 0o600;

#[derive(Deserialize)]
struct ConfigFile {
    folder_trust: Option<FolderTrustSection>,
}

#[derive(Deserialize)]
struct FolderTrustSection {
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct TrustedFoldersFile {
    #[serde(default)]
    folders: BTreeMap<String, FolderEntry>,
}

#[derive(Deserialize)]
struct FolderEntry {
    trusted: Option<bool>,
}

#[derive(Deserialize)]
struct VerifiedTrustedFolders {
    #[serde(default)]
    folders: BTreeMap<String, VerifiedFolderEntry>,
}

#[derive(Deserialize)]
struct VerifiedFolderEntry {
    trusted: Option<bool>,
    decided_at: Option<i64>,
}

pub(super) fn folder_trust(
    cwd: &Path,
    _repo_root: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> FolderTrust {
    let env_override = folder_trust_env_override(login_env);
    if env_override == Some(false) {
        return FolderTrust::Decided;
    }

    let resolved_cwd = paths::canonicalize_prefix(cwd);
    if always_trusted(&resolved_cwd, login_env) {
        return FolderTrust::Decided;
    }

    let key = resolve_key(&resolved_cwd);
    let grok_home = match paths::validated_home(login_env, "Grok folder trust") {
        Ok(home) => home,
        Err(err) => {
            return FolderTrust::Undecided(FolderTrustGap {
                path: PathBuf::from(TRUST_FILE_NAME),
                key,
                grant: Err(err.to_string()),
            });
        }
    };

    if env_override != Some(true) && folder_trust_disabled_in_config(&grok_home) {
        return FolderTrust::Decided;
    }

    trust_gap_at(&grok_home.join(TRUST_FILE_NAME), key)
}

fn folder_trust_env_override(login_env: &BTreeMap<String, String>) -> Option<bool> {
    let raw = login_env.get("GROK_FOLDER_TRUST")?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "yes" | "on" => Some(true),
        _ => None,
    }
}

fn always_trusted(resolved_cwd: &Path, login_env: &BTreeMap<String, String>) -> bool {
    if resolved_cwd == Path::new("/") {
        return true;
    }
    login_env
        .get("HOME")
        .filter(|value| !value.is_empty())
        .map(Path::new)
        .filter(|home| home.is_absolute())
        .is_some_and(|home| resolved_cwd == paths::canonicalize_prefix(home))
}

fn folder_trust_disabled_in_config(grok_home: &Path) -> bool {
    // Only `$GROK_HOME/config.toml` and `$GROK_HOME/managed_config.toml` gate
    // folder trust in 2.0.7, the user file overriding the managed default;
    // unsigned `requirements.toml` and `/etc/grok` are not consulted here.
    let user = read_folder_trust_enabled(&grok_home.join("config.toml"));
    let managed = read_folder_trust_enabled(&grok_home.join("managed_config.toml"));
    user.or(managed) == Some(false)
}

fn read_folder_trust_enabled(path: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    toml::from_str::<ConfigFile>(&text)
        .ok()?
        .folder_trust?
        .enabled
}

fn resolve_key(resolved_cwd: &Path) -> PathBuf {
    for dir in resolved_cwd.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = std::fs::metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            if dot_git.join("HEAD").metadata().is_ok() {
                return dir.to_path_buf();
            }
            continue;
        }
        if meta.is_file()
            && let Some(root) = resolve_gitdir_file(dir, &dot_git)
        {
            return root;
        }
    }
    resolved_cwd.to_path_buf()
}

fn resolve_gitdir_file(checkout: &Path, dot_git: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git).ok()?;
    let raw = text
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let git_dir_path = Path::new(raw);
    let git_dir = paths::canonicalize_prefix(&if git_dir_path.is_absolute() {
        git_dir_path.to_path_buf()
    } else {
        checkout.join(git_dir_path)
    });
    if git_dir.join("HEAD").metadata().is_err() {
        return None;
    }
    if let Ok(common_text) = std::fs::read_to_string(git_dir.join("commondir")) {
        let common_raw = common_text.trim();
        if !common_raw.is_empty() {
            let common_path = Path::new(common_raw);
            let common_dir = paths::canonicalize_prefix(&if common_path.is_absolute() {
                common_path.to_path_buf()
            } else {
                git_dir.join(common_path)
            });
            if common_dir.file_name() == Some(OsStr::new(".git"))
                && let Some(main_root) = common_dir.parent()
            {
                return Some(main_root.to_path_buf());
            }
        }
    }
    Some(checkout.to_path_buf())
}

fn strip_one_trailing_slash(raw: &str) -> &str {
    if raw == "/" {
        raw
    } else {
        raw.strip_suffix('/').unwrap_or(raw)
    }
}

fn trust_gap_at(trust_path: &Path, key: PathBuf) -> FolderTrust {
    let parsed = (|| {
        let original = crate::agents::locate::read_optional_file("grok", trust_path)
            .map_err(|err| err.to_string())?;
        let text = original.as_deref().unwrap_or("");
        let trust = toml::from_str::<TrustedFoldersFile>(text).map_err(|err| err.to_string())?;
        let document = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|err| err.to_string())?;
        Ok::<_, String>((original, trust, document))
    })();
    let (original, trust, mut document) = match parsed {
        Ok(parsed) => parsed,
        Err(err) => {
            return FolderTrust::Undecided(FolderTrustGap {
                path: trust_path.into(),
                key,
                grant: Err(format!(
                    "repair or make readable `{}`: {err}",
                    trust_path.display()
                )),
            });
        }
    };

    let key_str = key.to_string_lossy().into_owned();
    let matching_keys: Vec<&str> = trust
        .folders
        .keys()
        .filter(|stored| strip_one_trailing_slash(stored) == key_str)
        .map(String::as_str)
        .collect();
    if matching_keys
        .iter()
        .any(|stored| trust.folders[*stored].trusted == Some(true))
        && !matching_keys
            .iter()
            .any(|stored| trust.folders[*stored].trusted == Some(false))
    {
        return FolderTrust::Decided;
    }

    let now_secs = Timestamp::now().as_second();
    let grant = build_grant_preview(
        trust_path,
        original,
        &mut document,
        &key_str,
        &matching_keys,
        now_secs,
    );
    FolderTrust::Undecided(FolderTrustGap {
        path: trust_path.into(),
        key,
        grant,
    })
}

fn build_grant_preview(
    trust_path: &Path,
    original: Option<String>,
    document: &mut toml_edit::DocumentMut,
    key_str: &str,
    matching_keys: &[&str],
    now_secs: i64,
) -> Result<FolderTrustPreview, String> {
    if !matching_keys.is_empty() {
        let Some(folders) = document
            .get_mut("folders")
            .and_then(toml_edit::Item::as_table_like_mut)
        else {
            return Err(format!(
                "could not verify folder-trust preview for `{}`",
                trust_path.display()
            ));
        };
        for stored in matching_keys {
            let Some(entry_item) = folders.get_mut(stored) else {
                continue;
            };
            update_entry_in_place(entry_item, now_secs);
        }
    } else {
        append_folder_entry(document, original.as_deref(), key_str, now_secs)?;
    }

    let candidate = document.to_string();
    let verified = toml::from_str::<VerifiedTrustedFolders>(&candidate)
        .map_err(|err| format!("repair or make readable `{}`: {err}", trust_path.display()))?;
    let mut saw_trusted = false;
    for (stored, entry) in &verified.folders {
        if strip_one_trailing_slash(stored) != key_str {
            continue;
        }
        if entry.trusted != Some(true) {
            return Err(format!(
                "could not verify folder-trust preview for `{}`",
                trust_path.display()
            ));
        }
        if entry.decided_at == Some(now_secs) {
            saw_trusted = true;
        }
    }
    if !saw_trusted {
        return Err(format!(
            "could not verify folder-trust preview for `{}`",
            trust_path.display()
        ));
    }
    Ok(FolderTrustPreview::new(original, candidate).with_create_mode(TRUST_FILE_CREATE_MODE))
}

fn update_entry_in_place(entry_item: &mut toml_edit::Item, now_secs: i64) {
    if let Some(table) = entry_item.as_table_mut() {
        set_value_preserving_decor(table, "trusted", toml_edit::Value::from(true));
        set_value_preserving_decor(table, "decided_at", toml_edit::Value::from(now_secs));
    } else if let Some(inline) = entry_item.as_inline_table_mut() {
        inline.insert("trusted", toml_edit::Value::from(true));
        inline.insert("decided_at", toml_edit::Value::from(now_secs));
    }
}

fn set_value_preserving_decor(
    table: &mut toml_edit::Table,
    key: &str,
    mut value: toml_edit::Value,
) {
    if let Some(existing) = table.get_mut(key).and_then(toml_edit::Item::as_value_mut) {
        *value.decor_mut() = existing.decor().clone();
        *existing = value;
    } else {
        table[key] = toml_edit::value(value);
    }
}

fn append_folder_entry(
    document: &mut toml_edit::DocumentMut,
    original: Option<&str>,
    key_str: &str,
    now_secs: i64,
) -> Result<(), String> {
    if !document.contains_key("folders") {
        let mut folders = toml_edit::Table::new();
        folders.set_implicit(true);
        document["folders"] = toml_edit::Item::Table(folders);
    }
    if document["folders"].is_inline_table() {
        let Some(inline_folders) = document["folders"].as_inline_table_mut() else {
            return Err("invalid `folders` table".to_owned());
        };
        let mut entry = toml_edit::InlineTable::new();
        entry.insert("trusted", toml_edit::Value::from(true));
        entry.insert("decided_at", toml_edit::Value::from(now_secs));
        inline_folders.insert(key_str, toml_edit::Value::InlineTable(entry));
        return Ok(());
    }
    let mut entry = toml_edit::Table::new();
    entry.set_position(Some(isize::MAX));
    let raw = original.unwrap_or("");
    let mut prefix = document.trailing().as_str().unwrap_or("").to_owned();
    document.set_trailing("");
    if raw.is_empty() {
        prefix.clear();
    } else if prefix.is_empty() {
        if !raw.ends_with('\n') {
            prefix.push('\n');
        }
        prefix.push('\n');
    } else {
        if !prefix.ends_with('\n') {
            prefix.push('\n');
        }
        if !prefix.ends_with("\n\n") {
            prefix.push('\n');
        }
    }
    entry.decor_mut().set_prefix(prefix);
    entry["trusted"] = toml_edit::value(true);
    entry["decided_at"] = toml_edit::value(now_secs);
    let Some(folders) = document["folders"].as_table_mut() else {
        return Err("invalid `folders` table".to_owned());
    };
    folders.insert(key_str, toml_edit::Item::Table(entry));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    use super::*;
    use crate::agents::FolderTrustGap;

    fn env_for(grok_home: &Path, user_home: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("GROK_HOME".to_owned(), grok_home.display().to_string()),
            ("HOME".to_owned(), user_home.display().to_string()),
        ])
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} in {} failed", dir.display());
    }

    fn init_repo(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        dir.canonicalize().unwrap()
    }

    fn init_committed_repo(dir: &Path) -> PathBuf {
        let root = init_repo(dir);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["commit", "--allow-empty", "-q", "-m", "init"]);
        root
    }

    fn expect_undecided(trust: FolderTrust) -> FolderTrustGap {
        match trust {
            FolderTrust::Undecided(gap) => gap,
            other => panic!("expected Undecided, got {other:?}"),
        }
    }

    #[test]
    fn env_switch_disables_trust_only_for_falsy_values() {
        let dir = tempfile::tempdir().unwrap();
        let grok_home = dir.path().join("grok");
        let user_home = dir.path().join("home");
        let project = dir.path().join("project");
        fs::create_dir_all(&project).unwrap();

        let mut results = Vec::new();
        let mut expected = Vec::new();
        for (value, disables) in [
            ("0", true),
            ("false", true),
            ("FALSE", true),
            ("False", true),
            ("off", true),
            ("OFF", true),
            ("no", true),
            ("NO", true),
            (" false ", true),
            ("1", false),
            ("", false),
            ("   ", false),
            ("true", false),
            ("yes", false),
        ] {
            let mut env = env_for(&grok_home, &user_home);
            env.insert("GROK_FOLDER_TRUST".to_owned(), value.to_owned());
            let decided = matches!(folder_trust(&project, None, &env), FolderTrust::Decided);
            results.push((value, decided));
            expected.push((value, disables));
        }
        assert_eq!(results, expected);
    }

    #[test]
    fn env_switch_is_a_tristate_that_overrides_config_when_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let user_home = dir.path().join("home");
        let project = dir.path().join("project");
        fs::create_dir_all(&project).unwrap();

        for config_file in ["config.toml", "managed_config.toml"] {
            for config_enabled in [false, true] {
                let grok_home = dir.path().join(format!("{config_file}-{config_enabled}"));
                fs::create_dir_all(&grok_home).unwrap();
                fs::write(
                    grok_home.join(config_file),
                    format!("[folder_trust]\nenabled = {config_enabled}\n"),
                )
                .unwrap();

                let mut results = Vec::new();
                let mut expected = Vec::new();
                for (value, expect_decided) in [
                    // Falsy values always disable the gate, even over `enabled = true`.
                    ("0", true),
                    ("false", true),
                    ("FALSE", true),
                    ("off", true),
                    ("no", true),
                    (" false ", true),
                    // Truthy values always enable the gate, even over `enabled = false`.
                    ("1", false),
                    ("true", false),
                    ("TRUE", false),
                    ("yes", false),
                    ("YES", false),
                    ("on", false),
                    ("ON", false),
                    (" true ", false),
                    // Empty and unrecognized values defer to config.
                    ("", !config_enabled),
                    ("   ", !config_enabled),
                    ("maybe", !config_enabled),
                    ("2", !config_enabled),
                ] {
                    let mut env = env_for(&grok_home, &user_home);
                    env.insert("GROK_FOLDER_TRUST".to_owned(), value.to_owned());
                    let decided =
                        matches!(folder_trust(&project, None, &env), FolderTrust::Decided);
                    results.push((config_file, config_enabled, value, decided));
                    expected.push((config_file, config_enabled, value, expect_decided));
                }
                assert_eq!(results, expected);
            }
        }
    }

    #[test]
    fn config_and_managed_config_disable_trust_but_requirements_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let user_home = dir.path().join("home");
        let project = dir.path().join("project");
        fs::create_dir_all(&project).unwrap();

        let grok_config = dir.path().join("grok-config");
        fs::create_dir_all(&grok_config).unwrap();
        fs::write(
            grok_config.join("config.toml"),
            "[folder_trust]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(
            folder_trust(&project, None, &env_for(&grok_config, &user_home)),
            FolderTrust::Decided
        );

        let grok_managed = dir.path().join("grok-managed");
        fs::create_dir_all(&grok_managed).unwrap();
        fs::write(
            grok_managed.join("managed_config.toml"),
            "[folder_trust]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(
            folder_trust(&project, None, &env_for(&grok_managed, &user_home)),
            FolderTrust::Decided
        );

        // The user's `config.toml` overrides the managed default in both directions.
        fs::write(
            grok_managed.join("config.toml"),
            "[folder_trust]\nenabled = true\n",
        )
        .unwrap();
        assert!(matches!(
            folder_trust(&project, None, &env_for(&grok_managed, &user_home)),
            FolderTrust::Undecided(_)
        ));
        fs::write(
            grok_managed.join("config.toml"),
            "[folder_trust]\nenabled = false\n",
        )
        .unwrap();
        fs::write(
            grok_managed.join("managed_config.toml"),
            "[folder_trust]\nenabled = true\n",
        )
        .unwrap();
        assert_eq!(
            folder_trust(&project, None, &env_for(&grok_managed, &user_home)),
            FolderTrust::Decided
        );

        // requirements.toml is never read.
        let grok_req = dir.path().join("grok-req");
        fs::create_dir_all(&grok_req).unwrap();
        fs::write(
            grok_req.join("requirements.toml"),
            "[folder_trust]\nenabled = false\n",
        )
        .unwrap();
        assert!(matches!(
            folder_trust(&project, None, &env_for(&grok_req, &user_home)),
            FolderTrust::Undecided(_)
        ));
    }

    #[test]
    fn always_trusts_exact_home_and_root_but_not_children_of_home() {
        let dir = tempfile::tempdir().unwrap();
        let grok_home = dir.path().join("grok");
        let user_home = dir.path().join("home");
        let child = user_home.join("project");
        fs::create_dir_all(&child).unwrap();
        let env = env_for(&grok_home, &user_home);

        assert_eq!(
            folder_trust(Path::new("/"), None, &env),
            FolderTrust::Decided
        );
        assert_eq!(folder_trust(&user_home, None, &env), FolderTrust::Decided);
        let gap = expect_undecided(folder_trust(&child, None, &env));
        assert_eq!(gap.key, child.canonicalize().unwrap());
    }

    #[test]
    fn key_rules_cover_non_git_repo_worktree_nested_trailing_slash_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let grok_home = dir.path().join("grok");
        let user_home = dir.path().join("home");
        fs::create_dir_all(&grok_home).unwrap();
        let trust_file = grok_home.join("trusted_folders.toml");
        let env = env_for(&grok_home, &user_home);

        // Non-git: exact canonical cwd only; parent does not cover child.
        let parent = dir.path().join("non-git");
        let child = parent.join("child");
        fs::create_dir_all(&child).unwrap();
        let parent_canon = parent.canonicalize().unwrap();
        let child_canon = child.canonicalize().unwrap();
        fs::write(
            &trust_file,
            format!(
                "[extra]\nnote = \"kept\"\n\n[folders.{}]\ntrusted = true\n",
                toml::Value::String(parent_canon.display().to_string())
            ),
        )
        .unwrap();
        assert_eq!(folder_trust(&parent, None, &env), FolderTrust::Decided);
        // Even if caller passes parent as a non-git hint, Grok keys non-git on exact cwd.
        let child_gap = expect_undecided(folder_trust(&child, Some(&parent), &env));
        assert_eq!(child_gap.key, child_canon);

        // Trailing slash matches (one trailing slash only); optional decided_at tolerated.
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(format!("{}/", child_canon.display()))
            ),
        )
        .unwrap();
        assert_eq!(folder_trust(&child, None, &env), FolderTrust::Decided);
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(format!("{}//", child_canon.display()))
            ),
        )
        .unwrap();
        assert!(matches!(
            folder_trust(&child, None, &env),
            FolderTrust::Undecided(_)
        ));

        // Symlinked cwd matches canonical key; symlink path as key does not match.
        let link = dir.path().join("link-to-child");
        std::os::unix::fs::symlink(&child, &link).unwrap();
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(link.display().to_string())
            ),
        )
        .unwrap();
        assert!(matches!(
            folder_trust(&link, None, &env),
            FolderTrust::Undecided(_)
        ));
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(child_canon.display().to_string())
            ),
        )
        .unwrap();
        assert_eq!(folder_trust(&link, None, &env), FolderTrust::Decided);

        // Git repo: repo root covers subdir; subdir key trusts nothing.
        let repo = init_committed_repo(&dir.path().join("repo"));
        let sub = repo.join("sub/deep");
        fs::create_dir_all(&sub).unwrap();
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(sub.display().to_string())
            ),
        )
        .unwrap();
        let sub_gap = expect_undecided(folder_trust(&sub, None, &env));
        assert_eq!(sub_gap.key, repo);
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(repo.display().to_string())
            ),
        )
        .unwrap();
        assert_eq!(folder_trust(&sub, None, &env), FolderTrust::Decided);

        // Linked worktree: main checkout root is the key; worktree key trusts nothing.
        let wt = dir.path().join("linked-wt");
        git(
            &repo,
            &["worktree", "add", "-q", "-b", "wt", wt.to_str().unwrap()],
        );
        let wt_canon = wt.canonicalize().unwrap();
        let wt_sub = wt_canon.join("nested");
        fs::create_dir_all(&wt_sub).unwrap();
        assert_eq!(folder_trust(&wt_sub, None, &env), FolderTrust::Decided);
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(wt_canon.display().to_string())
            ),
        )
        .unwrap();
        let wt_gap = expect_undecided(folder_trust(&wt_sub, Some(&wt_canon), &env));
        assert_eq!(wt_gap.key, repo);

        // Nested git checkout is its own repo; outer repo trust does not cover it.
        let nested_repo = init_repo(&repo.join("inner"));
        fs::write(
            &trust_file,
            format!(
                "[folders.{}]\ntrusted = true\n",
                toml::Value::String(repo.display().to_string())
            ),
        )
        .unwrap();
        let nested_gap = expect_undecided(folder_trust(&nested_repo, Some(&repo), &env));
        assert_eq!(nested_gap.key, nested_repo);
    }

    #[test]
    fn grant_preserves_comments_and_unrelated_tables_and_flips_false_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let grok_home = dir.path().join("grok");
        let user_home = dir.path().join("home");
        let repo = init_repo(&dir.path().join("repo"));
        fs::create_dir_all(&grok_home).unwrap();
        let trust_file = grok_home.join("trusted_folders.toml");
        let env = env_for(&grok_home, &user_home);

        // Missing file writes only the folder table with no trailing slash.
        let fresh_gap = expect_undecided(folder_trust(&repo, None, &env));
        let fresh_preview = fresh_gap.grant.as_ref().expect("fresh preview");
        assert_eq!(fresh_preview.original, None);
        let parsed: toml::Value = toml::from_str(&fresh_preview.candidate).unwrap();
        assert_eq!(
            parsed["folders"][repo.to_str().unwrap()]["trusted"].as_bool(),
            Some(true)
        );
        assert!(
            parsed["folders"][repo.to_str().unwrap()]["decided_at"]
                .as_integer()
                .is_some_and(|secs| secs > 0)
        );

        // Appending preserves header comments, unrelated tables, and trailing comments
        // byte-for-byte.
        let original = "# top comment\n[extra]\nkeep = 1 # inline\n\n[folders.\"/other\"]\ntrusted = true\ndecided_at = 1700000000\n# trailing comment\n";
        fs::write(&trust_file, original).unwrap();
        let append_gap = expect_undecided(folder_trust(&repo, None, &env));
        let append_preview = append_gap.grant.as_ref().expect("append preview");
        assert_eq!(append_preview.original.as_deref(), Some(original));
        assert!(
            append_preview.candidate.starts_with(original),
            "existing bytes must survive unchanged:\n{}",
            append_preview.candidate
        );

        // `trusted = false` reads as Undecided (never Restricted) and flips in place.
        let key_lit = toml::Value::String(repo.display().to_string());
        let revoked = format!(
            "# header\n[extra]\nflag = true\n\n[folders.{key_lit}]\n# revoked by user\ntrusted = false # keep inline\ndecided_at = 1700000000 # old stamp\n\n[folders.\"/other\"]\ntrusted = true\n"
        );
        fs::write(&trust_file, &revoked).unwrap();
        let flip_gap = expect_undecided(folder_trust(&repo, None, &env));
        let flip_preview = flip_gap.grant.as_ref().expect("flip preview");
        assert!(
            flip_preview
                .candidate
                .contains("# header\n[extra]\nflag = true\n"),
            "unrelated sections must survive:\n{}",
            flip_preview.candidate
        );
        assert!(
            flip_preview
                .candidate
                .contains("# revoked by user\ntrusted = true # keep inline\n"),
            "trusted must flip in place keeping comments:\n{}",
            flip_preview.candidate
        );
        assert!(
            flip_preview
                .candidate
                .contains("[folders.\"/other\"]\ntrusted = true\n"),
            "sibling entries must survive:\n{}",
            flip_preview.candidate
        );
        let reparsed: toml::Value = toml::from_str(&flip_preview.candidate).unwrap();
        assert_eq!(
            reparsed["folders"][repo.to_str().unwrap()]["trusted"].as_bool(),
            Some(true)
        );
        assert!(
            reparsed["folders"][repo.to_str().unwrap()]["decided_at"]
                .as_integer()
                .is_some_and(|secs| secs > 1_700_000_000)
        );
    }

    #[test]
    fn malformed_or_unreadable_trust_file_and_bad_home_yield_error_grant() {
        let dir = tempfile::tempdir().unwrap();
        let grok_home = dir.path().join("grok");
        let user_home = dir.path().join("home");
        let project = dir.path().join("project");
        fs::create_dir_all(&grok_home).unwrap();
        fs::create_dir_all(&project).unwrap();
        let trust_file = grok_home.join("trusted_folders.toml");
        let env = env_for(&grok_home, &user_home);

        // Malformed TOML names file and error.
        fs::write(&trust_file, "[folders.\"/broken\"\ntrusted = nope\n").unwrap();
        let err = expect_undecided(folder_trust(&project, None, &env))
            .grant
            .unwrap_err();
        assert!(
            err.contains(&trust_file.display().to_string()),
            "malformed error must name file: {err}"
        );

        // Unreadable (EISDIR works for every uid, root included).
        fs::remove_file(&trust_file).unwrap();
        fs::create_dir(&trust_file).unwrap();
        let err = expect_undecided(folder_trust(&project, None, &env))
            .grant
            .unwrap_err();
        assert!(
            err.contains(&trust_file.display().to_string()),
            "unreadable error must name file: {err}"
        );

        // Missing/relative GROK_HOME yields an error grant without reading process env.
        let missing = expect_undecided(folder_trust(&project, None, &BTreeMap::new()))
            .grant
            .unwrap_err();
        assert!(missing.contains("GROK_HOME"), "{missing}");
        let relative = expect_undecided(folder_trust(
            &project,
            None,
            &BTreeMap::from([("GROK_HOME".to_owned(), "relative/grok".to_owned())]),
        ))
        .grant
        .unwrap_err();
        assert!(relative.contains("must be absolute"), "{relative}");
    }
}
