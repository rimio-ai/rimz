use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use super::{MUSE_HOOKS, MuseAdapter};
use crate::agents::capabilities::LaunchCapability;
use crate::agents::hook_types::{HOOK_ENV_EXTRA_NAMES, HOOK_ENV_NAMES};
use crate::agents::settings_json::{self, PendingWrite};
use crate::agents::version::{CliVersion, probe_cli_version_with};
use crate::agents::{
    AgentErr, HookInstallFilePreview, HookInstallFileReport, HookInstallPreview, HookInstallReport,
    HookUninstallReport, ManagedIntegration, Result, provider_file, read_optional_file,
};

const AGENT: &str = "muse";
pub(super) const MIN_SUPPORTED_CLI: CliVersion = CliVersion::new(1, 4, 9);
const HOOK_TIMEOUT: i64 = 4;

pub(super) struct MuseManagedIntegration;

impl ManagedIntegration for MuseManagedIntegration {
    fn install(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallReport> {
        install_at(&home(env)?, installed_cli_version().as_deref())
    }

    fn preview(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        preview_at(&home(env)?, installed_cli_version().as_deref())
    }

    fn uninstall(&self, env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        uninstall_at(&home(env)?)
    }

    fn installed(&self, env: &BTreeMap<String, String>) -> bool {
        let Ok(home) = home(env) else {
            return false;
        };
        let Ok(settings) = settings_json::read_json_object(AGENT, &home.join("settings.json"))
        else {
            return false;
        };
        settings_installed(&settings, &home)
            && render_hooks().is_ok_and(|canonical| {
                std::fs::read_to_string(home.join("rimz-hooks.json"))
                    .is_ok_and(|text| text == canonical)
            })
    }

    fn managed_artifacts_present(&self, env: &BTreeMap<String, String>) -> bool {
        home(env).is_ok_and(|home| {
            home.join("rimz-hooks.json").exists()
                || settings_json::read_json_object(AGENT, &home.join("settings.json"))
                    .is_ok_and(|settings| owns_settings(&settings, &home))
        })
    }

    fn outdated_files(
        &self,
        env: &BTreeMap<String, String>,
        _options: crate::agents::HookInstallOptions,
    ) -> Vec<PathBuf> {
        if !self.managed_artifacts_present(env) || self.installed(env) {
            return Vec::new();
        }
        let Ok(home) = home(env) else {
            return Vec::new();
        };
        let (Ok(settings), Ok(_), Ok(hooks)) = (
            settings_json::read_json_object(AGENT, &home.join("settings.json")),
            settings_candidate(&home),
            render_hooks(),
        ) else {
            return Vec::new();
        };
        let mut files = Vec::new();
        let hooks_path = home.join("rimz-hooks.json");
        if read_optional_file(AGENT, &hooks_path)
            .is_ok_and(|original| original.as_deref() != Some(hooks.as_str()))
        {
            files.push(hooks_path);
        }
        if !settings_installed(&settings, &home) {
            files.push(home.join("settings.json"));
        }
        files
    }

    fn install_blocker(&self, env: &BTreeMap<String, String>) -> Option<String> {
        self.preview(env, crate::agents::HookInstallOptions::default())
            .err()
            .map(|error| error.to_string())
    }

    fn wiring_input_paths(
        &self,
        _spec: &crate::agents::AgentSpec,
        env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        home(env)
            .map(|home| vec![home.join("rimz-hooks.json"), home.join("settings.json")])
            .unwrap_or_default()
    }
}

fn home(env: &BTreeMap<String, String>) -> Result<PathBuf> {
    MuseAdapter
        .config_home(env)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| AgentErr::Install {
            agent: AGENT,
            reason: "set an absolute XDG_CONFIG_HOME or HOME to resolve Muse settings.json"
                .to_owned(),
        })
}

fn version_error(found: &str) -> AgentErr {
    AgentErr::Install {
        agent: AGENT,
        reason: format!(
            "Muse Code {MIN_SUPPORTED_CLI} or later is required (found {found}); update Muse to {MIN_SUPPORTED_CLI} or later"
        ),
    }
}

fn installed_cli_version() -> Option<String> {
    probe_cli_version_with("muse", |stdout, stderr| {
        [stdout, stderr]
            .into_iter()
            .map(str::trim)
            .find(|text| !text.is_empty())
            .map(|text| {
                text.strip_prefix("Muse Code ")
                    .unwrap_or(text)
                    .split_whitespace()
                    .next()
                    .unwrap_or(text)
                    .to_owned()
            })
    })
}

fn refuse_old_cli(found: Option<&str>) -> Result<()> {
    found
        .and_then(|found| found.parse::<CliVersion>().ok())
        .filter(|version| *version >= MIN_SUPPORTED_CLI)
        .map(|_| ())
        .ok_or_else(|| version_error(found.unwrap_or("unavailable or unparseable")))
}

pub(super) fn passthrough_names() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names: BTreeSet<_> = HOOK_ENV_NAMES
            .iter()
            .chain(HOOK_ENV_EXTRA_NAMES)
            .copied()
            .collect();
        names.extend(["MUSE_SESSION_ID", "MUSE_THREAD_ID"]);
        names.remove("RIMZ_AGENT_PID");
        names.remove("RIMZ_HOOK_OWNER_KIND");
        names.remove("SHELL");
        names.into_iter().collect()
    })
}

