//! Managed integration seam for whole-file RimZ sources and strict JSON hook
//! merges. Adapters declare one source; backend-specific ownership and merge
//! policy stays behind it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::provider_file;

use super::hook_types::HookEventSpec;
use super::managed_json_hooks::ManagedJsonHookSpec;
use super::{
    AgentErr, AgentSpec, HookInstallFilePreview, HookInstallFileReport, HookInstallPreview,
    HookInstallReport, HookUninstallReport, LocalSessionDiscovery, Result, read_optional_file,
};

pub(crate) const RIMZ_MANAGED_MARKER: &str = "_rimz_managed";

/// RimZ's MCP server as a managed integration ships it in the provider's own config, read
/// from that config, never from the provider's CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShippedMcpServer {
    /// The name the provider knows the server by.
    pub name: &'static str,
    pub config: PathBuf,
    pub state: ShippedMcpState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShippedMcpState {
    Current,
    Missing,
    /// The file holds other bytes than install writes.
    Drifted,
    /// The provider keeps the config that ships it off.
    Disabled {
        reason: String,
        fix: String,
    },
}

/// Estimated non-rule customization load against a provider's per-turn token cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CustomizationBudget {
    pub estimated_tokens: usize,
    pub warn_tokens: usize,
    pub limit_tokens: usize,
    /// Unhidden `rimz-*.md` files remaining in RimZ's plugin `agents/` directory.
    pub unhidden_rimz_agents: usize,
}

