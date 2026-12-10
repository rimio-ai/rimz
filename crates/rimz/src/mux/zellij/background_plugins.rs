//! Read-only resolution of the background plugins a birth layout must preserve.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kdl::{KdlDocument, KdlNode};

use crate::mux::CommandSpec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DefaultBackgroundPlugins {
    /// Zellij 0.44.2 through 0.45.x built-in default: `zellij:link`.
    Link,
    /// Zellij 0.46.0+ built-in default: `"zellij:bars" { role "link"; }`.
    BarsLink,
}

pub(super) fn resolve(
    spec: &CommandSpec,
    cwd: &Path,
    defaults: DefaultBackgroundPlugins,
) -> Option<KdlDocument> {
    resolve_with(cwd, defaults, |key| {
        effective_env(spec, key, |key| crate::utils::env::var_os(key))
    })
}

fn effective_env(
    spec: &CommandSpec,
    key: &str,
    inherited: impl Fn(&str) -> Option<OsString>,
) -> Option<OsString> {
    if let Some(value) = spec.env.get(key) {
        return Some(value.into());
    }
    if spec.env_remove.contains(key) {
        return None;
    }
    inherited(key)
}

fn resolve_with(
    cwd: &Path,
    defaults: DefaultBackgroundPlugins,
    env: impl Fn(&str) -> Option<OsString>,
) -> Option<KdlDocument> {
    let explicit = env("ZELLIJ_CONFIG_FILE");
    let path = if let Some(path) = &explicit {
        cwd.join(path)
    } else {
        let directory = env("ZELLIJ_CONFIG_DIR").map(PathBuf::from).or_else(|| {
            let home = env("HOME").map(PathBuf::from);
            #[cfg(target_os = "macos")]
            let platform = home.as_ref().map(|home| {
                home.join("Library/Application Support/org.Zellij-Contributors.Zellij")
            });
            #[cfg(not(target_os = "macos"))]
            let platform = env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join("zellij"))
                .or_else(|| home.as_ref().map(|home| home.join(".config/zellij")));
            [
                home.as_ref().map(|home| home.join(".config/zellij")),
                platform,
                Some(PathBuf::from("/etc/zellij")),
            ]
            .into_iter()
            .flatten()
            .map(|path| cwd.join(path))
            .find(|path| path.exists())
        });
        let Some(directory) = directory else {
            return Some(from_config(&KdlDocument::new(), defaults));
        };
        cwd.join(directory).join("config.kdl")
    };
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => {
            return Some(from_config(&KdlDocument::new(), defaults));
        }
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "reading Zellij background plugins failed; keeping the pipe load route");
            return None;
        }
    };
    match raw.parse::<KdlDocument>() {
        Ok(config) => Some(from_config(&config, defaults)),
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "parsing Zellij background plugins failed; keeping the pipe load route");
            None
        }
    }
}

pub(super) fn from_config(config: &KdlDocument, defaults: DefaultBackgroundPlugins) -> KdlDocument {
    if let Some(block) = config.get("load_plugins") {
        return block.children().cloned().unwrap_or_default();
    }
    let mut plugins = KdlDocument::new();
    match defaults {
        DefaultBackgroundPlugins::Link => {
            plugins.nodes_mut().push(KdlNode::new("zellij:link"));
        }
        DefaultBackgroundPlugins::BarsLink => {
            let mut node = KdlNode::new("zellij:bars");
            node.name_mut()
                .set_repr(kdl::KdlValue::String("zellij:bars".to_owned()).to_string());
            let mut children = KdlDocument::new();
            let mut role = KdlNode::new("role");
            role.push("link");
            children.nodes_mut().push(role);
            node.set_children(children);
            plugins.nodes_mut().push(node);
        }
    }
    plugins
}

#[cfg(test)]
#[path = "background_plugins_tests.rs"]
mod tests;
