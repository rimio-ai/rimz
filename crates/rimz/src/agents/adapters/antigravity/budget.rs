//! Antigravity's per-turn non-rule customization token budget (`agy` 1.5.21).
//!
//! `agy` caps non-rule customizations (enabled plugins, skills, workflows, non-hidden custom
//! agents, and MCP tools) at 20,000 estimated tokens (`bytes.len().div_ceil(3)`). When the
//! combined load exceeds 20,000 tokens, `agy` truncates items largest-first and records dropped
//! MCP tools in `disabledTools` (`tool <name> is not enabled for server <server>`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agents::{CustomizationBudget, jsonc};

pub(super) const LIMIT_TOKENS: usize = 20_000;
pub(super) const WARN_TOKENS: usize = 16_000;

/// Roots `agy` scans for non-rule customizations.
pub(super) struct Roots<'a> {
    pub config: &'a Path,
    pub app_data: Option<&'a Path>,
    pub gemini: Option<&'a Path>,
    pub workspace: Option<&'a Path>,
}

struct EnabledPlugin {
    dir_name: String,
    dir: PathBuf,
}

#[derive(Default)]
struct Frontmatter {
    name: Option<String>,
    description: String,
    hidden: bool,
    disabled: bool,
    disable_model_invocation: bool,
}

#[derive(Default)]
struct ServerConfig {
    disabled: bool,
    tool_eager: BTreeMap<String, bool>,
    disabled_tools: BTreeSet<String>,
}

fn estimate_tokens(byte_len: usize) -> usize {
    byte_len.div_ceil(3)
}

pub(super) fn estimate(roots: &Roots<'_>) -> CustomizationBudget {
    let disabled_plugins = disabled_plugin_names(&roots.config.join("config.json"));
    let plugins = discover_plugins(roots, &disabled_plugins);

    let mut total = 0usize;
    for plugin in &plugins {
        total = total.saturating_add(plugin_manifest_tokens(plugin));
    }
    total = total.saturating_add(skills_tokens(roots, &plugins));
    total = total.saturating_add(workflows_tokens(roots, &plugins));
    let (agent_tokens, unhidden_rimz_agents) = agents_tokens(roots, &plugins);
    total = total.saturating_add(agent_tokens);
    total = total.saturating_add(mcp_tools_tokens(roots, &plugins));

    CustomizationBudget {
        estimated_tokens: total,
        warn_tokens: WARN_TOKENS,
        limit_tokens: LIMIT_TOKENS,
        unhidden_rimz_agents,
    }
}

pub(super) fn disabled_plugin_names(config_json: &Path) -> BTreeSet<String> {
    let Ok(bytes) = std::fs::read(config_json) else {
        return BTreeSet::new();
    };
    let Ok(root) = jsonc::from_slice::<Value>(&bytes) else {
        return BTreeSet::new();
    };
    let Some(plugins) = root.get("plugins").and_then(Value::as_object) else {
        return BTreeSet::new();
    };
    plugins
        .iter()
        .filter(|(_, entry)| entry.get("enabled") == Some(&Value::Bool(false)))
        .map(|(name, _)| name.clone())
        .collect()
}

fn discover_plugins(roots: &Roots<'_>, disabled: &BTreeSet<String>) -> Vec<EnabledPlugin> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut plugin_roots = vec![roots.config.join("plugins")];
    if let Some(ws) = roots.workspace {
        plugin_roots.push(ws.join(".agents/plugins"));
    }
    for plugin_root in plugin_roots {
        for (dir_name, path) in sorted_entries(&plugin_root) {
            if disabled.contains(&dir_name) || !is_dir(&path) || !seen.insert(dir_name.clone()) {
                continue;
            }
            out.push(EnabledPlugin {
                dir_name,
                dir: path,
            });
        }
    }
    out
}

fn plugin_manifest_tokens(plugin: &EnabledPlugin) -> usize {
    let Ok(bytes) = std::fs::read(plugin.dir.join("plugin.json")) else {
        return 0;
    };
    let Ok(Value::Object(manifest)) = jsonc::from_slice::<Value>(&bytes) else {
        return 0;
    };
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(&plugin.dir_name);
    let description = manifest
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    estimate_tokens(name.len() + description.len())
}

