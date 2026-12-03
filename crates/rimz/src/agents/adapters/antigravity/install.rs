//! Antigravity hook plugin and statusline installer.
//!
//! RimZ's hooks live in a plugin directory it owns, `~/.gemini/config/plugins/rimz/`,
//! written as whole embedded files that agy discovers and enables by default
//! (observed on agy 1.5.12). The hook file holds only events with a documented
//! observer-neutral response; `PreToolUse` stays out because an empty or failed
//! reply denies the tool (agy 1.5.14; a late reply is uncaptured). Earlier releases merged
//! the same hook into the global `hooks.json`, which install and uninstall only
//! strip: a hook name loaded from both files runs twice. agy rewrites
//! `settings.json` and drops unknown `statusLine` keys, so the statusline is
//! owned by its command and the displaced original lives in a RimZ-home record.
//! Enablement lives in agy's `config.json`, which RimZ reads and never writes.
//! The plugin also ships RimZ's MCP server (`mcp_config.json`), which agy names `rimz_tools`.
//! RimZ passes its allow rule per launch in `--settings` while `allow-routine-rimz` is on, never
//! saving permission rules in `settings.json`. Earlier releases saved `mcp(rimz_tools/*)` in
//! `settings.json`'s `permissions.allow`, which install and uninstall strip while keeping the
//! user's other rules and leaving a wrong-shaped `permissions` container alone; `outdated_files`
//! reports `settings.json` while that leftover rule is still present.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::agents::{
    AgentErr, AgentSpec, HookInstallFilePreview, HookInstallPreview, HookInstallReport,
    HookPreflightErr, HookUninstallReport, ManagedIntegration, Result, ShippedMcpServer,
    ShippedMcpState, agent_config_path, agent_config_path_in, jsonc, provider_file,
    read_optional_file,
    settings_json::{self, PendingWrite},
};

use super::super::install_report::report_files;
use super::super::owned_statusline::{OwnedStatusLine, StateChange};
use super::{
    ANTIGRAVITY_HOOKS, HOOK_TIMEOUT_SECS, RIMZ_HOOK_MARKER, RIMZ_STATUS_LINE_MARKER,
    STATUS_LINE_COMMAND,
};

const AGENT: &str = "antigravity";
pub(super) const PLUGIN_NAME: &str = "rimz";
const PLUGIN_AUTHOR: &str = "RimZ";
const MANIFEST: &str = "plugin.json";
const PLUGIN_HOOKS: &str = "hooks.json";
const PLUGIN_MCP: &str = "mcp_config.json";
const PLUGIN_MCP_COMMAND: &str = "rimz";
const PLUGIN_MCP_ARGS: [&str; 3] = ["mcp", "serve", "--launch-env"];
const PLUGIN_FILE_NAMES: [&str; 3] = [PLUGIN_HOOKS, PLUGIN_MCP, MANIFEST];
const ENABLE_FIX: &str = "agy plugin enable rimz";
const INSTALL_FIX: &str = "rimz hooks install antigravity";
const STACK_WITH_DEFAULT: &str = "stack_with_default";

const STATUS_LINE: OwnedStatusLine = OwnedStatusLine {
    agent: AGENT,
    command: STATUS_LINE_COMMAND,
    marker: RIMZ_STATUS_LINE_MARKER,
    retained_keys: &[STACK_WITH_DEFAULT],
};

pub(super) static MANAGED_INTEGRATION: AntigravityManagedIntegration =
    AntigravityManagedIntegration {
        #[cfg(test)]
        paths: None,
    };

/// The files the installer resolves from the process home. The plugin
/// directory and agy's `config.json` sit beside the global hooks file, so
/// the `RIMZ_ANTIGRAVITY_HOOKS` override moves all three.
#[derive(Clone, Debug)]
pub(super) struct Paths {
    pub(super) hooks: PathBuf,
    pub(super) settings: PathBuf,
    pub(super) state: PathBuf,
}

