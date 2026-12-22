use std::path::{Path, PathBuf};

use super::definition::{AgentSpec, BinIdentity};
use super::{AgentErr, Result, version};

pub(super) fn probe_descriptor_version(
    definition: &AgentSpec,
    parse: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<String> {
    probe_descriptor_version_with_locator(definition, parse, locate_binary)
}

fn probe_descriptor_version_with_locator(
    definition: &AgentSpec,
    parse: &dyn Fn(&str, &str) -> Option<String>,
    locate: impl FnOnce(&AgentSpec) -> Option<PathBuf>,
) -> Option<String> {
    let binary = locate(definition)?;
    version::probe_cli_version_with(binary, parse)
}

pub fn locate_binary(definition: &AgentSpec) -> Option<PathBuf> {
    #[cfg(test)]
    if crate::proc::replay::is_active() {
        return definition.bin_names.first().map(PathBuf::from);
    }
    for name in definition.bin_names {
        if let Some(identity) = definition.ambiguous_bin_identity(name) {
            let matched = first_matching_identity(
                crate::utils::env::which_all(name)
                    .ok()
                    .into_iter()
                    .flatten(),
                identity,
            );
            if matched.is_some() {
                return matched;
            }
        } else if let Ok(path) = crate::utils::env::which(name) {
            return Some(path);
        }
    }
    let home = PathBuf::from(crate::utils::env::var_os("HOME").filter(|value| !value.is_empty())?);
    binary_in_install_dirs(definition, &home)
}

fn first_matching_identity(
    candidates: impl IntoIterator<Item = PathBuf>,
    identity: &BinIdentity,
) -> Option<PathBuf> {
    candidates
        .into_iter()
        .find(|candidate| binary_has_identity(candidate, identity))
}

fn binary_has_identity(candidate: &Path, identity: &BinIdentity) -> bool {
    version::probe_cli_version_with(candidate, |stdout, stderr| {
        (identity.verify)(stdout, stderr).then(String::new)
    })
    .is_some()
}

fn binary_in_install_dirs(definition: &AgentSpec, home: &Path) -> Option<PathBuf> {
    definition.extra_bin_dirs.iter().find_map(|dir| {
        definition.bin_names.iter().find_map(|name| {
            let candidate = home.join(dir).join(name);
            if !candidate.is_file() {
                return None;
            }
            match definition.ambiguous_bin_identity(name) {
                Some(identity) => binary_has_identity(&candidate, identity).then_some(candidate),
                None => Some(candidate),
            }
        })
    })
}

pub(super) fn agent_config_path(
    agent: &'static str,
    override_env: &str,
    rel: &Path,
) -> Result<PathBuf> {
    config_path_from(agent, override_env, rel, |key| {
        crate::utils::env::var_os(key)
    })
}

pub(super) fn agent_config_path_in(
    agent: &'static str,
    override_env: &str,
    rel: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<PathBuf> {
    config_path_from(agent, override_env, rel, |key| env.get(key).map(Into::into))
}

fn config_path_from(
    agent: &'static str,
    override_env: &str,
    rel: &Path,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    if let Some(raw) = var(override_env).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(raw));
    }
    let home = var("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| AgentErr::Install {
            agent,
            reason: format!("$HOME is not set; cannot resolve ~/{}", rel.display()),
        })?;
    Ok(home.join(rel))
}

pub(super) fn read_optional_file(agent: &'static str, path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AgentErr::InstallIo {
            agent,
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::spec_by_kind;

    #[test]
    fn binary_resolves_from_a_known_install_dir_off_path() {
        let home = tempfile::tempdir().unwrap();
        let opencode = spec_by_kind("opencode").unwrap();
        assert_eq!(binary_in_install_dirs(opencode, home.path()), None);
        let bin_dir = home.path().join(".opencode/bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("opencode");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        assert_eq!(binary_in_install_dirs(opencode, home.path()), Some(bin));
        let claude = spec_by_kind("claude").unwrap();
        assert_eq!(binary_in_install_dirs(claude, home.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_uses_the_located_install_dir_binary() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let opencode = spec_by_kind("opencode").unwrap();
        let bin_dir = home.path().join(".opencode/bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("opencode");
        std::fs::write(&bin, b"#!/bin/sh\nprintf 'opencode 1.17.7\\n'\n").unwrap();
        let mut permissions = std::fs::metadata(&bin).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&bin, permissions).unwrap();

        let version = probe_descriptor_version_with_locator(
            opencode,
            &|stdout, stderr| {
                let version = version::conventional_cli_version(stdout, stderr)?;
                Some(format!("selected:{version}"))
            },
            |definition| binary_in_install_dirs(definition, home.path()),
        );

        assert_eq!(version.as_deref(), Some("selected:1.17.7"));
    }

    #[cfg(unix)]
    #[test]
    fn ambiguous_name_resolves_by_provider_identity_not_first_on_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, banner: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\nprintf '{banner}\\n'\n")).unwrap();
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
            path
        };
        let other = make("other-agent", "other 0.2.106 (bde89716f6) [stable]");
        let ours = make("our-agent", "2026.07.17-3e2a980");

        let identity = &BinIdentity {
            ambiguous: &["agent"],
            verify: |stdout, _| stdout.trim().starts_with("2026."),
        };

        assert!(!binary_has_identity(&other, identity));
        assert!(binary_has_identity(&ours, identity));
        assert_eq!(
            first_matching_identity([other.clone(), ours.clone()], identity),
            Some(ours),
        );
        assert_eq!(first_matching_identity([other], identity), None);
    }
}
