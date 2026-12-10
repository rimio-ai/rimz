//! Backend selection precedence:
//!
//! 1. explicit `--mux <name>` flag
//! 2. active mux environment (`ZELLIJ` / `TMUX`)
//! 3. `[mux] default` config, when that backend is installed
//! 4. installed binary (tmux preferred when both are present)
//!
//! The live-session snapshot answers which backend holds a session at batch scale.

use std::collections::HashSet;

use super::{MuxErr, Result};
use crate::ids::MuxName;

/// Both backends' live session names, probed once for batch operations.
/// Missing backends and transient list failures contribute an empty set.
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

    /// Resolve a live session with Zellij-first precedence. An absent session
    /// maps to `None`, preserving best-effort empty-set fallback.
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

/// The multiplexer this process runs inside, read from its `ZELLIJ*` and `TMUX*`
/// environment, Zellij first.
pub fn enclosing_mux() -> Option<MuxName> {
    detect_env_mux_with(|name| crate::utils::env::var_os(name))
}

/// Whether `mux`'s binary resolves on `PATH`.
pub fn is_installed(mux: MuxName) -> bool {
    crate::utils::env::which(mux.as_str()).is_ok()
}

fn detect_env_mux_with(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<MuxName> {
    if get("ZELLIJ").is_some() || get("ZELLIJ_PANE_ID").is_some() {
        Some(MuxName::Zellij)
    } else if get("TMUX").is_some() || get("TMUX_PANE").is_some() {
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