fn render_hooks() -> Result<String> {
    let mut hooks = Map::new();
    for event in MUSE_HOOKS {
        let mut handler = json!({"type": "command", "command": "rimz hooks feed --source muse", "timeout": HOOK_TIMEOUT});
        if event.event == "Interrupt" {
            handler["async"] = json!(true);
        }
        hooks.insert(event.event.to_owned(), json!([{"hooks": [handler]}]));
    }
    settings_json::render_json(
        AGENT,
        &Map::from_iter([("hooks".to_owned(), Value::Object(hooks))]),
    )
}

fn owns_settings(settings: &Map<String, Value>, home: &Path) -> bool {
    settings
        .get("managed_hooks_path")
        .and_then(Value::as_str)
        .is_some_and(|path| Path::new(path) == home.join("rimz-hooks.json"))
}

fn has_required_env_vars(settings: &Map<String, Value>) -> bool {
    settings
        .get("managed_hooks_env_vars")
        .and_then(Value::as_array)
        .is_some_and(|names| {
            let names: BTreeSet<_> = names.iter().filter_map(Value::as_str).collect();
            passthrough_names().iter().all(|name| names.contains(name))
        })
}

fn settings_installed(settings: &Map<String, Value>, home: &Path) -> bool {
    settings.get("schema_version") == Some(&json!(1))
        && owns_settings(settings, home)
        && has_required_env_vars(settings)
}

fn read_settings(path: &Path) -> Result<(Option<String>, Map<String, Value>)> {
    let original = read_optional_file(AGENT, path)?;
    let settings = match original.as_deref() {
        Some(text) => settings_json::parse_json_object(AGENT, path, text)?,
        None => Map::new(),
    };
    Ok((original, settings))
}

fn settings_candidate(home: &Path) -> Result<(Option<String>, Map<String, Value>)> {
    let path = home.join("settings.json");
    let (original, mut settings) = read_settings(&path)?;
    if original.is_some() && settings.get("schema_version") != Some(&json!(1)) {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "{} requires schema_version: 1; Muse refuses it as it stands; fix the settings file before installing",
                path.display()
            ),
        });
    }
    if settings
        .get("managed_hooks_path")
        .is_some_and(|path| !path.is_null())
        && !owns_settings(&settings, home)
    {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "{} names managed_hooks_path {}; RimZ will not replace another managed hooks source; remove that setting to use RimZ hooks",
                path.display(),
                settings["managed_hooks_path"]
            ),
        });
    }
    let mut env_vars: BTreeSet<String> = settings
        .get("managed_hooks_env_vars")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    env_vars.extend(passthrough_names().iter().map(|name| (*name).to_owned()));
    settings.insert("schema_version".to_owned(), json!(1));
    settings.insert(
        "managed_hooks_path".to_owned(),
        json!(home.join("rimz-hooks.json")),
    );
    settings.insert(
        "managed_hooks_env_vars".to_owned(),
        json!(env_vars.into_iter().collect::<Vec<_>>()),
    );
    Ok((original, settings))
}

pub(super) fn preview_at(home: &Path, version: Option<&str>) -> Result<HookInstallPreview> {
    refuse_old_cli(version)?;
    let (original_settings, settings) = settings_candidate(home)?;
    let hooks_path = home.join("rimz-hooks.json");
    let hooks = render_hooks()?;
    let rendered = settings_json::render_json(AGENT, &settings)?;
    let original_hooks = read_optional_file(AGENT, &hooks_path)?;
    let file = |path, original: Option<String>, candidate| HookInstallFilePreview {
        existed: original.is_some(),
        path,
        original,
        candidate,
    };
    Ok(HookInstallPreview {
        agent: AGENT,
        files: vec![
            file(hooks_path, original_hooks, hooks),
            file(home.join("settings.json"), original_settings, rendered),
        ],
        planned_events: event_names(),
        status_line_change: None,
        plugin_dir: None,
    })
}

pub(super) fn install_at(home: &Path, version: Option<&str>) -> Result<HookInstallReport> {
    let preview = preview_at(home, version)?;
    let hooks = &preview.files[0];
    let settings = &preview.files[1];
    settings_json::commit_pair(
        AGENT,
        PendingWrite::required(&hooks.path, &hooks.candidate),
        PendingWrite::required(&settings.path, &settings.candidate),
        hooks.original.as_deref().map(str::as_bytes),
        settings.original.as_deref().map(str::as_bytes),
    )?;
    Ok(HookInstallReport {
        plugin_dir: None,
        agent: AGENT,
        files: preview
            .files
            .into_iter()
            .map(|file| HookInstallFileReport {
                path: file.path,
                existed: file.existed,
            })
            .collect(),
        installed_events: preview.planned_events,
    })
}

pub(super) fn uninstall_at(home: &Path) -> Result<HookUninstallReport> {
    let path = home.join("settings.json");
    let hooks_path = home.join("rimz-hooks.json");
    let (original, mut settings) = read_settings(&path)?;
    if owns_settings(&settings, home) {
        settings.remove("managed_hooks_path");
        settings.remove("managed_hooks_env_vars");
        settings_json::write_json(AGENT, &path, &settings)?;
    }
    let hooks_existed = hooks_path.exists();
    provider_file::remove_file(&hooks_path)?;
    Ok(HookUninstallReport {
        agent: AGENT,
        files: vec![
            HookInstallFileReport {
                path: hooks_path,
                existed: hooks_existed,
            },
            HookInstallFileReport {
                path,
                existed: original.is_some(),
            },
        ],
        removed_events: if hooks_existed {
            event_names()
        } else {
            Vec::new()
        },
    })
}

fn event_names() -> Vec<String> {
    MUSE_HOOKS
        .iter()
        .map(|event| event.event.to_owned())
        .collect()
}
