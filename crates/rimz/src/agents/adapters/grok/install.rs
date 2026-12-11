//! Additive global Grok Build hook, reversible `[ui.status_line]`, and
//! reversible `[mcp_servers.rimz]` installation, refused while Grok's managed
//! policy keeps the hooks from running or when the installed `grok` binary is
//! older than the 2.0.0 unified floor.

mod mcp;
mod statusline;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::agents::capabilities::LaunchCapability;
#[cfg(test)]
use crate::agents::hook_types::HookEventSpec;
use crate::agents::managed_json_hooks::{ManagedJsonHookSpec, SyncEncoding};
use crate::agents::managed_source::{ManagedIntegration, ManagedSource};
use crate::agents::settings_json::{self, PendingWrite};
use crate::agents::{
    AgentErr, AgentSpec, HookInstallFilePreview, HookInstallPreview, HookInstallReport,
    HookPreflightErr, HookUninstallReport, Result, ShippedMcpServer, ShippedMcpState,
    StatusLineChange, provider_file, read_optional_file,
};

use super::super::install_report::report_files;
use super::{
    GROK_HOOKS, RIMZ_HOOK_COMMAND, RIMZ_HOOK_MARKER, RIMZ_STATUS_LINE_MARKER, STATUS_LINE_COMMAND,
};
use mcp::OwnedTomlMcpServer;
use statusline::{OwnedTomlStatusLine, StateChange};

const AGENT: &str = "grok";

static SPEC: ManagedJsonHookSpec = ManagedJsonHookSpec {
    agent: AGENT,
    catalog: GROK_HOOKS,
    command: RIMZ_HOOK_COMMAND,
    legacy_command_marker: RIMZ_HOOK_MARKER,
    timeout: 4,
    sync: SyncEncoding::None,
    status_lines: &[],
    retired_status_lines: &[],
};

const STATUS_LINE: OwnedTomlStatusLine = OwnedTomlStatusLine {
    command: STATUS_LINE_COMMAND,
    marker: RIMZ_STATUS_LINE_MARKER,
};

const MCP_SERVER: OwnedTomlMcpServer = OwnedTomlMcpServer;

pub(super) static MANAGED_SOURCE: ManagedSource =
    ManagedSource::json(&SPEC, super::paths::hooks_path);

#[cfg(test)]
pub(super) fn catalog() -> &'static [HookEventSpec] {
    GROK_HOOKS
}

struct Paths {
    hooks: PathBuf,
    config: PathBuf,
    state: PathBuf,
    mcp_state: PathBuf,
}

fn resolve_paths(env: &BTreeMap<String, String>) -> Result<Paths> {
    let hooks = super::paths::hooks_path(env)?;
    let config = super::paths::config_path(env)?;
    let rimz_home = crate::disk::paths::rimz_home();
    let state = super::paths::statusline_record_path(&config, env, &rimz_home)?;
    let mcp_state = super::paths::mcp_record_path(&config, env, &rimz_home)?;
    Ok(Paths {
        hooks,
        config,
        state,
        mcp_state,
    })
}

struct ConfigPlan {
    original_text: Option<String>,
    write: Option<String>,
    statusline_state: StateChange,
    statusline_change: Option<StatusLineChange>,
    mcp_state: StateChange,
}

fn plan_config(paths: &Paths) -> Result<ConfigPlan> {
    let original_text = read_optional_file(AGENT, &paths.config)?;
    let mut doc = statusline::parse_doc(&paths.config, original_text.as_deref().unwrap_or(""))?;
    let sl = STATUS_LINE.plan_in_doc(&paths.config, &paths.state, &mut doc)?;
    let mcp = MCP_SERVER.plan_in_doc(&paths.config, &paths.mcp_state, &mut doc)?;
    let write = (sl.changed || mcp.changed).then(|| doc.to_string());
    Ok(ConfigPlan {
        original_text,
        write,
        statusline_state: sl.state,
        statusline_change: sl.change,
        mcp_state: mcp.state,
    })
}

