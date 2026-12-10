//! RimZ `allowed-tools`, routine RimZ command and MCP server rules, room/notes write rules, and
//! checkout common-Git-directory and skill-folder (canonical and symlink-hop) read rules in agy's
//! permission grammar, merged into the launch's one `--settings` document as `permissions.allow`.
//! agy's matching was observed on agy 1.5.14, 1.5.16, 1.5.17, and 1.5.23: `command(P)` matches P
//! word by word with any trailing arguments, a file target covers a directory's descendants on
//! its resolved path (while an intermediate symlink hop inside a hidden folder also needs a rule
//! written through the symlink so agy's terminal sandbox recreates the link) and expands no glob
//! or `~`, and a rule string agy cannot read is accepted and matches nothing, so an
//! `allowed-tools` rule with no translation is left out, never passed on. The same document
//! carries every launch's `queuedMessages` pin and an ask launch's `agentMode` pin
//! (`take_ask_pin`/`apply_modes`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::launch_settings::{merge_settings, union_settings_array};
use crate::agents::skills::{LaunchSettingsArtifact, LaunchSettingsErr};
use crate::config::ToolRule;

/// One rule as an agy `action(target)` string, or `None` where agy has no equivalent. A
/// specifier holding a parenthesis is untranslated, since agy reads a target only up to its
/// closing one.
pub(super) fn translate(rule: &ToolRule) -> Option<String> {
    let rule = rule.to_string();
    let (name, specifier) = match rule.split_once('(') {
        Some((name, rest)) => (name, rest.strip_suffix(')')),
        None => (rule.as_str(), None),
    };
    if specifier.is_some_and(|specifier| specifier.contains(['(', ')'])) {
        return None;
    }
    match (name, specifier) {
        ("Bash", None | Some("*")) => Some("command(*)".to_owned()),
        ("Bash", Some(prefix)) => {
            let prefix = prefix
                .strip_suffix(":*")
                .or_else(|| prefix.strip_suffix(" *"))
                .unwrap_or(prefix)
                .trim();
            // agy reads a `regex:` target as a pattern, not a word prefix.
            (!prefix.is_empty() && !prefix.contains('*') && !prefix.starts_with("regex:"))
                .then(|| format!("command({prefix})"))
        }
        ("Read", None) => Some("read_file(*)".to_owned()),
        ("Edit" | "Write", None) => Some("write_file(*)".to_owned()),
        ("Read", Some(target)) => file_target(target).map(|target| format!("read_file({target})")),
        ("Edit" | "Write", Some(target)) => {
            file_target(target).map(|target| format!("write_file({target})"))
        }
        ("WebFetch", None) => Some("read_url(*)".to_owned()),
        ("WebFetch", Some(specifier)) => specifier
            .strip_prefix("domain:")
            .filter(|host| *host == "*" || is_hostname(host))
            .map(|host| format!("read_url({host})")),
        (name, None) => mcp_target(name).map(|target| format!("mcp({target})")),
        _ => None,
    }
}

/// A Claude path specifier as an agy file target: `//abs` is absolute, any other path is
/// relative to the workspace, and a trailing `/**` is the directory itself. A target that
/// still starts with `/` once its prefix is gone (`.//x`, `///x`) is untranslated: agy
/// would read it as absolute, or as a `//` path that matches nothing.
fn file_target(target: &str) -> Option<String> {
    let target = target.strip_suffix("/**").unwrap_or(target);
    if target.starts_with('~') || target.contains(['*', '?', '[', '{']) {
        return None;
    }
    let (absolute, target) = match target.strip_prefix("//") {
        Some(absolute) => (true, absolute),
        None => (
            false,
            target
                .strip_prefix("./")
                .or_else(|| target.strip_prefix('/'))
                .unwrap_or(target),
        ),
    };
    if target.is_empty() || target.starts_with('/') {
        return None;
    }
    Some(if absolute {
        format!("/{target}")
    } else {
        target.to_owned()
    })
}