fn skills_tokens(roots: &Roots<'_>, plugins: &[EnabledPlugin]) -> usize {
    let mut skill_roots = Vec::new();
    if let Some(app_data) = roots.app_data {
        skill_roots.push(app_data.join("skills"));
    }
    skill_roots.push(roots.config.join("skills"));
    if let Some(gemini) = roots.gemini {
        skill_roots.push(gemini.join("skills"));
    }
    for plugin in plugins {
        skill_roots.push(plugin.dir.join("skills"));
    }
    if let Some(ws) = roots.workspace {
        for rel in [
            ".agents/skills",
            ".agent/skills",
            "_agents/skills",
            "_agent/skills",
        ] {
            skill_roots.push(ws.join(rel));
        }
    }

    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for root in skill_roots {
        for (dir_name, dir_path) in sorted_entries(&root) {
            if !is_dir(&dir_path) {
                continue;
            }
            let skill_md = dir_path.join("SKILL.md");
            let Some(bytes) = read_regular(&skill_md) else {
                continue;
            };
            let fm = parse_frontmatter(&bytes).unwrap_or_default();
            let name = fm.name.filter(|name| !name.is_empty()).unwrap_or(dir_name);
            if !seen.insert(name.clone()) || fm.disable_model_invocation {
                continue;
            }
            let byte_len = skill_md.as_os_str().len() + name.len() + fm.description.len();
            total = total.saturating_add(estimate_tokens(byte_len));
        }
    }
    total
}

fn workflows_tokens(roots: &Roots<'_>, plugins: &[EnabledPlugin]) -> usize {
    let mut workflow_roots = vec![roots.config.join("workflows")];
    if let Some(gemini) = roots.gemini {
        workflow_roots.push(gemini.join("workflows"));
    }
    for plugin in plugins {
        workflow_roots.push(plugin.dir.join("workflows"));
    }
    if let Some(ws) = roots.workspace {
        workflow_roots.push(ws.join(".agents/workflows"));
    }

    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for root in workflow_roots {
        for (file_name, path) in sorted_entries(&root) {
            let Some(stem) = file_name.strip_suffix(".md") else {
                continue;
            };
            let Some(bytes) = read_regular(&path) else {
                continue;
            };
            let fm = parse_frontmatter(&bytes).unwrap_or_default();
            let name = fm
                .name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| stem.to_owned());
            if !seen.insert(name.clone()) || fm.disabled {
                continue;
            }
            total = total.saturating_add(estimate_tokens(name.len() + fm.description.len()));
        }
    }
    total
}

fn agents_tokens(roots: &Roots<'_>, plugins: &[EnabledPlugin]) -> (usize, usize) {
    let mut agent_roots: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(ws) = roots.workspace {
        agent_roots.push((ws.join(".agents/agents"), false));
    }
    agent_roots.push((roots.config.join("agents"), false));
    for plugin in plugins {
        let is_rimz = plugin.dir_name == super::install::PLUGIN_NAME;
        agent_roots.push((plugin.dir.join("agents"), is_rimz));
    }

    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    let mut unhidden_rimz_agents = 0usize;
    for (root, is_rimz_plugin) in agent_roots {
        for (file_name, path) in sorted_entries(&root) {
            let Some(stem) = file_name.strip_suffix(".md") else {
                continue;
            };
            let Some(bytes) = read_regular(&path) else {
                continue;
            };
            let fm = parse_frontmatter(&bytes).unwrap_or_default();
            let name = fm
                .name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| stem.to_owned());
            if !seen.insert(name.clone()) || fm.hidden {
                continue;
            }
            if is_rimz_plugin && file_name.starts_with("rimz-") {
                unhidden_rimz_agents += 1;
            }
            let byte_len = name.len() + fm.description.len() + path.as_os_str().len();
            total = total.saturating_add(estimate_tokens(byte_len));
        }
    }
    (total, unhidden_rimz_agents)
}