/// Provider-owned file transaction behind the adapter's managed integration seam.
pub trait ManagedIntegration: Sync {
    fn install(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Result<HookInstallReport>;
    fn preview(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Result<HookInstallPreview>;
    fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport>;
    fn installed(&self, login_env: &BTreeMap<String, String>) -> bool;

    fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        self.installed(login_env)
    }

    /// Provider files whose owned content differs from what install writes,
    /// creates, or removes. Reads files only; never spawns or writes. Unreadable,
    /// unparsable, and refused files are not refresh candidates. A nonempty list
    /// does not imply that the integration is installed.
    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Vec<PathBuf>;

    /// Why an install into this login's provider home would be refused before
    /// touching any file, such as an installed CLI too old for the hook surface
    /// or a provider policy in that home. Detected installs skip a blocked
    /// adapter; an install that names it still refuses.
    fn install_blocker(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    /// The provider's managed policy that keeps RimZ's mod from loading in this
    /// login's sessions. Install then writes no mod and lists none, `rimz start`
    /// warns, and `rimz doctor` shows it in place of a missing mod signal.
    /// Reads files only; an unreadable or malformed policy file sets nothing.
    fn mod_blocker(&self, _login_env: &BTreeMap<String, String>) -> Option<super::ModBlocker> {
        None
    }

    /// A [`super::HookPreflightErr::HooksDisabled`] when the provider's own
    /// policy keeps RimZ's hooks from running, so installing them cannot help.
    /// Runs on every hook preflight, so it reads files and never spawns.
    fn hooks_disabled(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::HookPreflightErr> {
        None
    }

    /// All files read by installed, disabled, preflight-trust, and default-model
    /// probes. Resolving paths performs no provider-file I/O.
    fn wiring_input_paths(
        &self,
        _descriptor: &AgentSpec,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        Vec::new()
    }

    /// RimZ's MCP server as this integration ships it; `None` when it ships none.
    fn shipped_mcp_server(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<ShippedMcpServer> {
        None
    }

    /// Estimated non-rule customization load against the provider's per-turn cap, when the
    /// provider enforces one that evicts MCP tools on overflow.
    fn customization_budget(
        &self,
        _login_env: &BTreeMap<String, String>,
        _workspace_root: Option<&Path>,
    ) -> Option<CustomizationBudget> {
        None
    }

    fn wrapped_status_line_command(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    fn wrapped_subagent_status_line_command(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        None
    }

    fn untrusted_installed_hooks(&self, _login_env: &BTreeMap<String, String>) -> Vec<String> {
        Vec::new()
    }

    fn untrusted_preflight_hooks(&self, login_env: &BTreeMap<String, String>) -> Vec<String> {
        self.untrusted_installed_hooks(login_env)
    }
}

enum ManagedSourceBackend {
    WholeFile {
        source: &'static str,
        catalog: &'static [HookEventSpec],
        artifact_noun: &'static str,
    },
    JsonHooks(&'static ManagedJsonHookSpec),
}

/// One adapter's managed integration source.
pub struct ManagedSource {
    agent: &'static str,
    path: fn(&BTreeMap<String, String>) -> Result<PathBuf>,
    backend: ManagedSourceBackend,
}

impl ManagedSource {
    pub(crate) const fn new(
        agent: &'static str,
        source: &'static str,
        catalog: &'static [HookEventSpec],
        artifact_noun: &'static str,
        path: fn(&BTreeMap<String, String>) -> Result<PathBuf>,
    ) -> Self {
        Self {
            agent,
            path,
            backend: ManagedSourceBackend::WholeFile {
                source,
                catalog,
                artifact_noun,
            },
        }
    }

    pub(crate) const fn json(
        spec: &'static ManagedJsonHookSpec,
        path: fn(&BTreeMap<String, String>) -> Result<PathBuf>,
    ) -> Self {
        Self {
            agent: spec.agent,
            path,
            backend: ManagedSourceBackend::JsonHooks(spec),
        }
    }

    pub fn install(&self, login_env: &BTreeMap<String, String>) -> Result<HookInstallReport> {
        let path = (self.path)(login_env)?;
        self.install_into(&path)
    }

    /// Resolve the provider-owned path without reading or mutating it.
    pub fn resolved_path(&self, login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
        (self.path)(login_env)
    }

    pub fn preview(&self, login_env: &BTreeMap<String, String>) -> Result<HookInstallPreview> {
        let path = (self.path)(login_env)?;
        self.preview_at(&path)
    }

    pub fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        let path = (self.path)(login_env)?;
        self.uninstall_from(&path)
    }

    pub fn installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        (self.path)(login_env).is_ok_and(|path| self.installed_at(&path))
    }

    pub fn outdated_files(&self, login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        (self.path)(login_env).map_or_else(|_| Vec::new(), |path| self.outdated_files_at(&path))
    }

    pub fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        (self.path)(login_env).is_ok_and(|path| self.managed_artifacts_at(&path))
    }

    pub fn wrapped_status_line_command(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        self.wrapped_status_line_command_at(0, login_env)
    }

    pub fn wrapped_subagent_status_line_command(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        self.wrapped_status_line_command_at(1, login_env)
    }

    /// Install is whole-file ownership: the embedded source overwrites the path
    /// verbatim - idempotent by construction. A marked file (RimZ wrote it,
    /// however edited since) is reclaimed byte-for-byte; an unmarked file is
    /// the user's own source and refuses.
    pub fn install_into(&self, path: &Path) -> Result<HookInstallReport> {
        let source = match &self.backend {
            ManagedSourceBackend::JsonHooks(spec) => return spec.install_into(path),
            ManagedSourceBackend::WholeFile { source, .. } => source,
        };
        let original = read_optional_file(self.agent, path)?;
        self.refuse_unmarked(path, original.as_deref())?;
        provider_file::write_bytes(path, source.as_bytes())?;
        Ok(HookInstallReport {
            plugin_dir: None,
            agent: self.agent,
            files: vec![HookInstallFileReport {
                path: path.to_path_buf(),
                existed: original.is_some(),
            }],
            installed_events: self.installed_event_names(),
        })
    }

    pub fn preview_at(&self, path: &Path) -> Result<HookInstallPreview> {
        let source = match &self.backend {
            ManagedSourceBackend::JsonHooks(spec) => return spec.preview_at(path),
            ManagedSourceBackend::WholeFile { source, .. } => source,
        };
        let original = read_optional_file(self.agent, path)?;
        // Mirror install's refusal so the consent gate surfaces the conflict
        // before a doomed install, not after.
        self.refuse_unmarked(path, original.as_deref())?;
        Ok(HookInstallPreview {
            agent: self.agent,
            files: vec![HookInstallFilePreview {
                path: path.to_path_buf(),
                existed: original.is_some(),
                original,
                candidate: (*source).to_owned(),
            }],
            planned_events: self.installed_event_names(),
            status_line_change: None,
            subagent_status_line_change: None,
            plugin_dir: None,
        })
    }

    pub fn uninstall_from(&self, path: &Path) -> Result<HookUninstallReport> {
        if let ManagedSourceBackend::JsonHooks(spec) = &self.backend {
            return spec.uninstall_from(path);
        }
        let original = read_optional_file(self.agent, path)?;
        let existed = original.is_some();
        let mut removed_events = Vec::new();
        if original.as_deref().is_some_and(file_is_rimz_managed) {
            std::fs::remove_file(path).map_err(|source| AgentErr::InstallIo {
                agent: self.agent,
                path: path.to_path_buf(),
                source,
            })?;
            removed_events = self.installed_event_names();
        }
        // An unmarked file is user-owned: left in place, nothing removed.
        Ok(HookUninstallReport {
            agent: self.agent,
            files: vec![HookInstallFileReport {
                path: path.to_path_buf(),
                existed,
            }],
            removed_events,
        })
    }

    /// Best-effort like the other adapters: a missing or unreadable file reads
    /// as "not installed". The first-line marker distinguishes the RimZ-owned
    /// source from a user's own file at the same path.
    pub fn installed_at(&self, path: &Path) -> bool {
        match &self.backend {
            ManagedSourceBackend::WholeFile { .. } => {
                std::fs::read_to_string(path).is_ok_and(|content| file_is_rimz_managed(&content))
            }
            ManagedSourceBackend::JsonHooks(spec) => spec.installed_at(path),
        }
    }

    pub fn managed_artifacts_at(&self, path: &Path) -> bool {
        match &self.backend {
            ManagedSourceBackend::WholeFile { .. } => self.installed_at(path),
            ManagedSourceBackend::JsonHooks(spec) => spec.managed_artifacts_at(path),
        }
    }

    fn wrapped_status_line_command_at(
        &self,
        index: usize,
        login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        let path = (self.path)(login_env).ok()?;
        match &self.backend {
            ManagedSourceBackend::WholeFile { .. } => None,
            ManagedSourceBackend::JsonHooks(spec) => {
                spec.wrapped_status_line_command_at(&path, index)
            }
        }
    }

    /// List this source when its owned content differs from the install
    /// candidate. Missing, unreadable, and user-owned sources are not outdated.
    pub fn outdated_files_at(&self, path: &Path) -> Vec<PathBuf> {
        let outdated = match &self.backend {
            ManagedSourceBackend::WholeFile { source, .. } => std::fs::read_to_string(path)
                .is_ok_and(|content| file_is_rimz_managed(&content) && content != *source),
            ManagedSourceBackend::JsonHooks(spec) => spec.outdated_at(path),
        };
        if outdated {
            vec![path.to_path_buf()]
        } else {
            Vec::new()
        }
    }

    fn refuse_unmarked(&self, path: &Path, original: Option<&str>) -> Result<()> {
        let ManagedSourceBackend::WholeFile { artifact_noun, .. } = &self.backend else {
            return Ok(());
        };
        match original {
            Some(existing) if !file_is_rimz_managed(existing) => Err(AgentErr::Install {
                agent: self.agent,
                reason: format!(
                    "refusing to overwrite an unmarked user {} at {}; move it aside or remove it to let RimZ manage this file",
                    artifact_noun,
                    path.display()
                ),
            }),
            _ => Ok(()),
        }
    }

    fn installed_event_names(&self) -> Vec<String> {
        let ManagedSourceBackend::WholeFile { catalog, .. } = &self.backend else {
            return Vec::new();
        };
        catalog.iter().map(|hook| hook.event.to_owned()).collect()
    }
}

impl ManagedIntegration for ManagedSource {
    fn install(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: super::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        ManagedSource::install(self, login_env)
    }

    fn preview(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: super::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        ManagedSource::preview(self, login_env)
    }

    fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        ManagedSource::uninstall(self, login_env)
    }

    fn installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        ManagedSource::installed(self, login_env)
    }

    fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        ManagedSource::managed_artifacts_present(self, login_env)
    }

    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: super::HookInstallOptions,
    ) -> Vec<PathBuf> {
        ManagedSource::outdated_files(self, login_env)
    }

    fn wiring_input_paths(
        &self,
        definition: &AgentSpec,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        if definition.capabilities.local_session_discovery != LocalSessionDiscovery::Unsupported
            || !definition.has_wired_hook_install()
        {
            return Vec::new();
        }
        self.resolved_path(login_env).into_iter().collect()
    }

    fn wrapped_status_line_command(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        ManagedSource::wrapped_status_line_command(self, login_env)
    }

    fn wrapped_subagent_status_line_command(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<String> {
        ManagedSource::wrapped_subagent_status_line_command(self, login_env)
    }
}

/// Whether the on-disk source is RimZ-owned: the ownership marker rides the
/// first line of every managed build.
pub(super) fn file_is_rimz_managed(content: &str) -> bool {
    content
        .lines()
        .next()
        .is_some_and(|line| line.contains(RIMZ_MANAGED_MARKER))
}