pub(super) struct GrokManagedIntegration;

impl ManagedIntegration for GrokManagedIntegration {
    fn install(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        refuse_install(env)?;
        let paths = resolve_paths(env)?;
        let hooks_original = settings_json::read_optional_bytes(AGENT, &paths.hooks)?;
        let hooks_preview = MANAGED_SOURCE.preview_at(&paths.hooks)?;
        let Some(hook_candidate) = hooks_preview
            .files
            .first()
            .map(|file| file.candidate.as_str())
        else {
            return Err(AgentErr::Install {
                agent: AGENT,
                reason: "managed hook preview produced no candidate".to_owned(),
            });
        };
        let config = plan_config(&paths)?;
        let state_existed = paths.state.exists();
        let mcp_state_existed = paths.mcp_state.exists();
        statusline::apply_state(&paths.state, &config.statusline_state)?;
        statusline::apply_state(&paths.mcp_state, &config.mcp_state)?;
        settings_json::commit_pair(
            AGENT,
            PendingWrite::optional(&paths.config, config.write.as_deref()),
            PendingWrite::required(&paths.hooks, hook_candidate),
            config.original_text.as_deref().map(str::as_bytes),
            hooks_original.as_deref(),
        )?;
        let mut files = vec![
            (paths.hooks.as_path(), hooks_original.is_some()),
            (paths.config.as_path(), config.original_text.is_some()),
        ];
        if !matches!(config.statusline_state, StateChange::Keep) {
            files.push((paths.state.as_path(), state_existed));
        }
        if !matches!(config.mcp_state, StateChange::Keep) {
            files.push((paths.mcp_state.as_path(), mcp_state_existed));
        }
        Ok(HookInstallReport {
            plugin_dir: None,
            agent: AGENT,
            files: report_files(files),
            installed_events: hooks_preview.planned_events,
        })
    }

    fn preview(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        refuse_install(env)?;
        let paths = resolve_paths(env)?;
        let mut preview = MANAGED_SOURCE.preview_at(&paths.hooks)?;
        let config = plan_config(&paths)?;
        let config_existed = config.original_text.is_some();
        preview.files.push(HookInstallFilePreview {
            path: paths.config,
            existed: config_existed,
            candidate: config
                .write
                .or_else(|| config.original_text.clone())
                .unwrap_or_default(),
            original: config.original_text,
        });
        preview.files.extend(statusline::state_preview(
            &paths.state,
            &config.statusline_state,
        )?);
        preview.files.extend(statusline::state_preview(
            &paths.mcp_state,
            &config.mcp_state,
        )?);
        preview.status_line_change = config.statusline_change;
        Ok(preview)
    }

    fn uninstall(&self, env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        let paths = resolve_paths(env)?;
        let config_changed = if let Some(original_text) = read_optional_file(AGENT, &paths.config)?
        {
            let mut doc = statusline::parse_doc(&paths.config, &original_text)?;
            let sl_strip = STATUS_LINE.prepare_strip(&paths.config, &paths.state, &doc)?;
            let mcp_strip = MCP_SERVER.prepare_strip(&paths.config, &paths.mcp_state, &doc)?;
            let changed = STATUS_LINE.apply_strip(&mut doc, sl_strip)
                | MCP_SERVER.apply_strip(&mut doc, mcp_strip);
            if changed {
                provider_file::write_bytes(&paths.config, doc.to_string().as_bytes())?;
            }
            changed
        } else {
            false
        };
        let state_removed = if paths.state.exists() {
            statusline::remove_state(&paths.state)?;
            true
        } else {
            false
        };
        let mcp_state_removed = if paths.mcp_state.exists() {
            statusline::remove_state(&paths.mcp_state)?;
            true
        } else {
            false
        };
        let hooks_existed = paths.hooks.exists();
        let hooks_report = MANAGED_SOURCE.uninstall_from(&paths.hooks)?;
        let mut files = Vec::new();
        if hooks_existed {
            files.push((paths.hooks.as_path(), true));
        }
        if config_changed {
            files.push((paths.config.as_path(), true));
        }
        if state_removed {
            files.push((paths.state.as_path(), true));
        }
        if mcp_state_removed {
            files.push((paths.mcp_state.as_path(), true));
        }
        Ok(HookUninstallReport {
            agent: AGENT,
            files: report_files(files),
            removed_events: hooks_report.removed_events,
        })
    }