impl Paths {
    fn plugin(&self) -> PathBuf {
        self.hooks.with_file_name("plugins").join(PLUGIN_NAME)
    }

    fn config(&self) -> PathBuf {
        self.hooks.with_file_name("config.json")
    }
}

pub(super) struct AntigravityManagedIntegration {
    #[cfg(test)]
    paths: Option<Paths>,
}

impl AntigravityManagedIntegration {
    #[cfg(test)]
    pub(super) fn at(paths: Paths) -> Self {
        Self { paths: Some(paths) }
    }

    /// The plugin and agy's `config.json` are one copy under `HOME` for every account. A standalone
    /// account keeps its own `settings.json`, and so its own displaced statusline.
    fn paths(&self, login_env: &BTreeMap<String, String>) -> Result<Paths> {
        #[cfg(test)]
        if let Some(paths) = &self.paths {
            return Ok(paths.clone());
        }
        Ok(Paths {
            hooks: hooks_path()?,
            settings: settings_path(login_env)?,
            state: match super::session::mounted_view(login_env) {
                Some((account, _)) => account.join("rimz-statusline.json"),
                None => crate::disk::paths::rimz_home().join("antigravity-statusline.json"),
            },
        })
    }
}

impl ManagedIntegration for AntigravityManagedIntegration {
    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        self.paths(login_env)
            .map(|paths| outdated_files(&paths))
            .unwrap_or_default()
    }

    fn install(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        install(&self.paths(login_env)?)
    }

    fn preview(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        preview(&self.paths(login_env)?)
    }

    fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        uninstall(
            &self.paths(login_env)?,
            super::session::mounted_view(login_env).is_some(),
        )
    }

    fn installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.paths(login_env).is_ok_and(|paths| {
            plugin_installed(&paths.plugin())
                && !holds_owned_hook(&paths.hooks)
                && STATUS_LINE.installed_at(&paths.settings)
        })
    }

    fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.paths(login_env).is_ok_and(|paths| {
            owned_plugin_present(&paths.plugin())
                || holds_owned_hook(&paths.hooks)
                || STATUS_LINE.artifact_at(&paths.settings)
        })
    }

    fn hooks_disabled(&self, login_env: &BTreeMap<String, String>) -> Option<HookPreflightErr> {
        let config = self.paths(login_env).ok()?.config();
        disabled_reason(&config).map(|reason| HookPreflightErr::HooksDisabled {
            reason,
            fix: ENABLE_FIX.to_owned(),
        })
    }

    fn wiring_input_paths(
        &self,
        _descriptor: &AgentSpec,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        let Ok(paths) = self.paths(login_env) else {
            return Vec::new();
        };
        let plugin = paths.plugin();
        PLUGIN_FILE_NAMES
            .iter()
            .map(|name| plugin.join(name))
            .chain([
                paths.hooks.clone(),
                paths.config(),
                paths.settings,
                paths.state,
            ])
            .collect()
    }

    fn shipped_mcp_server(&self, login_env: &BTreeMap<String, String>) -> Option<ShippedMcpServer> {
        let paths = self.paths(login_env).ok()?;
        let config = paths.plugin().join(PLUGIN_MCP);
        let expected = plugin_mcp_bytes();
        let state = match std::fs::read(&config) {
            Err(_) => ShippedMcpState::Missing,
            Ok(bytes) if bytes != expected => ShippedMcpState::Drifted,
            Ok(_) => match disabled_reason(&paths.config()) {
                Some(reason) => ShippedMcpState::Disabled {
                    reason,
                    fix: ENABLE_FIX.to_owned(),
                },
                None => ShippedMcpState::Current,
            },
        };
        Some(ShippedMcpServer {
            name: super::MCP_SERVER_NAME,
            config,
            state,
        })
    }

    fn customization_budget(
        &self,
        login_env: &BTreeMap<String, String>,
        workspace_root: Option<&Path>,
    ) -> Option<crate::agents::CustomizationBudget> {
        #[cfg(test)]
        if let Some(paths) = &self.paths {
            let config = paths.hooks.parent()?;
            return Some(super::budget::estimate(&super::budget::Roots {
                config,
                app_data: paths.settings.parent(),
                gemini: config.parent(),
                workspace: workspace_root,
            }));
        }
        let hooks = agent_config_path_in(
            AGENT,
            "RIMZ_ANTIGRAVITY_HOOKS",
            Path::new(".gemini/config/hooks.json"),
            login_env,
        )
        .ok()?;
        let config = hooks.parent()?;
        let app_data = super::session::login_home(login_env);
        let gemini = login_env
            .get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| Path::new(home).join(".gemini"));
        Some(super::budget::estimate(&super::budget::Roots {
            config,
            app_data: app_data.as_deref(),
            gemini: gemini.as_deref(),
            workspace: workspace_root,
        }))
    }

    fn wrapped_status_line_command(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        let paths = self.paths(login_env).ok()?;
        STATUS_LINE.wrapped_command_at(&paths.settings, &paths.state)
    }
}

