//! Copilot whole-file hook and reversible statusline installer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::{
    AgentErr, HookInstallFilePreview, HookInstallPreview, HookInstallReport, HookUninstallReport,
    ManagedIntegration, Result, read_optional_file,
    settings_json::{self, PendingWrite},
};

use super::super::install_report::report_files;
use super::settings::read_jsonc_object;
use super::{COPILOT_HOOKS, COPILOT_MANAGED_SOURCE, RIMZ_STATUS_LINE_MARKER, STATUS_LINE};

const AGENT: &str = "copilot";

pub(super) static MANAGED_INTEGRATION: CopilotManagedIntegration = CopilotManagedIntegration;

pub(super) struct CopilotManagedIntegration;

pub(super) fn outdated_files_at(hooks: &Path, settings: &Path) -> Vec<PathBuf> {
    let Ok(original) = read_optional_file(AGENT, hooks) else {
        return Vec::new();
    };
    if original.is_some() && !COPILOT_MANAGED_SOURCE.installed_at(hooks) {
        return Vec::new();
    }
    let (Ok(root), Ok((candidate, _))) = (
        settings_json::read_json_object(AGENT, settings),
        statusline_candidate(settings),
    ) else {
        return Vec::new();
    };
    let mut files = COPILOT_MANAGED_SOURCE.outdated_files_at(hooks);
    if super::super::managed_statusline::is_managed(&root, &STATUS_LINE)
        && super::super::managed_statusline::managed_value(&root, &STATUS_LINE)
            != super::super::managed_statusline::managed_value(&candidate, &STATUS_LINE)
    {
        files.push(settings.to_path_buf());
    }
    files
}

impl ManagedIntegration for CopilotManagedIntegration {
    fn outdated_files(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        super::paths::hooks_path(login_env)
            .and_then(|hooks| {
                Ok(outdated_files_at(
                    &hooks,
                    &super::paths::settings_path(login_env)?,
                ))
            })
            .unwrap_or_default()
    }

    fn install(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        install(
            &super::paths::hooks_path(login_env)?,
            &super::paths::settings_path(login_env)?,
        )
    }

    fn preview(
        &self,
        login_env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        preview(
            &super::paths::hooks_path(login_env)?,
            &super::paths::settings_path(login_env)?,
        )
    }

    fn uninstall(&self, login_env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        uninstall(
            &super::paths::hooks_path(login_env)?,
            &super::paths::settings_path(login_env)?,
        )
    }

    fn installed(&self, login_env: &BTreeMap<String, String>) -> bool {
        super::paths::hooks_path(login_env)
            .and_then(|hooks| Ok((hooks, super::paths::settings_path(login_env)?)))
            .is_ok_and(|(hooks, settings)| installed(&hooks, &settings))
    }

    fn managed_artifacts_present(&self, login_env: &BTreeMap<String, String>) -> bool {
        super::paths::hooks_path(login_env)
            .and_then(|hooks| Ok((hooks, super::paths::settings_path(login_env)?)))
            .is_ok_and(|(hooks, settings)| managed(&hooks, &settings))
    }