    fn installed(&self, env: &BTreeMap<String, String>) -> bool {
        let (Ok(hooks), Ok(config)) = (
            super::paths::hooks_path(env),
            super::paths::config_path(env),
        ) else {
            return false;
        };
        MANAGED_SOURCE.installed_at(&hooks)
            && STATUS_LINE.installed_or_satisfied_at(&config)
            && MCP_SERVER.installed_at(&config)
    }

    fn managed_artifacts_present(&self, env: &BTreeMap<String, String>) -> bool {
        let hooks_present = super::paths::hooks_path(env)
            .is_ok_and(|hooks| MANAGED_SOURCE.managed_artifacts_at(&hooks));
        let config_present = super::paths::config_path(env).is_ok_and(|config| {
            STATUS_LINE.artifact_at(&config) || MCP_SERVER.artifact_at(&config)
        });
        hooks_present || config_present
    }

    fn outdated_files(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        if self.install_blocker(env).is_some() {
            return Vec::new();
        }
        let mut files = super::paths::hooks_path(env)
            .map(|hooks| MANAGED_SOURCE.outdated_files_at(&hooks))
            .unwrap_or_default();
        if let Ok(config) = super::paths::config_path(env)
            && (STATUS_LINE.outdated_at(&config)
                || MCP_SERVER.outdated_at(&config)
                || (self.managed_artifacts_present(env)
                    && MCP_SERVER.shipped_state_at(&config) == ShippedMcpState::Missing))
        {
            files.push(config);
        }
        files
    }

    fn shipped_mcp_server(&self, env: &BTreeMap<String, String>) -> Option<ShippedMcpServer> {
        let config = super::paths::config_path(env).ok()?;
        let state = MCP_SERVER.shipped_state_at(&config);
        Some(ShippedMcpServer {
            name: crate::mcp::catalog::SERVER_NAME,
            config,
            state,
        })
    }

    fn wiring_input_paths(
        &self,
        descriptor: &AgentSpec,
        env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        MANAGED_SOURCE.wiring_input_paths(descriptor, env)
    }

    fn install_blocker(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        policy_blocker(login_env)
            .map(|reason| format!("{reason}; {POLICY_FIX}"))
            .or_else(|| version_blocker(login_env))
    }

    fn hooks_disabled(&self, env: &BTreeMap<String, String>) -> Option<HookPreflightErr> {
        policy_blocker(env).map(|reason| HookPreflightErr::HooksDisabled {
            reason,
            fix: POLICY_FIX.to_owned(),
        })
    }

    fn wrapped_status_line_command(&self, env: &BTreeMap<String, String>) -> Option<String> {
        STATUS_LINE.wrapped_command_at(&resolve_paths(env).ok()?.state)
    }
}

fn refuse_install(env: &BTreeMap<String, String>) -> Result<()> {
    match GrokManagedIntegration.install_blocker(env) {
        Some(reason) => Err(AgentErr::Install {
            agent: "grok",
            reason,
        }),
        None => Ok(()),
    }
}

fn version_blocker(login_env: &BTreeMap<String, String>) -> Option<String> {
    let binary = super::paths::locate_binary(login_env)?;
    version_blocker_at(&binary)
}

fn version_blocker_at(path: &Path) -> Option<String> {
    let agent = crate::agents::find_definition("grok")?;
    crate::agents::version::check_launch_version_floor(agent, path)
        .err()
        .map(|error| error.to_string())
}

