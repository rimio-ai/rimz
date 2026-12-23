use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use tracing::warn;

use super::manifest::PluginManifest;
use super::probes::{resolve_dir, resolve_executable};
use super::{PluginAdapter, build_adapter};
use crate::agents::AgentDefinition;

static PLUGINS: LazyLock<Mutex<HashMap<PathBuf, &'static LoadedPlugins>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug)]
pub struct PluginLoadError {
    pub path: PathBuf,
    pub kind_hint: Option<String>,
    pub error: String,
}

impl std::fmt::Display for PluginLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.error)
    }
}

pub struct PluginDiagnostic {
    pub kind: String,
    pub path: PathBuf,
    pub valid: bool,
    pub error: Option<String>,
    pub setup_doc: Option<PathBuf>,
    pub probes: Vec<ProbeDiagnostic>,
}

pub struct ProbeDiagnostic {
    pub name: &'static str,
    pub command: String,
    pub present: bool,
    pub executable: bool,
}

pub struct LoadedPlugins {
    pub definitions: Vec<&'static AgentDefinition>,
    pub errors: Vec<PluginLoadError>,
    pub diagnostics: Vec<PluginDiagnostic>,
    pub(super) plugin_adapters: Vec<&'static PluginAdapter>,
}

pub fn loaded() -> &'static LoadedPlugins {
    loaded_for_root(&plugins_root())
}

fn loaded_for_root(root: &Path) -> &'static LoadedPlugins {
    let root = resolve_dir(root);
    if let Ok(cache) = PLUGINS.lock()
        && let Some(loaded) = cache.get(&root)
    {
        return loaded;
    }
    let loaded = load_from_root(&root);
    for error in &loaded.errors {
        warn!(path = %error.path.display(), error = %error.error, "agent plugin skipped");
    }
    let mut cache = PLUGINS.lock().unwrap_or_else(PoisonError::into_inner);
    cache
        .entry(root)
        .or_insert_with(|| Box::leak(Box::new(loaded)))
}

pub fn plugins_root() -> PathBuf {
    crate::disk::paths::rimz_home().join("agents.d")
}

pub fn load_from_root(root: &Path) -> LoadedPlugins {
    let root = resolve_dir(root);
    let mut manifest_paths = fs::read_dir(&root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("agent.toml"))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    manifest_paths.sort();

    let mut definitions = Vec::new();
    let mut plugin_adapters = Vec::new();
    let mut errors = Vec::new();
    let mut diagnostics = Vec::new();
    for path in manifest_paths {
        let kind_hint = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(ToOwned::to_owned);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                push_error(
                    &mut errors,
                    &mut diagnostics,
                    path,
                    kind_hint,
                    format!("cannot read manifest: {err}"),
                );
                continue;
            }
        };
        let manifest = match PluginManifest::parse(&path, &text) {
            Ok(manifest) => manifest,
            Err(error) => {
                push_error(&mut errors, &mut diagnostics, path, kind_hint, error);
                continue;
            }
        };
        let plugin_dir = resolve_dir(path.parent().unwrap_or_else(|| Path::new(".")));
        let diagnostic = valid_diagnostic(&path, &plugin_dir, &manifest);
        let adapter: &'static PluginAdapter = build_adapter(manifest, plugin_dir);
        let definition = Box::leak(Box::new(AgentDefinition::new(adapter)));
        if let Err(error) = definition.validate() {
            push_error(
                &mut errors,
                &mut diagnostics,
                path,
                kind_hint,
                error.to_string(),
            );
            continue;
        }
        diagnostics.push(diagnostic);
        plugin_adapters.push(adapter);
        definitions.push(&*definition);
    }
    LoadedPlugins {
        definitions,
        errors,
        diagnostics,
        plugin_adapters,
    }
}

fn push_error(
    errors: &mut Vec<PluginLoadError>,
    diagnostics: &mut Vec<PluginDiagnostic>,
    path: PathBuf,
    kind_hint: Option<String>,
    error: String,
) {
    diagnostics.push(PluginDiagnostic {
        kind: kind_hint.clone().unwrap_or_else(|| "unknown".into()),
        path: path.clone(),
        valid: false,
        error: Some(error.clone()),
        setup_doc: None,
        probes: Vec::new(),
    });
    errors.push(PluginLoadError {
        path,
        kind_hint,
        error,
    });
}