/// agy's `read_url` target is a hostname: a port, a scheme, a path, or a wildcard matches
/// nothing there.
fn is_hostname(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// `mcp__S__T` as `S/T`, and `mcp__S` or `mcp__S__*` as `S/*`. S is the server name agy
/// knows: RimZ's own server, `rimz` in a rule, is the plugin's, and any other is the name
/// the account's own config gives it.
fn mcp_target(name: &str) -> Option<String> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__").unwrap_or((rest, "*"));
    if server.is_empty() || server.contains('*') || tool.is_empty() {
        return None;
    }
    let server = if server == crate::mcp::catalog::SERVER_NAME {
        super::MCP_SERVER_NAME
    } else {
        server
    };
    (tool == "*" || !tool.contains('*')).then(|| format!("{server}/{tool}"))
}

/// Strip the ask launch's own `--settings` document, `ask_pin`, from argv so `apply_modes` can
/// fold its empty `agentMode` into the launch's one settings document over any passthrough mode.
pub(super) fn take_ask_pin(ask_pin: &[&str], extra_args: &mut Vec<String>) -> bool {
    let Some(start) = extra_args
        .windows(ask_pin.len())
        .position(|args| args.iter().map(String::as_str).eq(ask_pin.iter().copied()))
    else {
        return false;
    };
    extra_args.drain(start..start + ask_pin.len());
    true
}

/// Pin `queuedMessages` to `"queue"` in the launch's one settings document, since message
/// delivery presses Enter to queue and Alt+M to send now, keys a `send-immediately` setting
/// swaps. When `ask` is set, also pin `agentMode` to `""`. Both pins win over a passthrough value.
pub(super) fn apply_modes(object: &mut Map<String, Value>, ask: bool) {
    if ask {
        object.insert("agentMode".to_owned(), Value::from(""));
    }
    object.insert("queuedMessages".to_owned(), Value::from("queue"));
}

pub(super) fn apply_tool_rules(
    object: &mut Map<String, Value>,
    rules: &[ToolRule],
) -> Result<(), String> {
    let allow: Vec<String> = rules.iter().filter_map(translate).collect();
    if allow.is_empty() {
        return Ok(());
    }
    union_settings_array(object, "permissions", "allow", allow).map_err(|reason| {
        format!("{reason}; correct that key, or remove the definition's allowed-tools list")
    })
}

/// Union `write_file(<resolved path>)` allow rules into the launch's one settings document.
/// agy matches file permission rules on the resolved path (observed on agy 1.5.16), so each
/// path is canonicalized, falling back to the path as written when it does not exist yet.
pub(super) fn apply_write_dirs<'a>(
    object: &mut Map<String, Value>,
    dirs: impl IntoIterator<Item = &'a Path>,
) -> Result<(), String> {
    apply_file_dirs(object, "write_file", dirs, true)
}

/// Union `read_file(<resolved path>)` allow rules into the launch's one settings document.
/// agy matches file permission rules on the resolved path (observed on agy 1.5.16), so each
/// path is canonicalized, falling back to the path as written when it does not exist yet.
pub(super) fn apply_read_dirs<'a>(
    object: &mut Map<String, Value>,
    dirs: impl IntoIterator<Item = &'a Path>,
) -> Result<(), String> {
    apply_file_dirs(object, "read_file", dirs, true)
}

/// Union `read_file(<path>)` allow rules into the launch's one settings document, keeping each
/// path as written without canonicalizing. Used for skill read rules, which mix canonical parents
/// with symlink-hop paths that agy's terminal sandbox must see in their written spelling.
pub(super) fn apply_read_dirs_as_written<'a>(
    object: &mut Map<String, Value>,
    dirs: impl IntoIterator<Item = &'a Path>,
) -> Result<(), String> {
    apply_file_dirs(object, "read_file", dirs, false)
}

