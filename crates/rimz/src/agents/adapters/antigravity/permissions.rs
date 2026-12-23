use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::capabilities::LaunchSettingsRequest;
use crate::agents::launch_settings::{merge_settings, union_settings_array};
use crate::agents::skills::{LaunchSettingsArtifact, LaunchSettingsErr};
use crate::config::ToolRule;

use super::folder_trust::canonical;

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

fn is_hostname(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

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

pub(super) fn configure_launch_settings(
    request: &LaunchSettingsRequest<'_>,
    (cwd, artifact_dir): (&Path, &Path),
    extra_args: &mut Vec<String>,
    artifact: &mut Option<LaunchSettingsArtifact>,
) -> Result<(), LaunchSettingsErr> {
    let ask = take_ask_pin(&super::ASK_SETTINGS, extra_args);
    *artifact = merge_settings(
        cwd,
        artifact_dir,
        extra_args,
        artifact.as_ref(),
        false,
        |object| {
            apply_modes(object, ask);
            apply_tool_rules(object, request.allowed_tools)?;
            if request.routine_rimz_dirs.is_some() {
                apply_routine_rimz(object)?;
            }
            super::folder_trust::apply_bridge(request.login_env, cwd, object)?;
            apply_dirs(
                object,
                "write_file",
                request.notes_dirs.iter().map(|dir| canonical(dir)),
            )?;
            if let Some(roots) = request.permission_roots {
                apply_dirs(object, "write_file", roots.iter().map(|dir| canonical(dir)))?;
                if let Some(common_dir) = crate::worktree::common_git_dir(cwd) {
                    apply_dirs(object, "read_file", [canonical(&common_dir)])?;
                }
                let skill_dirs =
                    skill_read_dirs(request.login_env, request.skill_home, request.skill_chain);
                apply_dirs(object, "read_file", skill_dirs)?;
            }
            Ok(())
        },
    )?;
    Ok(())
}

fn take_ask_pin(ask_pin: &[&str], extra_args: &mut Vec<String>) -> bool {
    let Some(start) = extra_args
        .windows(ask_pin.len())
        .position(|args| args.iter().map(String::as_str).eq(ask_pin.iter().copied()))
    else {
        return false;
    };
    extra_args.drain(start..start + ask_pin.len());
    true
}

fn apply_modes(object: &mut Map<String, Value>, ask: bool) {
    if ask {
        object.insert("agentMode".to_owned(), Value::from(""));
    }
    object.insert("queuedMessages".to_owned(), Value::from("queue"));
}

fn apply_tool_rules(object: &mut Map<String, Value>, rules: &[ToolRule]) -> Result<(), String> {
    let allow: Vec<String> = rules.iter().filter_map(translate).collect();
    if allow.is_empty() {
        return Ok(());
    }
    union_settings_array(object, "permissions", "allow", allow).map_err(|reason| {
        format!("{reason}; correct that key, or remove the definition's allowed-tools list")
    })
}

fn skill_read_dirs(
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
    broad: Vec<PathBuf>,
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

fn broad_parent_anchors(
    login_env: &BTreeMap<String, String>,
    skill_chain: Option<&crate::agents::skills::SkillChain>,
) -> ProtectedAnchors {
    let home = super::session::env_path(login_env, "HOME");
    let dot_agents = home.as_ref().map(|home| home.join(".agents"));
    let rimz_env = super::session::env_path(login_env, "RIMZ_HOME");
    let login_rimz_home = (rimz_env.is_some() || home.is_some()).then(|| {
        crate::disk::paths::rimz_home_from(rimz_env.as_deref(), home.as_deref(), Path::new(""))
    });
    let process_rimz_home = crate::disk::paths::rimz_home();
    let chain_agents_home =
        skill_chain.and_then(|chain| chain.library.parent().map(Path::to_path_buf));
    let env_agents_home = super::session::env_path(login_env, "RIMZ_AGENTS_HOME");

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

pub(super) fn apply_dirs(
    object: &mut Map<String, Value>,
    action: &str,
    dirs: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), String> {
    let rules: Vec<String> = dirs
        .into_iter()
        .map(|dir| format!("{action}({})", dir.as_ref().display()))
        .collect();
    if rules.is_empty() {
        return Ok(());
    }
    union_settings_array(object, "permissions", "allow", rules)
}

fn apply_routine_rimz(object: &mut Map<String, Value>) -> Result<(), String> {
    let allow = crate::agents::ROUTINE_RIMZ_PREFIXES
        .iter()
        .map(|prefix| format!("command({prefix})"));
    union_settings_array(object, "permissions", "allow", allow)
}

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