/// Why agy's `config.json` at `config` keeps the RimZ plugin off, if it does.
fn disabled_reason(config: &Path) -> Option<String> {
    let root: Value = jsonc::from_slice(&std::fs::read(config).ok()?).ok()?;
    (root.pointer("/plugins/rimz/enabled") == Some(&Value::Bool(false))).then(|| {
        format!(
            "agy has the RimZ plugin disabled: `plugins.rimz.enabled` is false in {}",
            config.display()
        )
    })
}

/// The RimZ plugin dir the launched agy reads, resolved from the launch env by the
/// installer's rule, refused unless it holds RimZ's manifest and agy keeps it enabled.
pub(super) fn launch_plugin_dir(
    env: &BTreeMap<String, String>,
) -> std::result::Result<PathBuf, crate::agents::AgentFileRefusal> {
    let undeliverable = "so the system prompt cannot be delivered";
    let hooks = crate::agents::agent_config_path_in(
        AGENT,
        "RIMZ_ANTIGRAVITY_HOOKS",
        Path::new(".gemini/config/hooks.json"),
        env,
    )
    .map_err(|error| crate::agents::AgentFileRefusal {
        reason: format!("{error}, {undeliverable}"),
        fix: INSTALL_FIX.to_owned(),
    })?;
    let plugin = hooks.with_file_name("plugins").join(PLUGIN_NAME);
    if !manifest_owned(&plugin) {
        return Err(crate::agents::AgentFileRefusal {
            reason: format!(
                "antigravity takes its system prompt through RimZ's agy plugin, and {} does not hold it, {undeliverable}",
                plugin.display()
            ),
            fix: INSTALL_FIX.to_owned(),
        });
    }
    if let Some(reason) = disabled_reason(&hooks.with_file_name("config.json")) {
        return Err(crate::agents::AgentFileRefusal {
            reason: format!("{reason}, {undeliverable}"),
            fix: ENABLE_FIX.to_owned(),
        });
    }
    Ok(plugin)
}

fn manifest_is_owned(bytes: &[u8]) -> bool {
    jsonc::from_slice::<Value>(bytes).is_ok_and(|manifest| {
        manifest["name"] == PLUGIN_NAME && manifest["author"] == PLUGIN_AUTHOR
    })
}

/// Whether `dir` holds a manifest RimZ wrote.
fn manifest_owned(dir: &Path) -> bool {
    std::fs::read(dir.join(MANIFEST)).is_ok_and(|bytes| manifest_is_owned(&bytes))
}

pub(super) fn hooks_path() -> Result<PathBuf> {
    agent_config_path(
        AGENT,
        "RIMZ_ANTIGRAVITY_HOOKS",
        Path::new(".gemini/config/hooks.json"),
    )
}

