use std::path::PathBuf;

use crate::ids::MuxName;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessDomain {
    rimz_home: PathBuf,
    runtime_home: PathBuf,
    zellij_socket_base: PathBuf,
    tmux_socket: PathBuf,
}

impl ProcessDomain {
    pub(crate) fn required_paths(env: &std::collections::BTreeMap<String, String>) -> Vec<PathBuf> {
        let domain = Self::from_env_map(env);
        let mut paths = vec![
            domain.rimz_home,
            domain.runtime_home,
            domain.zellij_socket_base,
        ];
        if let Some(parent) = domain.tmux_socket.parent() {
            paths.push(parent.to_path_buf());
        }
        paths
    }

    pub(crate) fn zellij_socket_base(env: &std::collections::BTreeMap<String, String>) -> PathBuf {
        Self::from_env_map(env).zellij_socket_base
    }

    fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        Self::from_env(
            |key| env.get(key).filter(|value| !value.is_empty()).cloned(),
            crate::proc::own_uid().unwrap_or_default(),
        )
    }

    pub fn current() -> Self {
        Self::from_env(
            |key| {
                crate::utils::env::var(key)
                    .ok()
                    .filter(|value| !value.is_empty())
            },
            crate::proc::own_uid().unwrap_or_default(),
        )
    }

    fn of_process(pid: u32) -> Option<Self> {
        let environment = crate::proc::environ(pid)?;
        Some(Self::from_env(
            |key| {
                environment
                    .iter()
                    .find_map(|(candidate, value)| (candidate == key).then(|| value.clone()))
                    .filter(|value| !value.is_empty())
            },
            crate::proc::own_uid().unwrap_or_default(),
        ))
    }

    fn same_world(&self, other: &Self) -> bool {
        self.rimz_home == other.rimz_home && self.runtime_home == other.runtime_home
    }

    pub fn same_world_as_process(&self, pid: u32) -> bool {
        Self::of_process(pid).is_some_and(|other| self.same_world(&other))
    }

    fn same_mux_endpoint(&self, other: &Self, mux: MuxName) -> bool {
        self.same_world(other)
            && match mux {
                MuxName::Zellij => self.zellij_socket_base == other.zellij_socket_base,
                MuxName::Tmux => self.tmux_socket == other.tmux_socket,
            }
    }

    pub fn same_mux_endpoint_as_process(&self, pid: u32, mux: MuxName) -> bool {
        Self::of_process(pid).is_some_and(|other| self.same_mux_endpoint(&other, mux))
    }

    fn from_env(get: impl Fn(&str) -> Option<String>, uid: u32) -> Self {
        let path = |key| get(key).map(PathBuf::from);
        let tmpdir = path("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
        let xdg_runtime = path("XDG_RUNTIME_DIR");
        let rimz_home = crate::disk::paths::rimz_home_from(
            path("RIMZ_HOME").as_deref(),
            path("HOME").as_deref(),
            &tmpdir,
        );
        let runtime_home = crate::disk::paths::runtime_home_from(xdg_runtime.as_deref(), uid);
        let zellij_socket_base = crate::mux::zellij::socket::socket_base_from(
            path("ZELLIJ_SOCKET_DIR").as_deref(),
            xdg_runtime.as_deref(),
            &tmpdir,
            &uid.to_string(),
        );
        let tmux_socket = get("TMUX")
            .as_deref()
            .and_then(crate::mux::tmux::socket_path_from_tmux_var)
            .unwrap_or_else(|| crate::mux::tmux::managed_server_socket_path_under(&runtime_home));
        Self {
            rimz_home,
            runtime_home,
            zellij_socket_base,
            tmux_socket,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::*;

    const UID: u32 = 1_000;

    fn domain(values: &[(&str, &str)]) -> ProcessDomain {
        let environment = values.iter().copied().collect::<HashMap<_, _>>();
        ProcessDomain::from_env(
            |key| environment.get(key).map(|value| (*value).to_owned()),
            UID,
        )
    }

    fn host() -> ProcessDomain {
        domain(&[
            ("HOME", "/home/user"),
            ("XDG_STATE_HOME", "/home/user/.local/state"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("TMUX_TMPDIR", "/tmp"),
        ])
    }

    #[test]
    fn sandbox_is_a_foreign_world() {
        let sandbox = domain(&[
            ("HOME", "/tmp/rimz-sandbox-X/home"),
            ("XDG_STATE_HOME", "/tmp/rimz-sandbox-X/state"),
            ("XDG_RUNTIME_DIR", "/tmp/rimz-sandbox-X/runtime"),
            ("TMUX_TMPDIR", "/tmp/rimz-sandbox-X/tmux"),
            ("TMPDIR", "/tmp/rimz-sandbox-X/tmp"),
        ]);

        assert!(!host().same_world(&sandbox));
    }

    #[test]
    fn missing_runtime_root_is_a_foreign_world() {
        let without_runtime = domain(&[
            ("HOME", "/home/user"),
            ("XDG_STATE_HOME", "/home/user/.local/state"),
            ("TMUX_TMPDIR", "/tmp"),
        ]);

        assert!(!host().same_world(&without_runtime));
    }

    #[test]
    fn mux_endpoint_comparison_uses_only_the_selected_mux() {
        let alternate_zellij = domain(&[
            ("HOME", "/home/user"),
            ("XDG_STATE_HOME", "/home/user/.local/state"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("ZELLIJ_SOCKET_DIR", "/tmp/alternate-zellij"),
            ("TMUX_TMPDIR", "/tmp"),
        ]);
        let host = host();

        assert!(host.same_world(&alternate_zellij));
        assert!(!host.same_mux_endpoint(&alternate_zellij, MuxName::Zellij));
        assert!(host.same_mux_endpoint(&alternate_zellij, MuxName::Tmux));
    }

    #[test]
    fn explicit_managed_tmux_socket_matches_the_fallback() {
        let managed = crate::mux::tmux::managed_server_socket_path_under(
            &crate::disk::paths::runtime_home_from(Some(Path::new("/run/user/1000")), UID),
        );
        let explicit = domain(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("TMUX", &format!("{},123,0", managed.display())),
        ]);
        let fallback = domain(&[("XDG_RUNTIME_DIR", "/run/user/1000")]);

        assert!(explicit.same_mux_endpoint(&fallback, MuxName::Tmux));
    }

    #[test]
    fn the_legacy_default_server_is_a_foreign_tmux_endpoint() {
        let ambient = domain(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("TMUX", "/tmp/tmux-1000/default,123,0"),
        ]);
        let managed = domain(&[("XDG_RUNTIME_DIR", "/run/user/1000")]);

        assert!(ambient.same_world(&managed));
        assert!(!ambient.same_mux_endpoint(&managed, MuxName::Tmux));
    }

    #[test]
    fn all_defaults_are_equal() {
        let left = domain(&[]);
        let right = domain(&[]);

        assert!(left.same_world(&right));
        assert!(left.same_mux_endpoint(&right, MuxName::Zellij));
        assert!(left.same_mux_endpoint(&right, MuxName::Tmux));
    }

    #[test]
    fn a_launch_moving_tmpdir_keeps_world_and_pinned_zellij_endpoint() {
        let wrapper = [
            ("HOME", "/home/u"),
            ("RIMZ_HOME", "/home/u/.rimz"),
            ("TMPDIR", "/var/folders/t"),
        ];
        let launcher = domain(&wrapper);
        let base = launcher.zellij_socket_base.to_str().unwrap();
        let unit = "/home/u/.rimz/ws/w/tmp/otter";
        let with_runtime = |tmpdir| {
            domain(&[
                ("HOME", "/home/u"),
                ("RIMZ_HOME", "/home/u/.rimz"),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("TMPDIR", tmpdir),
            ])
        };
        assert!(with_runtime("/var/folders/t").same_world(&with_runtime(unit)));

        let agent = |pin: Option<&str>| {
            let mut values = vec![
                ("HOME", "/home/u"),
                ("RIMZ_HOME", "/home/u/.rimz"),
                ("TMPDIR", unit),
            ];
            values.extend(pin.map(|base| ("ZELLIJ_SOCKET_DIR", base)));
            domain(&values)
        };
        assert!(launcher.same_mux_endpoint(&agent(Some(base)), MuxName::Zellij));
        assert!(launcher.same_mux_endpoint(&agent(Some(base)), MuxName::Tmux));
        assert!(
            !launcher.same_mux_endpoint(&agent(None), MuxName::Zellij),
            "without the pin, zellij falls back to the moved TMPDIR"
        );

        let restored = domain(&[
            ("HOME", "/home/u"),
            ("RIMZ_HOME", "/home/u/.rimz"),
            ("TMPDIR", "/var/folders/t"),
            ("ZELLIJ_SOCKET_DIR", base),
        ]);
        assert!(launcher.same_mux_endpoint(&restored, MuxName::Zellij));
        assert!(launcher.same_world(&restored));
    }

    #[test]
    fn default_rimz_home_uses_the_tmpdir_fallback() {
        let default = domain(&[]);
        assert_eq!(default.rimz_home, std::path::Path::new("/tmp/rimz-home"));
    }

    #[test]
    fn a_different_rimz_home_is_a_foreign_world() {
        let host = domain(&[("HOME", "/home/u"), ("XDG_RUNTIME_DIR", "/run/user/1000")]);
        let explicit = domain(&[
            ("HOME", "/home/other"),
            ("RIMZ_HOME", "/home/u/.rimz"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]);
        let sandbox = domain(&[
            ("HOME", "/home/u"),
            ("RIMZ_HOME", "/tmp/sandbox/.rimz"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]);

        assert!(host.same_world(&explicit));
        assert!(!host.same_world(&sandbox));
    }
}