/// Distinct parent folders of the skills a launch resolves from `skill_home` and `skill_chain`,
/// in deterministic path order: each skill's canonical parent plus the lexical parent of any
/// symlink hop needed to reach it (written without canonicalizing, skipped when equal to the
/// canonical parent). Broad-parent and secret-anchor filtering runs on every candidate in both
/// its written and canonical forms, and an enumeration failure yields no folders rather than
/// refusing launch.
pub(super) fn skill_read_dirs(
    login_env: &BTreeMap<String, String>,
    skill_home: Option<&Path>,
    skill_chain: Option<&crate::agents::skills::SkillChain>,
) -> Vec<PathBuf> {
    let inventory = match crate::agents::skills::enumerate(skill_home, None, skill_chain, |_| true)
    {
        Ok(inventory) => inventory,
        Err(error) => {
            tracing::debug!(
                %error,
                "skipping Antigravity skill read rules because skill enumeration failed"
            );
            return Vec::new();
        }
    };
    let protected = broad_parent_anchors(login_env, skill_chain);
    let mut dirs = BTreeSet::new();
    let mut consider = |candidate: &Path| {
        if !protected.blocks(candidate) {
            dirs.insert(candidate.to_path_buf());
        }
    };
    for skill in inventory.skills.values() {
        let canonical_parent = skill.source.parent();
        if let Some(parent) = canonical_parent {
            consider(parent);
        }
        for hop in skill_hop_parents(skill, skill_home) {
            if canonical_parent != Some(hop.as_path()) {
                consider(&hop);
            }
        }
    }
    dirs.into_iter().collect()
}

/// Lexical parent folders of the symlink hops leading to `skill`:
/// - For a skill directly in `skill_home`, if `<skill_home>/<name>` is a symlink, the lexical
///   parent of its target (relative targets resolved against `skill_home`, normalized lexically).
/// - For a skill resolved from `skill_chain`, the lexical parent of `skill.path` (which host
///   launches link `<skill_home>/<name>` to even before `skill_links::apply` runs), plus the
///   lexical parent of `skill.path`'s own target if `skill.path` is itself a symlink.
fn skill_hop_parents(
    skill: &crate::agents::skills::SkillDir,
    skill_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut hops = Vec::new();
    let from_provider_root = skill_home.is_some_and(|root| skill.path.parent() == Some(root));
    if !from_provider_root {
        let lexical = lexical_absolute(&skill.path);
        if let Some(parent) = lexical.parent() {
            hops.push(parent.to_path_buf());
        }
    }
    if let Ok(target) = std::fs::read_link(&skill.path)
        && let Some(base) = skill.path.parent()
    {
        let resolved = lexical_absolute(&base.join(target));
        if let Some(parent) = resolved.parent() {
            hops.push(parent.to_path_buf());
        }
    }
    hops
}

fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = crate::utils::env::absolute_path(path).unwrap_or_else(|_| path.to_path_buf());
    crate::utils::path::normalize_path_lexical(&absolute)
}

struct ProtectedAnchors {
    /// Drop any candidate that is or contains one of these (`anchor.starts_with(candidate)`).
    broad: Vec<PathBuf>,
    /// Drop any candidate that is, contains, or lies inside one of these
    /// (`anchor.starts_with(candidate) || candidate.starts_with(anchor)`).
    secret: Vec<PathBuf>,
}

impl ProtectedAnchors {
    fn blocks_path(&self, candidate: &Path) -> bool {
        self.broad
            .iter()
            .any(|anchor| anchor.starts_with(candidate))
            || self
                .secret
                .iter()
                .any(|anchor| anchor.starts_with(candidate) || candidate.starts_with(anchor))
    }

    fn blocks(&self, candidate: &Path) -> bool {
        self.blocks_path(candidate) || self.blocks_path(&resolve_anchor(candidate))
    }
}

