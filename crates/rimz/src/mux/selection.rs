use std::collections::HashSet;

use super::{MuxErr, Result};
use crate::ids::MuxName;

pub(crate) struct LiveSessions {
    zellij: HashSet<String>,
    tmux: HashSet<String>,
}

impl LiveSessions {
    pub(crate) fn probe() -> Self {
        let names = |mux| -> HashSet<String> {
            crate::mux::backend_for(mux)
                .list_sessions()
                .unwrap_or_default()
                .into_iter()
                .collect()
        };
        Self {
            zellij: names(MuxName::Zellij),
            tmux: names(MuxName::Tmux),
        }
    }

    pub(crate) fn mux_of(&self, session: &str) -> Option<MuxName> {
        if self.zellij.contains(session) {
            Some(MuxName::Zellij)
        } else if self.tmux.contains(session) {
            Some(MuxName::Tmux)
        } else {
            None
        }
    }
}

fn select_backend(
    explicit: Option<MuxName>,
    env_mux: Option<MuxName>,
    configured_default: Option<MuxName>,
    zellij_installed: bool,
    tmux_installed: bool,
) -> Result<MuxName> {
    if let Some(mux) = explicit {
        return Ok(mux);
    }
    if let Some(mux) = env_mux {
        return Ok(mux);
    }
    if let Some(mux) = configured_default {
        let installed = match mux {
            MuxName::Zellij => zellij_installed,
            MuxName::Tmux => tmux_installed,
        };
        if installed {
            return Ok(mux);
        }
        tracing::warn!(%mux, "configured default backend is not installed; auto-detecting");
    }
    match (zellij_installed, tmux_installed) {
        (_, true) => Ok(MuxName::Tmux),
        (true, false) => Ok(MuxName::Zellij),
        (false, false) => Err(MuxErr::NoMuxFound),
    }
}

pub fn enclosing_mux() -> Option<MuxName> {
    detect_env_mux_with(|name| crate::utils::env::var_os(name))
}

pub fn is_installed(mux: MuxName) -> bool {
    crate::utils::env::which(mux.as_str()).is_ok()
}

fn detect_env_mux_with(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<MuxName> {
    let present = |key: &str| get(key).is_some_and(|value| !value.is_empty());
    if present("ZELLIJ") || present("ZELLIJ_PANE_ID") {
        Some(MuxName::Zellij)
    } else if present("TMUX") || present("TMUX_PANE") {
        Some(MuxName::Tmux)
    } else {
        None
    }
}

pub fn auto_detect_backend(explicit: Option<MuxName>) -> Result<MuxName> {
    let env_mux = enclosing_mux();
    if explicit.is_some() || env_mux.is_some() {
        return select_backend(explicit, env_mux, None, false, false);
    }
    select_backend(
        None,
        None,
        crate::config::MachineConfig::load_settings_lenient()
            .mux
            .default,
        is_installed(MuxName::Zellij),
        is_installed(MuxName::Tmux),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_environment_selects_the_backend_without_a_pane() {
        for (names, expected) in [
            (vec!["ZELLIJ"], Some(MuxName::Zellij)),
            (vec!["TMUX"], Some(MuxName::Tmux)),
            (vec!["ZELLIJ", "TMUX"], Some(MuxName::Zellij)),
            (vec![], None),
            (vec!["ZELLIJ_PANE_ID"], Some(MuxName::Zellij)),
            (vec!["TMUX_PANE"], Some(MuxName::Tmux)),
        ] {
            assert_eq!(
                detect_env_mux_with(|name| names.contains(&name).then(|| "1".into())),
                expected,
                "{names:?}"
            );
        }
    }

    #[test]
    fn empty_environment_variables_do_not_select_a_backend() {
        for (entries, expected) in [
            (vec![("ZELLIJ", "")], None),
            (vec![("ZELLIJ_PANE_ID", "")], None),
            (vec![("TMUX", "")], None),
            (vec![("TMUX_PANE", "")], None),
            (
                vec![("ZELLIJ", ""), ("TMUX", "/tmp/tmux-1000/default,1,0")],
                Some(MuxName::Tmux),
            ),
            (
                vec![("ZELLIJ_PANE_ID", ""), ("TMUX_PANE", "%1")],
                Some(MuxName::Tmux),
            ),
        ] {
            assert_eq!(
                detect_env_mux_with(|name| {
                    entries
                        .iter()
                        .find_map(|(key, value)| (*key == name).then(|| (*value).into()))
                }),
                expected,
                "{entries:?}"
            );
        }
    }

    #[test]
    fn live_sessions_resolve_with_zellij_first_precedence() {
        let live = LiveSessions {
            zellij: HashSet::from(["shared".to_owned(), "zellij".to_owned()]),
            tmux: HashSet::from(["shared".to_owned(), "tmux".to_owned()]),
        };

        assert_eq!(live.mux_of("shared"), Some(MuxName::Zellij));
        assert_eq!(live.mux_of("zellij"), Some(MuxName::Zellij));
        assert_eq!(live.mux_of("tmux"), Some(MuxName::Tmux));
        assert_eq!(live.mux_of("missing"), None);
    }

    fn select(
        explicit: Option<MuxName>,
        env_mux: Option<MuxName>,
        configured_default: Option<MuxName>,
        zellij_installed: bool,
        tmux_installed: bool,
    ) -> Result<MuxName> {
        select_backend(
            explicit,
            env_mux,
            configured_default,
            zellij_installed,
            tmux_installed,
        )
    }

    #[test]
    fn explicit_flag_wins_over_everything() {
        assert_eq!(
            select(
                Some(MuxName::Zellij),
                Some(MuxName::Tmux),
                Some(MuxName::Tmux),
                false,
                false,
            )
            .expect("select explicit"),
            MuxName::Zellij
        );
    }

    #[test]
    fn active_env_wins_over_config_and_binaries() {
        assert_eq!(
            select(
                None,
                Some(MuxName::Zellij),
                Some(MuxName::Tmux),
                false,
                true,
            )
            .expect("select env"),
            MuxName::Zellij
        );
    }

    #[test]
    fn configured_default_is_used_when_installed() {
        assert_eq!(
            select(None, None, Some(MuxName::Zellij), true, true).expect("select default"),
            MuxName::Zellij
        );
        assert_eq!(
            select(None, None, Some(MuxName::Tmux), true, true).expect("select default"),
            MuxName::Tmux
        );
    }

    #[test]
    fn configured_default_falls_back_when_not_installed() {
        assert_eq!(
            select(None, None, Some(MuxName::Zellij), false, true).unwrap(),
            MuxName::Tmux
        );
        assert_eq!(
            select(None, None, Some(MuxName::Tmux), true, false).unwrap(),
            MuxName::Zellij
        );
    }

    #[test]
    fn unset_default_prefers_tmux_when_both_are_installed() {
        assert_eq!(
            select(None, None, None, true, true).expect("select installed"),
            MuxName::Tmux
        );
    }

    #[test]
    fn unset_default_uses_only_installed_backend() {
        assert_eq!(
            select(None, None, None, true, false).expect("select zellij"),
            MuxName::Zellij
        );
        assert_eq!(
            select(None, None, None, false, true).expect("select tmux"),
            MuxName::Tmux
        );
    }

    #[test]
    fn unset_default_errors_when_no_backend_is_installed() {
        assert!(matches!(
            select(None, None, None, false, false),
            Err(MuxErr::NoMuxFound)
        ));
    }
}