    fn wiring_input_paths(
        &self,
        _descriptor: &super::super::AgentSpec,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<std::path::PathBuf> {
        [
            super::paths::hooks_path(login_env),
            super::paths::settings_path(login_env),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn wrapped_status_line_command(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        wrapped_statusline_command(&super::paths::settings_path(login_env).ok()?)
    }
}

pub(super) fn install(hooks_path: &Path, settings_path: &Path) -> Result<HookInstallReport> {
    let hooks_original = settings_json::read_optional_bytes(AGENT, hooks_path)?;
    let settings_original = settings_json::read_optional_bytes(AGENT, settings_path)?;
    let hook_preview = COPILOT_MANAGED_SOURCE.preview_at(hooks_path)?;
    let Some(hook_candidate) = hook_preview
        .files
        .first()
        .map(|file| file.candidate.as_str())
    else {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: "managed hook preview produced no candidate".to_owned(),
        });
    };
    let (settings, _) = statusline_candidate(settings_path)?;
    let settings_candidate = settings_json::render_json(AGENT, &settings)?;
    settings_json::commit_pair(
        AGENT,
        PendingWrite::required(settings_path, &settings_candidate),
        PendingWrite::required(hooks_path, hook_candidate),
        settings_original.as_deref(),
        hooks_original.as_deref(),
    )?;
    Ok(HookInstallReport {
        plugin_dir: None,
        agent: AGENT,
        files: report_files([
            (hooks_path, hooks_original.is_some()),
            (settings_path, settings_original.is_some()),
        ]),
        installed_events: event_names(),
    })
}

pub(super) fn preview(hooks_path: &Path, settings_path: &Path) -> Result<HookInstallPreview> {
    let hook_preview = COPILOT_MANAGED_SOURCE.preview_at(hooks_path)?;
    let settings_original = read_optional_file(AGENT, settings_path)?;
    let (settings, status_line_change) = statusline_candidate(settings_path)?;
    let mut files = hook_preview.files;
    files.push(HookInstallFilePreview {
        path: settings_path.to_path_buf(),
        existed: settings_original.is_some(),
        original: settings_original,
        candidate: settings_json::render_json(AGENT, &settings)?,
    });
    Ok(HookInstallPreview {
        agent: AGENT,
        files,
        planned_events: event_names(),
        status_line_change: Some(status_line_change),
        plugin_dir: None,
    })
}

pub(super) fn uninstall(hooks_path: &Path, settings_path: &Path) -> Result<HookUninstallReport> {
    uninstall_with(hooks_path, settings_path, |path| {
        COPILOT_MANAGED_SOURCE.uninstall_from(path)
    })
}

pub(super) fn uninstall_with(
    hooks_path: &Path,
    settings_path: &Path,
    remove_hook: impl FnOnce(&Path) -> Result<HookUninstallReport>,
) -> Result<HookUninstallReport> {
    let hooks_original = settings_json::read_optional_bytes(AGENT, hooks_path)?;
    let settings_original = settings_json::read_optional_bytes(AGENT, settings_path)?;
    let mut settings = settings_json::read_json_object(AGENT, settings_path)?;
    let stripped = super::super::managed_statusline::strip(&mut settings, &STATUS_LINE);
    let settings_candidate = stripped
        .then(|| settings_json::render_json(AGENT, &settings))
        .transpose()?;
    settings_json::commit_pair(
        AGENT,
        PendingWrite::optional(settings_path, settings_candidate.as_deref()),
        PendingWrite::optional(hooks_path, None),
        settings_original.as_deref(),
        hooks_original.as_deref(),
    )?;

    let hook_report = match remove_hook(hooks_path) {
        Ok(report) => report,
        Err(primary) => {
            let rollback = stripped.then(|| restore_settings(settings_path, &settings_original));
            return match rollback {
                Some(Err(rollback)) => Err(AgentErr::Install {
                    agent: AGENT,
                    reason: format!(
                        "removing {} failed ({primary}); restoring {} also failed ({rollback})",
                        hooks_path.display(),
                        settings_path.display(),
                    ),
                }),
                Some(Ok(())) | None => Err(primary),
            };
        }
    };
    Ok(HookUninstallReport {
        agent: AGENT,
        files: report_files([
            (hooks_path, hooks_original.is_some()),
            (settings_path, settings_original.is_some()),
        ]),
        removed_events: hook_report.removed_events,
    })
}

fn restore_settings(path: &Path, original: &Option<Vec<u8>>) -> Result<()> {
    let Some(original) = original else {
        return Ok(());
    };
    let original = std::str::from_utf8(original).map_err(|_| AgentErr::Install {
        agent: AGENT,
        reason: format!("cannot restore non-UTF-8 settings at {}", path.display()),
    })?;
    settings_json::commit_pair(
        AGENT,
        PendingWrite::required(path, original),
        PendingWrite::optional(path, None),
        Some(original.as_bytes()),
        Some(original.as_bytes()),
    )
}

fn statusline_candidate(
    path: &Path,
) -> Result<(Map<String, Value>, super::super::StatusLineChange)> {
    let mut root = settings_json::read_json_object(AGENT, path)?;
    if let Some(value) = root.get(STATUS_LINE.key_path[0]) {
        let compatible = value.as_object().is_some_and(|statusline| {
            super::super::managed_statusline::is_managed(&root, &STATUS_LINE)
                || (statusline.get("type").and_then(Value::as_str) == Some("command")
                    && statusline
                        .get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|command| !command.trim().is_empty()))
        });
        if !compatible {
            return Err(incompatible_statusline(path));
        }
    }
    let change = super::super::managed_statusline::classify(&root, &STATUS_LINE)
        .ok_or_else(|| incompatible_statusline(path))?;
    super::super::managed_statusline::upsert(&mut root, &STATUS_LINE);
    Ok((root, change))
}

fn incompatible_statusline(path: &Path) -> AgentErr {
    AgentErr::Install {
        agent: AGENT,
        reason: format!(
            "expected `statusLine` in {} to be a command-mode object (`{{\"type\":\"command\",\"command\":...}}`); move the incompatible value aside before installing RimZ",
            path.display()
        ),
    }
}

pub(super) fn installed(hooks_path: &Path, settings_path: &Path) -> bool {
    COPILOT_MANAGED_SOURCE.installed_at(hooks_path) && statusline_installed(settings_path)
}

pub(super) fn managed(hooks_path: &Path, settings_path: &Path) -> bool {
    COPILOT_MANAGED_SOURCE.managed_artifacts_at(hooks_path) || statusline_artifact(settings_path)
}

pub(super) fn statusline_installed(path: &Path) -> bool {
    read_jsonc_object(path).is_some_and(|root| {
        super::super::managed_statusline::is_managed(&root, &STATUS_LINE)
            && root
                .get(STATUS_LINE.key_path[0])
                .and_then(Value::as_object)
                .is_some_and(|statusline| {
                    statusline.get("type").and_then(Value::as_str) == Some("command")
                        && statusline.get("command").and_then(Value::as_str)
                            == Some(STATUS_LINE.command)
                })
    })
}

fn statusline_artifact(path: &Path) -> bool {
    read_jsonc_object(path).is_some_and(|root| {
        super::super::managed_statusline::is_managed(&root, &STATUS_LINE)
            || root
                .get(STATUS_LINE.key_path[0])
                .and_then(Value::as_object)
                .and_then(|statusline| statusline.get("command"))
                .and_then(Value::as_str)
                .is_some_and(|command| command.contains(RIMZ_STATUS_LINE_MARKER))
    })
}

pub(super) fn wrapped_statusline_command(path: &Path) -> Option<String> {
    let root = read_jsonc_object(path)?;
    let current = root
        .get(STATUS_LINE.key_path[0])
        .and_then(Value::as_object)
        .and_then(|statusline| statusline.get("command"))
        .and_then(Value::as_str)?;
    current.contains(RIMZ_STATUS_LINE_MARKER).then_some(())?;
    super::super::managed_statusline::wrapped_command(&root, &STATUS_LINE)
}

fn event_names() -> Vec<String> {
    COPILOT_HOOKS
        .iter()
        .map(|hook| hook.event.to_owned())
        .collect()
}