/// Anchors that guard computed skill read rules, each canonicalized through its deepest existing
/// ancestor so a missing leaf still resolves through symlinked parents:
/// - `broad`: login `$HOME`, `$HOME/.agents`, both the login-env and process RimZ homes, and the
///   agents home; any candidate that is or contains one is dropped.
/// - `secret`: `<rimz home>/accounts` for both RimZ homes, plus this login's credential home
///   (`session::credential_home`) and default Antigravity home (`session::view_home`); any
///   candidate that is, contains, or lies inside one is dropped.
fn broad_parent_anchors(
    login_env: &BTreeMap<String, String>,
    skill_chain: Option<&crate::agents::skills::SkillChain>,
) -> ProtectedAnchors {
    let env_path = |key: &str| {
        login_env
            .get(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let home = env_path("HOME");
    let dot_agents = home.as_ref().map(|home| home.join(".agents"));
    let rimz_env = env_path("RIMZ_HOME");
    let login_rimz_home = (rimz_env.is_some() || home.is_some()).then(|| {
        crate::disk::paths::rimz_home_from(rimz_env.as_deref(), home.as_deref(), Path::new(""))
    });
    let process_rimz_home = crate::disk::paths::rimz_home();
    let chain_agents_home =
        skill_chain.and_then(|chain| chain.library.parent().map(Path::to_path_buf));
    let env_agents_home = env_path("RIMZ_AGENTS_HOME");

    let login_accounts = login_rimz_home.as_ref().map(|home| home.join("accounts"));
    let process_accounts = process_rimz_home.join("accounts");
    let credential_home = super::session::credential_home(login_env);
    let view_home = super::session::view_home(login_env);

    let resolve_all = |paths: Vec<Option<PathBuf>>| -> Vec<PathBuf> {
        paths
            .into_iter()
            .flatten()
            .map(|path| resolve_anchor(&path))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };

    ProtectedAnchors {
        broad: resolve_all(vec![
            home,
            dot_agents,
            login_rimz_home,
            Some(process_rimz_home),
            chain_agents_home,
            env_agents_home,
        ]),
        secret: resolve_all(vec![
            login_accounts,
            Some(process_accounts),
            credential_home,
            view_home,
        ]),
    }
}

fn resolve_anchor(path: &Path) -> PathBuf {
    match crate::disk::paths::canonicalize_existing_prefix(path) {
        Ok(Some(resolved)) => resolved,
        _ => lexical_absolute(path),
    }
}

fn apply_file_dirs<'a>(
    object: &mut Map<String, Value>,
    action: &str,
    dirs: impl IntoIterator<Item = &'a Path>,
    canonicalize: bool,
) -> Result<(), String> {
    let rules: Vec<String> = dirs
        .into_iter()
        .map(|dir| {
            let path = if canonicalize {
                dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
            } else {
                dir.to_path_buf()
            };
            format!("{action}({})", path.display())
        })
        .collect();
    if rules.is_empty() {
        return Ok(());
    }
    union_settings_array(object, "permissions", "allow", rules)
}

/// Union `command(<prefix>)` allow rules for the shared routine RimZ prefixes into the launch's
/// one settings document.
pub(super) fn apply_routine_rimz(object: &mut Map<String, Value>) -> Result<(), String> {
    let allow = crate::agents::ROUTINE_RIMZ_PREFIXES
        .iter()
        .map(|prefix| format!("command({prefix})"));
    union_settings_array(object, "permissions", "allow", allow)
}

/// Union the allow rule for RimZ's plugin MCP server into the launch's one settings document.
pub(super) fn allow_mcp_server(
    (cwd, artifact_dir): (&Path, &Path),
    extra_args: &mut Vec<String>,
    artifact: &mut Option<LaunchSettingsArtifact>,
) -> Result<(), LaunchSettingsErr> {
    *artifact = merge_settings(
        cwd,
        artifact_dir,
        extra_args,
        artifact.as_ref(),
        false,
        |object| union_settings_array(object, "permissions", "allow", [super::mcp_allow_rule()]),
    )?;
    Ok(())
}