fn mcp_tools_tokens(roots: &Roots<'_>, plugins: &[EnabledPlugin]) -> usize {
    let Some(app_data) = roots.app_data else {
        return 0;
    };
    let mut servers = BTreeMap::<String, ServerConfig>::new();
    collect_mcp_config(&roots.config.join("mcp_config.json"), None, &mut servers);
    if let Some(ws) = roots.workspace {
        collect_mcp_config(&ws.join(".agents/mcp_config.json"), None, &mut servers);
    }
    for plugin in plugins {
        collect_mcp_config(
            &plugin.dir.join("mcp_config.json"),
            Some(&plugin.dir_name),
            &mut servers,
        );
    }

    let mcp_cache_root = app_data.join("mcp");
    let mut total = 0usize;
    for (server_key, cfg) in &servers {
        if cfg.disabled {
            continue;
        }
        let server_dir = mcp_cache_root.join(server_key);
        for (file_name, path) in sorted_entries(&server_dir) {
            let Some(stem) = file_name.strip_suffix(".json") else {
                continue;
            };
            let Some(bytes) = read_regular(&path) else {
                continue;
            };
            let Ok(Value::Object(tool)) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let tool_name = tool
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(stem);
            if cfg.disabled_tools.contains(tool_name) {
                continue;
            }
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            // `agy` drops `_meta["antigravity/alwaysLoad"]` when writing `<tool>.json` to its
            // disk cache, and profile `:always` marks apply per launch rather than on disk, so
            // static estimation counts a tool eager only when `mcp_config.json` sets
            // `tools.<tool>.eager: true`.
            let eager = cfg.tool_eager.get(tool_name).copied().unwrap_or(false);
            let params_len = if eager {
                tool.get("parameters")
                    .or_else(|| tool.get("inputSchema"))
                    .and_then(|schema| serde_json::to_string(schema).ok())
                    .map_or(0, |compact| compact.len())
            } else {
                0
            };
            // Matches `agy` formatting `"<name>\n<description>\n<compact_params_json>"`.
            let byte_len = tool_name.len() + 1 + description.len() + 1 + params_len;
            total = total.saturating_add(estimate_tokens(byte_len));
        }
    }
    total
}

fn collect_mcp_config(
    path: &Path,
    plugin_prefix: Option<&str>,
    servers: &mut BTreeMap<String, ServerConfig>,
) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let Ok(root) = jsonc::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(entries) = root.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    for (raw_name, raw_cfg) in entries {
        let Some(obj) = raw_cfg.as_object() else {
            continue;
        };
        let key = match plugin_prefix {
            Some(prefix) => format!("{prefix}_{raw_name}"),
            None => raw_name.clone(),
        };
        let entry = servers.entry(key).or_default();
        entry.disabled = obj.get("disabled") == Some(&Value::Bool(true))
            || obj.get("enabled") == Some(&Value::Bool(false));
        if let Some(tools) = obj.get("tools").and_then(Value::as_object) {
            for (tool_name, tool_cfg) in tools {
                let Some(tool_obj) = tool_cfg.as_object() else {
                    continue;
                };
                if let Some(eager) = tool_obj.get("eager").and_then(Value::as_bool) {
                    entry.tool_eager.insert(tool_name.clone(), eager);
                }
                if tool_obj.get("disabled") == Some(&Value::Bool(true))
                    || tool_obj.get("enabled") == Some(&Value::Bool(false))
                {
                    entry.disabled_tools.insert(tool_name.clone());
                } else {
                    entry.disabled_tools.remove(tool_name);
                }
            }
        }
    }
}

fn sorted_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name, entry.path()))
        })
        .collect();
    out.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    out
}

fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn read_regular(path: &Path) -> Option<Vec<u8>> {
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_file())
        .then(|| std::fs::read(path).ok())
        .flatten()
}

fn parse_frontmatter(bytes: &[u8]) -> Option<Frontmatter> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    let body = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let head = body
        .split_once("\n---\n")
        .or_else(|| body.split_once("\n---\r\n"))
        .map(|(head, _)| head)
        .or_else(|| body.strip_suffix("\n---"))?;

    let lines: Vec<&str> = head
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut fm = Frontmatter::default();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(' ')
            || line.starts_with('\t')
        {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        let scalar = if matches!(val, "" | ">" | ">-" | "|" | "|-") {
            let joiner = if val.starts_with('|') { "\n" } else { " " };
            let mut parts = Vec::new();
            while index < lines.len()
                && (lines[index].starts_with(' ') || lines[index].starts_with('\t'))
            {
                parts.push(lines[index].trim());
                index += 1;
            }
            parts.join(joiner)
        } else {
            unquote_yaml_scalar(val)
        };
        match key {
            "name" => fm.name = Some(scalar),
            "description" => fm.description = scalar,
            "hidden" => fm.hidden = scalar.eq_ignore_ascii_case("true"),
            "disabled" => fm.disabled = scalar.eq_ignore_ascii_case("true"),
            "disable-model-invocation" | "disable_model_invocation" => {
                fm.disable_model_invocation = scalar.eq_ignore_ascii_case("true");
            }
            _ => {}
        }
    }
    Some(fm)
}