/// The login's `settings.json`: a standalone account's own, else the override or `HOME`'s, each
/// read from the login env.
pub(super) fn settings_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    if let Some((account, _)) = super::session::mounted_view(login_env) {
        return Ok(account.join("settings.json"));
    }
    agent_config_path_in(
        AGENT,
        "RIMZ_ANTIGRAVITY_SETTINGS",
        Path::new(".gemini/antigravity-cli/settings.json"),
        login_env,
    )
}

fn plugin_mcp_bytes() -> Vec<u8> {
    let server = json!({"mcpServers": {"tools": {
        "command": PLUGIN_MCP_COMMAND,
        "args": PLUGIN_MCP_ARGS,
        "timeoutSeconds": crate::mcp::catalog::SERVER_CALL_TIMEOUT_SECS,
    }}});
    // Holds only string keys and serializable primitives.
    serde_json::to_vec_pretty(&server).expect("embedded server entry serializes")
}

fn parse_plugin_mcp_server(bytes: &[u8], exclusive: bool) -> Option<Map<String, Value>> {
    let Value::Object(mut root) = jsonc::from_slice::<Value>(bytes).ok()? else {
        return None;
    };
    if exclusive && root.len() != 1 {
        return None;
    }
    let Value::Object(mut servers) = root.remove("mcpServers")? else {
        return None;
    };
    if exclusive && servers.len() != 1 {
        return None;
    }
    let Value::Object(server) = servers.remove("tools")? else {
        return None;
    };
    let is_rimz_entry = server.get("command").and_then(Value::as_str) == Some(PLUGIN_MCP_COMMAND)
        && server
            .get("args")
            .and_then(Value::as_array)
            .is_some_and(|args| {
                args.len() == PLUGIN_MCP_ARGS.len()
                    && args
                        .iter()
                        .zip(PLUGIN_MCP_ARGS)
                        .all(|(arg, expected)| arg.as_str() == Some(expected))
            });
    is_rimz_entry.then_some(server)
}

/// Whether `bytes` is a RimZ-owned `mcp_config.json` with no sibling servers or extra root keys,
/// used by manifest-less ownership checks so user servers are never overwritten or removed. Extra
/// keys inside `tools` (including disable switches) stay owned.
fn is_owned_plugin_mcp(bytes: &[u8]) -> bool {
    parse_plugin_mcp_server(bytes, true).is_some()
}

/// Whether `bytes` defines an enabled RimZ `mcpServers.tools` entry (`rimz mcp serve
/// --launch-env`), tolerating extra keys and version skew behind an owned manifest.
fn plugin_mcp_installed(bytes: &[u8]) -> bool {
    parse_plugin_mcp_server(bytes, false).is_some_and(|server| {
        server.get("disabled") != Some(&Value::Bool(true))
            && server.get("enabled") != Some(&Value::Bool(false))
    })
}