fn valid_diagnostic(path: &Path, plugin_dir: &Path, manifest: &PluginManifest) -> PluginDiagnostic {
    let probes = manifest
        .probes
        .declared()
        .map(|(kind, argv)| {
            let executable = resolve_executable(plugin_dir, &argv[0]);
            let resolved = if executable.components().count() > 1 || executable.is_absolute() {
                Some(executable)
            } else {
                crate::utils::env::which(&executable).ok()
            };
            let present = resolved.as_ref().is_some_and(|path| path.is_file());
            #[cfg(unix)]
            let executable_bit = resolved
                .as_ref()
                .and_then(|path| fs::metadata(path).ok())
                .is_some_and(|meta| {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                });
            #[cfg(not(unix))]
            let executable_bit = present;
            ProbeDiagnostic {
                name: kind.name(),
                command: argv.join(" "),
                present,
                executable: executable_bit,
            }
        })
        .collect();

    PluginDiagnostic {
        kind: manifest.kind.clone(),
        path: path.to_path_buf(),
        valid: true,
        error: None,
        setup_doc: Some(plugin_dir.join(&manifest.setup_doc)),
        probes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(root: &Path, kind: &str) {
        let dir = root.join(kind);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("README.md"), "setup").unwrap();
        fs::write(
            dir.join("agent.toml"),
            format!(
                "protocol = 1\n\
                 kind = \"{kind}\"\n\
                 display-name = \"{kind}\"\n\
                 process-names = [\"{kind}\"]\n\
                 emits = [\"session_start\"]\n\
                 setup-doc = \"README.md\"\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn loaded_for_root_isolates_distinct_plugin_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root_a = dir.path().join("home-a/agents.d");
        let root_b = dir.path().join("home-b/agents.d");
        write_plugin(&root_a, "alphabot");
        write_plugin(&root_b, "betabot");

        let first = loaded_for_root(&root_a);
        let second = loaded_for_root(&root_b);

        let kinds = |loaded: &LoadedPlugins| -> Vec<&str> {
            loaded
                .definitions
                .iter()
                .map(|def| def.spec().kind)
                .collect()
        };
        assert_eq!(kinds(first), ["alphabot"]);
        assert_eq!(kinds(second), ["betabot"]);
    }

    #[test]
    fn an_absolute_setup_doc_loads() {
        let root = tempfile::tempdir().unwrap();
        write_plugin(root.path(), "alphabot");
        let dir = root.path().join("alphabot");
        let manifest = dir.join("agent.toml");
        let readme = dir.join("README.md").display().to_string();
        let absolute = fs::read_to_string(&manifest)
            .unwrap()
            .replace("README.md", &readme);
        fs::write(&manifest, absolute).unwrap();

        let loaded = load_from_root(root.path());

        assert!(loaded.errors.is_empty());
        assert_eq!(loaded.definitions.len(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn relative_plugin_root_resolves_bundle_probes_and_launch_commands_to_absolute_paths() {
        use std::os::unix::fs::PermissionsExt;

        use crate::agents::capabilities::LaunchCapability as _;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("relbot");
        let probes = dir.join("probes");
        let bin_dir = dir.join("bin");
        fs::create_dir_all(&probes).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(dir.join("README.md"), "setup").unwrap();
        let version_probe = probes.join("version");
        fs::write(&version_probe, "#!/bin/sh\nprintf '2.0.0\\n'\n").unwrap();
        fs::set_permissions(&version_probe, fs::Permissions::from_mode(0o755)).unwrap();
        let bin = bin_dir.join("relbot");
        fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            dir.join("agent.toml"),
            r#"protocol = 1
kind = "relbot"
display-name = "Rel Bot"
process-names = ["relbot"]
emits = ["session_start"]
setup-doc = "README.md"

[launch]
bin = "./bin/relbot"
resume = ["./bin/relbot", "--resume", "{session_id}"]

[probes]
version = ["./probes/version"]
"#,
        )
        .unwrap();

        let cwd = std::env::current_dir().unwrap();
        let up_depth = cwd
            .components()
            .filter(|component| matches!(component, std::path::Component::Normal(_)))
            .count();
        let mut rel_root = PathBuf::new();
        for _ in 0..up_depth {
            rel_root.push("..");
        }
        rel_root.push(root.path().strip_prefix("/").unwrap());
        assert!(!rel_root.is_absolute());

        let report = super::super::check::check_from_root(&rel_root, "relbot", None, None)
            .expect("check under relative root");
        assert!(report.passed(), "relative-root probe check must pass");
        let loaded = load_from_root(&rel_root);
        let adapter = loaded.plugin_adapters[0];
        let launch = adapter.launch_command(&[], None).expect("launch argv");
        assert!(Path::new(&launch[0]).is_absolute(), "{launch:?}");
        let resume = adapter
            .resume_command("s1", Path::new("/tmp"))
            .expect("resume argv");
        assert!(Path::new(&resume[0]).is_absolute(), "{resume:?}");
    }

    #[test]
    fn load_from_root_resolves_relative_root_against_active_hook_frame() {
        let frame_root = tempfile::tempdir().unwrap();
        let agents_dir = frame_root.path().join("agents.d");
        write_plugin(&agents_dir, "framebot");

        let loaded = crate::utils::env::with_frame(
            std::collections::BTreeMap::new(),
            frame_root.path().to_path_buf(),
            || load_from_root(Path::new("agents.d")),
        );

        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(loaded.definitions.len(), 1);
        assert_eq!(loaded.definitions[0].spec().kind, "framebot");
        assert_eq!(
            loaded.plugin_adapters[0].plugin_dir,
            agents_dir.join("framebot")
        );
    }
}