fn unquote_yaml_scalar(val: &str) -> String {
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        let inner = &val[1..val.len() - 1];
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
        let inner = &val[1..val.len() - 1];
        return inner.replace("''", "'");
    }
    val.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn estimate_counts_active_surfaces_and_skips_hidden_or_disabled_entries() {
        let root = tempfile::tempdir().unwrap();
        let gemini = root.path().join(".gemini");
        let config = gemini.join("config");
        let app_data = gemini.join("antigravity-cli");
        let ws = root.path().join("ws");

        std::fs::create_dir_all(config.join("plugins/rimz/agents")).unwrap();
        std::fs::create_dir_all(config.join("plugins/disabled_plug/agents")).unwrap();
        std::fs::write(
            config.join("config.json"),
            json!({"plugins": {"disabled_plug": {"enabled": false}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("plugins/rimz/plugin.json"),
            json!({"name": "rimz", "description": "RimZ session and attention hooks"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("plugins/rimz/mcp_config.json"),
            json!({"mcpServers": {"tools": {"command": "rimz"}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("plugins/disabled_plug/plugin.json"),
            json!({"name": "disabled_plug", "description": "ignored"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("plugins/disabled_plug/agents/loud.md"),
            "---\nname: loud\ndescription: ignored\n---\nBody.\n",
        )
        .unwrap();

        // Hidden RimZ agent costs 0; unhidden legacy RimZ agent is counted and flagged.
        std::fs::write(
            config.join("plugins/rimz/agents/rimz-hidden-111111111111.md"),
            "---\nname: rimz-hidden-111111111111\ndescription: \"Written by RimZ\"\nhidden: true\n---\nBody.\n",
        )
        .unwrap();
        let legacy_agent = config.join("plugins/rimz/agents/rimz-legacy-222222222222.md");
        std::fs::write(
            &legacy_agent,
            "---\nname: rimz-legacy-222222222222\ndescription: \"Legacy\"\n---\nBody.\n",
        )
        .unwrap();

        // `app_data/skills` overrides `config/skills` on duplicate `shared`; manual skill is
        // skipped.
        std::fs::create_dir_all(app_data.join("skills/shared")).unwrap();
        let winner_skill = app_data.join("skills/shared/SKILL.md");
        std::fs::write(
            &winner_skill,
            "---\nname: shared\ndescription: >\n  short\n  desc\n---\nBody.\n",
        )
        .unwrap();
        std::fs::create_dir_all(config.join("skills/shared")).unwrap();
        std::fs::write(
            config.join("skills/shared/SKILL.md"),
            format!(
                "---\nname: shared\ndescription: {}\n---\nBody.\n",
                "x".repeat(9_000)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(config.join("skills/manual")).unwrap();
        std::fs::write(
            config.join("skills/manual/SKILL.md"),
            "---\nname: manual\ndescription: ignored\ndisable-model-invocation: true\n---\nBody.\n",
        )
        .unwrap();

        // Enabled vs disabled workflows.
        std::fs::create_dir_all(config.join("workflows")).unwrap();
        std::fs::write(
            config.join("workflows/ship.md"),
            "---\nname: ship\ndescription: deploy\n---\nBody.\n",
        )
        .unwrap();
        std::fs::write(
            config.join("workflows/off.md"),
            "---\nname: off\ndescription: ignored\ndisabled: true\n---\nBody.\n",
        )
        .unwrap();

        // Cached MCP schemas: tools stay lazy unless `mcp_config.json` sets
        // `tools.<tool>.eager: true`.
        std::fs::write(
            config.join("mcp_config.json"),
            json!({
                "mcpServers": {
                    "custom": {
                        "command": "custom-mcp",
                        "tools": {"search": {"eager": true}},
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(app_data.join("mcp/rimz_tools")).unwrap();
        std::fs::create_dir_all(app_data.join("mcp/custom")).unwrap();
        let params = json!({"type": "object", "properties": {"verb": {"type": "string"}}});
        std::fs::write(
            app_data.join("mcp/rimz_tools/lsp.json"),
            json!({
                "name": "lsp",
                "description": "Query LSP",
                "parameters": params,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            app_data.join("mcp/rimz_tools/guide.json"),
            json!({
                "name": "guide",
                "description": "Read guide",
                "parameters": {"type": "object", "properties": {"topic": {"type": "string"}}},
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            app_data.join("mcp/custom/search.json"),
            json!({
                "name": "search",
                "description": "Search docs",
                "parameters": params,
            })
            .to_string(),
        )
        .unwrap();

        let budget = estimate(&Roots {
            config: &config,
            app_data: Some(&app_data),
            gemini: Some(&gemini),
            workspace: Some(&ws),
        });
        assert_eq!(budget.warn_tokens, WARN_TOKENS);
        assert_eq!(budget.limit_tokens, LIMIT_TOKENS);
        assert_eq!(budget.unhidden_rimz_agents, 1);

        let expected = estimate_tokens("rimz".len() + "RimZ session and attention hooks".len())
            + estimate_tokens(winner_skill.as_os_str().len() + "shared".len() + "short desc".len())
            + estimate_tokens("ship".len() + "deploy".len())
            + estimate_tokens(
                "rimz-legacy-222222222222".len() + "Legacy".len() + legacy_agent.as_os_str().len(),
            )
            + estimate_tokens("lsp\nQuery LSP\n".len())
            + estimate_tokens("guide\nRead guide\n".len())
            + estimate_tokens(
                "search\nSearch docs\n".len() + serde_json::to_string(&params).unwrap().len(),
            );
        assert_eq!(budget.estimated_tokens, expected);
    }

    #[test]
    fn manual_first_skill_blocks_later_duplicate_name() {
        let root = tempfile::tempdir().unwrap();
        let gemini = root.path().join(".gemini");
        let config = gemini.join("config");
        let app_data = gemini.join("antigravity-cli");

        std::fs::create_dir_all(app_data.join("skills/dup")).unwrap();
        std::fs::write(
            app_data.join("skills/dup/SKILL.md"),
            "---\nname: dup\ndescription: first manual\ndisable-model-invocation: true\n---\nBody.\n",
        )
        .unwrap();
        std::fs::create_dir_all(config.join("skills/dup")).unwrap();
        std::fs::write(
            config.join("skills/dup/SKILL.md"),
            "---\nname: dup\ndescription: later active\n---\nBody.\n",
        )
        .unwrap();

        let budget = estimate(&Roots {
            config: &config,
            app_data: Some(&app_data),
            gemini: Some(&gemini),
            workspace: None,
        });
        assert_eq!(budget.estimated_tokens, 0);
    }

    #[test]
    fn disabled_first_workflow_blocks_later_duplicate_name() {
        let root = tempfile::tempdir().unwrap();
        let gemini = root.path().join(".gemini");
        let config = gemini.join("config");

        std::fs::create_dir_all(config.join("workflows")).unwrap();
        std::fs::write(
            config.join("workflows/dup.md"),
            "---\nname: dup\ndescription: first disabled\ndisabled: true\n---\nBody.\n",
        )
        .unwrap();
        std::fs::create_dir_all(gemini.join("workflows")).unwrap();
        std::fs::write(
            gemini.join("workflows/dup.md"),
            "---\nname: dup\ndescription: later active\n---\nBody.\n",
        )
        .unwrap();

        let budget = estimate(&Roots {
            config: &config,
            app_data: None,
            gemini: Some(&gemini),
            workspace: None,
        });
        assert_eq!(budget.estimated_tokens, 0);
    }

    #[test]
    fn hidden_first_agent_blocks_later_duplicate_name() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join(".gemini/config");
        let ws = root.path().join("ws");

        std::fs::create_dir_all(ws.join(".agents/agents")).unwrap();
        std::fs::write(
            ws.join(".agents/agents/dup.md"),
            "---\nname: dup\ndescription: first hidden\nhidden: true\n---\nBody.\n",
        )
        .unwrap();
        std::fs::create_dir_all(config.join("agents")).unwrap();
        std::fs::write(
            config.join("agents/dup.md"),
            "---\nname: dup\ndescription: later active\n---\nBody.\n",
        )
        .unwrap();

        let budget = estimate(&Roots {
            config: &config,
            app_data: None,
            gemini: None,
            workspace: Some(&ws),
        });
        assert_eq!(budget.estimated_tokens, 0);
        assert_eq!(budget.unhidden_rimz_agents, 0);
    }
}