/// The plugin's files, the manifest last so agy never discovers a manifest whose
/// hooks and server are not yet on disk. The server entry is the same for every
/// session of the account: `--launch-env` takes each launch's selection from its
/// env, and a session RimZ did not launch gets a server that exits at once.
fn plugin_files() -> [(&'static str, Vec<u8>); 3] {
    let mut hooks = Map::new();
    hooks.insert(PLUGIN_NAME.to_owned(), Value::Object(rimz_hook()));
    let manifest = json!({
        "name": PLUGIN_NAME,
        "version": "1.0.0",
        "description": "RimZ session and attention hooks",
        "author": PLUGIN_AUTHOR,
    });
    // Each value holds only string keys and serializable primitives.
    [
        (
            PLUGIN_HOOKS,
            serde_json::to_vec_pretty(&hooks).expect("embedded hooks serialize"),
        ),
        (PLUGIN_MCP, plugin_mcp_bytes()),
        (
            MANIFEST,
            serde_json::to_vec_pretty(&manifest).expect("embedded manifest serializes"),
        ),
    ]
}

fn rimz_hook() -> Map<String, Value> {
    let mut rimz = Map::new();
    for hook in &ANTIGRAVITY_HOOKS {
        let handler = json!({
            "type": "command",
            "command": hook.command,
            "timeout": HOOK_TIMEOUT_SECS,
        });
        let entry = match hook.config_matcher {
            Some(matcher) => json!({"matcher": matcher, "hooks": [handler]}),
            None => handler,
        };
        if let Value::Array(entries) = rimz
            .entry(hook.config_event.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            entries.push(entry);
        }
    }
    rimz
}

/// Refuses a plugin path RimZ does not own: a file, a symlink, a plugin file
/// that is not a regular file, a manifest another author wrote, or a
/// manifest-less directory holding anything but the files the installer writes
/// before the manifest, its hook file holding RimZ's handlers and its server
/// file holding only RimZ's `mcpServers.tools` entry (no sibling servers or
/// extra root keys). An absent or empty directory, or one an install left
/// before its manifest, is RimZ's to fill.
fn check_plugin(dir: &Path) -> Result<()> {
    let io_err = |source| AgentErr::InstallIo {
        agent: AGENT,
        path: dir.to_path_buf(),
        source,
    };
    match std::fs::symlink_metadata(dir) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_err(source)),
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(not_owned(dir)),
    }
    for name in PLUGIN_FILE_NAMES {
        let file = dir.join(name);
        if std::fs::symlink_metadata(&file).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(AgentErr::Install {
                agent: AGENT,
                reason: format!(
                    "{} is not a regular file; move it aside before installing RimZ",
                    file.display()
                ),
            });
        }
    }
    let hooks = dir.join(PLUGIN_HOOKS);
    let server = dir.join(PLUGIN_MCP);
    let owned = match settings_json::read_optional_bytes(AGENT, &dir.join(MANIFEST))? {
        Some(bytes) => manifest_is_owned(&bytes),
        None => {
            std::fs::read_dir(dir).map_err(io_err)?.all(|entry| {
                entry.is_ok_and(|entry| {
                    PLUGIN_FILE_NAMES
                        .iter()
                        .any(|name| *name != MANIFEST && entry.file_name() == *name)
                        && entry.file_type().is_ok_and(|kind| kind.is_file())
                })
            }) && (!hooks.exists() || holds_owned_hook(&hooks))
                && (!server.exists()
                    || std::fs::read(&server).is_ok_and(|bytes| is_owned_plugin_mcp(&bytes)))
        }
    };
    if owned { Ok(()) } else { Err(not_owned(dir)) }
}

fn not_owned(dir: &Path) -> AgentErr {
    AgentErr::Install {
        agent: AGENT,
        reason: format!(
            "{} is not a RimZ-owned agy plugin; move it aside before installing RimZ",
            dir.display()
        ),
    }
}

fn regular_file_bytes(path: &Path) -> Option<Vec<u8>> {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file())
        .then(|| std::fs::read(path).ok())
        .flatten()
}

fn owned_plugin_present(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok() && check_plugin(dir).is_ok()
}

/// Structural presence check for launch preflight and status: the owned plugin directory holds
/// RimZ's manifest, a strict-JSON `hooks.json` with at least one RimZ-owned handler inside an
/// enabled hook object for every catalog event, and an enabled RimZ `mcpServers.tools` entry in
/// `mcp_config.json`, tolerating version skew while `outdated_files` stays byte-strict.
fn plugin_installed(dir: &Path) -> bool {
    owned_plugin_present(dir)
        && regular_file_bytes(&dir.join(MANIFEST)).is_some_and(|bytes| manifest_is_owned(&bytes))
        && plugin_hooks_installed(&dir.join(PLUGIN_HOOKS))
        && regular_file_bytes(&dir.join(PLUGIN_MCP))
            .is_some_and(|bytes| plugin_mcp_installed(&bytes))
}

