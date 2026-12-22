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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShippedMcpServer {
    pub name: &'static str,
    pub config: PathBuf,
    pub state: ShippedMcpState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShippedMcpState {
    Current,
    Missing,
    Drifted,
    Disabled { reason: String, fix: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CustomizationBudget {
    pub estimated_tokens: usize,
    pub warn_tokens: usize,
    pub limit_tokens: usize,
    pub unhidden_rimz_agents: usize,
}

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

    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        options: super::HookInstallOptions,
    ) -> Vec<PathBuf>;

    fn install_blocker(&self, _login_env: &BTreeMap<String, String>) -> Option<String> {
        None
    }

    fn mod_blocker(&self, _login_env: &BTreeMap<String, String>) -> Option<super::ModBlocker> {
        None
    }

    fn hooks_disabled(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<super::HookPreflightErr> {
        None
    }

    fn wiring_input_paths(
        &self,
        _descriptor: &AgentSpec,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        Vec::new()
    }

    fn shipped_mcp_server(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Option<ShippedMcpServer> {
        None
    }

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
        let path = (self.path)(login_env).ok()?;
        match &self.backend {
            ManagedSourceBackend::WholeFile { .. } => None,
            ManagedSourceBackend::JsonHooks(spec) => spec.wrapped_status_line_command(&path),
        }
    }

    pub fn install_into(&self, path: &Path) -> Result<HookInstallReport> {
        let source = match &self.backend {
            ManagedSourceBackend::JsonHooks(spec) => return spec.install_into(path, &[]),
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
            ManagedSourceBackend::JsonHooks(spec) => return spec.preview_at(path, &[]),
            ManagedSourceBackend::WholeFile { source, .. } => source,
        };
        let original = read_optional_file(self.agent, path)?;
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
            plugin_dir: None,
        })
    }

    pub fn uninstall_from(&self, path: &Path) -> Result<HookUninstallReport> {
        if let ManagedSourceBackend::JsonHooks(spec) = &self.backend {
            return spec.uninstall_from(path, &[]);
        }
        let original = read_optional_file(self.agent, path)?;
        let existed = original.is_some();
        let mut removed_events = Vec::new();
        if original.as_deref().is_some_and(file_is_rimz_managed) {
            provider_file::remove_file(path)?;
            removed_events = self.installed_event_names();
        }
        Ok(HookUninstallReport {
            agent: self.agent,
            files: vec![HookInstallFileReport {
                path: path.to_path_buf(),
                existed,
            }],
            removed_events,
        })
    }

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
            ManagedSourceBackend::JsonHooks(spec) => spec.managed_artifacts_at(path, &[]),
        }
    }

    pub fn outdated_files_at(&self, path: &Path) -> Vec<PathBuf> {
        let outdated = match &self.backend {
            ManagedSourceBackend::WholeFile { source, .. } => std::fs::read_to_string(path)
                .is_ok_and(|content| file_is_rimz_managed(&content) && content != *source),
            ManagedSourceBackend::JsonHooks(spec) => spec.outdated_at(path, &[]),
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
}

pub(super) fn file_is_rimz_managed(content: &str) -> bool {
    content
        .lines()
        .next()
        .is_some_and(|line| line.contains(RIMZ_MANAGED_MARKER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_removes_the_file_install_wrote_through_a_link_and_keeps_the_link() {
        let source = ManagedSource::new("test", "// _rimz_managed\n", &[], "plugin", |_| {
            unreachable!("the test names the path")
        });
        let dir = tempfile::tempdir().unwrap();
        let (link, target) = (dir.path().join("plugin.ts"), dir.path().join("shared.ts"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        source.install_into(&link).unwrap();
        assert!(target.is_file());
        assert!(source.uninstall_from(&link).unwrap().files[0].existed);
        assert!(!target.exists());
        assert!(link.is_symlink());
    }
}