const POLICY_FIX: &str = "an administrator adds `rimz hooks feed --source grok` as command hooks in /etc/grok/managed_config.toml or /etc/grok/requirements.toml";
const POLICY_KEYS: [&str; 2] = ["allowManagedHooksOnly", "allow_managed_hooks_only"];
const POLICY_FILES: [&str; 2] = ["managed_config.toml", "requirements.toml"];
const SYSTEM_DIR: &str = "/etc/grok";
#[cfg(target_os = "macos")]
const CLAUDE_MANAGED_SETTINGS: &str =
    "/Library/Application Support/ClaudeCode/managed-settings.json";
#[cfg(not(target_os = "macos"))]
const CLAUDE_MANAGED_SETTINGS: &str = "/etc/claude-code/managed-settings.json";

fn policy_blocker(login_env: &BTreeMap<String, String>) -> Option<String> {
    policy_blocker_for_env(
        &machine_path(SYSTEM_DIR),
        login_env,
        &machine_path(CLAUDE_MANAGED_SETTINGS),
    )
}

fn policy_blocker_for_env(
    system: &Path,
    login_env: &BTreeMap<String, String>,
    claude: &Path,
) -> Option<String> {
    policy_blocker_at(
        system,
        super::GrokAdapter.config_home(login_env).as_deref(),
        claude,
    )
}

/// A machine-wide policy path. Test builds re-root it under
/// `RIMZ_TEST_GROK_POLICY_ROOT` so the suite never reads the host's own
/// policy; a shipped binary has no override for the managed-hooks pin.
fn machine_path(path: &str) -> PathBuf {
    #[cfg(feature = "testkit")]
    if let Some(root) =
        crate::utils::env::var_os("RIMZ_TEST_GROK_POLICY_ROOT").filter(|value| !value.is_empty())
    {
        return Path::new(&root).join(path.trim_start_matches('/'));
    }
    PathBuf::from(path)
}

/// Why RimZ's Grok hooks will not run: a policy layer pins Grok to managed
/// hooks only, and no system layer carries RimZ's handler. Mirrors upstream's
/// layer read: an unreadable or unparseable layer is skipped, while a
/// non-bool value or both spellings disagreeing engage the pin. A signed user
/// `requirements.toml` handler and macOS MDM policy are not read.
fn policy_blocker_at(system: &Path, user: Option<&Path>, claude: &Path) -> Option<String> {
    let toml_layers = [Some(system), user]
        .into_iter()
        .flatten()
        .flat_map(|dir| POLICY_FILES.map(|name| dir.join(name)))
        .filter_map(|path| Some((read_toml_layer(&path)?, path)));
    let claude_layer = std::fs::read_to_string(claude)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .map(|layer| (layer, claude.to_path_buf()));
    let (_, source) = toml_layers
        .chain(claude_layer)
        .find(|(layer, _)| pins_managed_hooks(layer))?;
    let handler_survives = POLICY_FILES
        .iter()
        .filter_map(|name| read_toml_layer(&system.join(name)))
        .any(|layer| layer.get("hooks").is_some_and(carries_rimz_handler));
    (!handler_survives).then(|| {
        format!(
            "Grok's managed policy (`allow_managed_hooks_only`) is engaged by {}, so RimZ's Grok hooks will not run",
            source.display()
        )
    })
}

fn read_toml_layer(path: &Path) -> Option<serde_json::Value> {
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    serde_json::to_value(table).ok()
}

fn pins_managed_hooks(layer: &serde_json::Value) -> bool {
    let mut values = POLICY_KEYS.iter().filter_map(|key| layer.get(key));
    let Some(first) = values.next() else {
        return false;
    };
    values.any(|value| value != first) || first.as_bool() != Some(false)
}

fn carries_rimz_handler(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(carries_rimz_handler),
        serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
            (key == "command" && value.as_str().is_some_and(|c| c.contains(RIMZ_HOOK_MARKER)))
                || carries_rimz_handler(value)
        }),
        _ => false,
    }
}

#[cfg(test)]
#[path = "tests/install.rs"]
mod tests;