fn outdated_files(paths: &Paths) -> Vec<PathBuf> {
    let plugin = paths.plugin();
    let mut files = Vec::new();
    if check_plugin(&plugin).is_ok() {
        let entries = plugin_files().map(|(name, bytes)| {
            let file = plugin.join(name);
            let current = regular_file_bytes(&file);
            (
                file,
                current.as_deref() == Some(bytes.as_slice()),
                current.is_some(),
            )
        });
        if entries.iter().any(|(_, _, present)| *present) {
            files.extend(
                entries
                    .into_iter()
                    .filter(|(_, current, _)| !current)
                    .map(|(file, ..)| file),
            );
        }
    }
    if holds_owned_hook(&paths.hooks) {
        files.push(paths.hooks.clone());
    }
    if STATUS_LINE.outdated_at(&paths.settings) || holds_saved_mcp_rule(&paths.settings) {
        files.push(paths.settings.clone());
    }
    files
}

/// The plugin is published last: a failed record or settings pair leaves any
/// legacy global handlers as the one hook set, never beside the plugin.
fn install(paths: &Paths) -> Result<HookInstallReport> {
    let plugin = paths.plugin();
    check_plugin(&plugin)?;
    let settings = Settings::plan(paths)?;
    let global = stripped_global(&paths.hooks)?;
    let hooks_original = global
        .is_some()
        .then(|| settings_json::read_optional_bytes(AGENT, &paths.hooks))
        .transpose()?
        .flatten();
    let hooks_candidate = global
        .as_ref()
        .map(|root| settings_json::render_json(AGENT, root))
        .transpose()?;
    let state_existed = paths.state.exists();
    STATUS_LINE.apply_state(&paths.state, &settings.state)?;
    settings_json::commit_pair(
        AGENT,
        PendingWrite::optional(&paths.settings, settings.write.as_deref()),
        PendingWrite::optional(&paths.hooks, hooks_candidate.as_deref()),
        settings.original.as_deref(),
        hooks_original.as_deref(),
    )?;
    let mut files = Vec::new();
    for (name, candidate) in plugin_files() {
        let file = plugin.join(name);
        let original = settings_json::read_optional_bytes(AGENT, &file)?;
        if original.as_deref() != Some(candidate.as_slice()) {
            provider_file::write_bytes(&file, &candidate)?;
        }
        files.push((file, original.is_some()));
    }
    crate::agents::AgentFileMaintenance {
        dir: plugin.join("agents"),
        migrate_sibling: Some(super::agent_file::MIGRATE_LEGACY),
    }
    .apply();
    if global.is_some() {
        files.push((paths.hooks.clone(), true));
    }
    files.push((paths.settings.clone(), settings.original.is_some()));
    if !matches!(settings.state, StateChange::Keep) {
        files.push((paths.state.clone(), state_existed));
    }
    Ok(HookInstallReport {
        plugin_dir: None,
        agent: AGENT,
        files: report_files(
            files
                .iter()
                .map(|(path, existed)| (path.as_path(), *existed)),
        ),
        installed_events: installed_event_names(),
    })
}

fn preview(paths: &Paths) -> Result<HookInstallPreview> {
    let plugin = paths.plugin();
    check_plugin(&plugin)?;
    let settings = Settings::plan(paths)?;
    let mut files = Vec::new();
    for (name, candidate) in plugin_files() {
        let file = plugin.join(name);
        let original = read_optional_file(AGENT, &file)?;
        files.push(HookInstallFilePreview {
            path: file,
            existed: original.is_some(),
            original,
            candidate: String::from_utf8(candidate).expect("serialized JSON is UTF-8"),
        });
    }
    if let Some(root) = stripped_global(&paths.hooks)? {
        files.push(HookInstallFilePreview {
            path: paths.hooks.clone(),
            existed: true,
            original: read_optional_file(AGENT, &paths.hooks)?,
            candidate: settings_json::render_json(AGENT, &root)?,
        });
    }
    let settings_original = read_optional_file(AGENT, &paths.settings)?;
    files.push(HookInstallFilePreview {
        path: paths.settings.clone(),
        existed: settings_original.is_some(),
        candidate: settings
            .write
            .clone()
            .or_else(|| settings_original.clone())
            .unwrap_or_default(),
        original: settings_original,
    });
    files.extend(STATUS_LINE.state_preview(&paths.state, &settings.state)?);
    Ok(HookInstallPreview {
        agent: AGENT,
        files,
        planned_events: installed_event_names(),
        status_line_change: settings.change,
        subagent_status_line_change: None,
        plugin_dir: None,
    })
}

/// A plugin path RimZ does not own stays; the global file's owned handlers and
/// the owned statusline are still removed. A standalone account's uninstall leaves the plugin and
/// the global file, which every account of this `HOME` runs on.
fn uninstall(paths: &Paths, account_only: bool) -> Result<HookUninstallReport> {
    let plugin = paths.plugin();
    let mut files = Vec::new();
    let mut removed_hooks = false;
    if !account_only && owned_plugin_present(&plugin) {
        removed_hooks = holds_owned_hook(&plugin.join(PLUGIN_HOOKS));
        std::fs::remove_dir_all(&plugin).map_err(|source| AgentErr::InstallIo {
            agent: AGENT,
            path: plugin.clone(),
            source,
        })?;
        files.push((plugin, true));
    }
    if let Some(root) = stripped_global(&paths.hooks)?.filter(|_| !account_only) {
        settings_json::write_json(AGENT, &paths.hooks, &root)?;
        files.push((paths.hooks.clone(), true));
        removed_hooks = true;
    }
    if paths.settings.exists() {
        let mut root = settings_json::read_json_object(AGENT, &paths.settings)?;
        let before = root.clone();
        STATUS_LINE.strip(&mut root, &paths.state)?;
        strip_allow_rule(&mut root);
        if root != before {
            settings_json::write_json(AGENT, &paths.settings, &root)?;
            files.push((paths.settings.clone(), true));
        }
    }
    if paths.state.exists() {
        STATUS_LINE.remove_state(&paths.state)?;
        files.push((paths.state.clone(), true));
    }
    Ok(HookUninstallReport {
        agent: AGENT,
        files: report_files(
            files
                .iter()
                .map(|(path, existed)| (path.as_path(), *existed)),
        ),
        removed_events: if removed_hooks {
            installed_event_names()
        } else {
            Vec::new()
        },
    })
}

/// What install does to `settings.json`: the bytes to write when the
/// candidate differs from the file, and what it does to the record.
struct Settings {
    original: Option<Vec<u8>>,
    write: Option<String>,
    state: StateChange,
    change: Option<crate::agents::StatusLineChange>,
}

impl Settings {
    fn plan(paths: &Paths) -> Result<Self> {
        let path = &paths.settings;
        let existing = settings_json::read_json_object(AGENT, path)?;
        let (mut candidate, displaced) = STATUS_LINE.install_candidate(path)?;
        if !existing.contains_key("statusLine")
            && let Some(Value::Object(statusline)) = candidate.get_mut("statusLine")
        {
            statusline.insert(STACK_WITH_DEFAULT.to_owned(), Value::Bool(true));
        }
        strip_allow_rule(&mut candidate);
        let write = (candidate != existing)
            .then(|| settings_json::render_json(AGENT, &candidate))
            .transpose()?;
        Ok(Self {
            original: settings_json::read_optional_bytes(AGENT, path)?,
            change: STATUS_LINE.classify(&existing),
            state: STATUS_LINE.state_change(path, &paths.state, displaced.as_ref())?,
            write,
        })
    }
}

/// Whether `settings.json` still holds the saved `permissions.allow` rule earlier installs wrote.
fn holds_saved_mcp_rule(path: &Path) -> bool {
    let Ok(root) = settings_json::read_json_object(AGENT, path) else {
        return false;
    };
    let rule = Value::from(super::mcp_allow_rule());
    root.get("permissions")
        .and_then(Value::as_object)
        .and_then(|permissions| permissions.get("allow"))
        .and_then(Value::as_array)
        .is_some_and(|rules| rules.contains(&rule))
}

/// Removes the leftover saved `permissions.allow` rule for the plugin server's tools, keeping
/// every other rule and dropping a container only that rule held. A `permissions` or `allow`
/// value that is not a container is the user's and stays as it is.
fn strip_allow_rule(root: &mut Map<String, Value>) {
    let rule = Value::from(super::mcp_allow_rule());
    let Some(Value::Object(permissions)) = root.get_mut("permissions") else {
        return;
    };
    let Some(Value::Array(rules)) = permissions.get_mut("allow") else {
        return;
    };
    if !rules.contains(&rule) {
        return;
    }
    rules.retain(|held| *held != rule);
    if rules.is_empty() {
        permissions.remove("allow");
    }
    if permissions.is_empty() {
        root.remove("permissions");
    }
}

fn installed_event_names() -> Vec<String> {
    ANTIGRAVITY_HOOKS
        .iter()
        .map(|entry| entry.hook.event.to_owned())
        .collect()
}

/// The global hooks file with RimZ's handlers removed, when it holds any.
fn stripped_global(path: &Path) -> Result<Option<Map<String, Value>>> {
    let mut root = settings_json::read_json_object(AGENT, path)?;
    Ok(strip_owned_hooks(&mut root).then_some(root))
}

fn holds_owned_hook(path: &Path) -> bool {
    settings_json::read_json_object(AGENT, path).is_ok_and(|mut root| strip_owned_hooks(&mut root))
}

fn is_owned_handler(value: &Value) -> bool {
    value
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| command.contains(RIMZ_HOOK_MARKER))
}

fn entry_has_owned_handler(entry: &Value) -> bool {
    is_owned_handler(entry)
        || entry
            .get("hooks")
            .and_then(Value::as_array)
            .is_some_and(|hooks| hooks.iter().any(is_owned_handler))
}

fn event_has_owned_handler(root: &Map<String, Value>, event: &str) -> bool {
    root.values().any(|hook| {
        hook.get("enabled") != Some(&Value::Bool(false))
            && hook
                .get(event)
                .and_then(Value::as_array)
                .is_some_and(|entries| entries.iter().any(entry_has_owned_handler))
    })
}

fn plugin_hooks_installed(path: &Path) -> bool {
    let Some(bytes) = regular_file_bytes(path) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let Ok(root) = settings_json::parse_json_object(AGENT, path, text) else {
        return false;
    };
    ANTIGRAVITY_HOOKS
        .iter()
        .all(|hook| event_has_owned_handler(&root, hook.config_event))
}

/// Removes RimZ-owned handlers, and each entry, event, or hook they leave
/// empty; a container the user left empty stays. Returns whether any handler
/// was removed.
fn strip_owned_hooks(root: &mut Map<String, Value>) -> bool {
    let mut removed = false;
    root.retain(|_, hook| {
        let Some(events) = hook.as_object_mut() else {
            return true;
        };
        let event_count = events.len();
        events.retain(|_, entries| {
            let Some(entries) = entries.as_array_mut() else {
                return true;
            };
            let entry_count = entries.len();
            entries.retain_mut(|entry| {
                if is_owned_handler(entry) {
                    removed = true;
                    return false;
                }
                if let Some(hooks) = entry
                    .as_object_mut()
                    .and_then(|object| object.get_mut("hooks"))
                    .and_then(Value::as_array_mut)
                {
                    let handler_count = hooks.len();
                    hooks.retain(|handler| !is_owned_handler(handler));
                    if hooks.len() != handler_count {
                        removed = true;
                        if hooks.is_empty() {
                            return false;
                        }
                    }
                }
                true
            });
            !entries.is_empty() || entries.len() == entry_count
        });
        !events.is_empty() || events.len() == event_count
    });
    removed
}
