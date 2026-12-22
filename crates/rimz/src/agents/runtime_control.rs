use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeControlReadiness {
    Disabled,
    Ready { host_argv: Option<Vec<String>> },
    Uninstalled(crate::blocker::Blocker),
    Blocked(crate::blocker::Blocker),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuntimeControlLiveness {
    #[default]
    Unknown,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonSessions {
    Clear,
    Live(std::num::NonZeroUsize),
    Unknown,
}

#[derive(Debug, thiserror::Error)]
#[error("{kind} runtime-control transition failed: {message}")]
pub struct RuntimeControlError {
    kind: &'static str,
    message: String,
}

impl RuntimeControlError {
    pub(super) fn new(kind: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

pub(crate) fn readiness(
    kind: &str,
    enabled: bool,
    login_env: &BTreeMap<String, String>,
    project_root: Option<&std::path::Path>,
) -> RuntimeControlReadiness {
    super::find_definition(kind).map_or(RuntimeControlReadiness::Disabled, |definition| {
        definition.runtime_control_readiness(enabled, login_env, project_root)
    })
}

pub fn host_liveness(
    kind: &str,
    project_root: &std::path::Path,
    login_env: &BTreeMap<String, String>,
) -> RuntimeControlLiveness {
    super::find_definition(kind).map_or(RuntimeControlLiveness::Unknown, |definition| {
        definition.runtime_control_liveness(project_root, login_env)
    })
}

pub(crate) fn ensure(kind: &str, enabled: bool, login_env: &BTreeMap<String, String>) {
    if let Some(definition) = super::find_definition(kind) {
        definition.ensure_runtime_control(enabled, login_env);
    }
}

pub(crate) fn prepare(kind: &str, enabled: bool, login_env: &BTreeMap<String, String>) {
    if let Some(definition) = super::find_definition(kind) {
        definition.prepare_runtime_control(enabled, login_env);
    }
}

pub(crate) fn reconcile(
    kind: &str,
    enabled: bool,
    login_env: &BTreeMap<String, String>,
) -> Result<(), RuntimeControlError> {
    super::find_definition(kind).map_or(Ok(()), |definition| {
        definition.reconcile_runtime_control(enabled, login_env)
    })
}

pub(crate) fn updater_advisory(kind: &str, login_env: &BTreeMap<String, String>) -> Option<String> {
    super::find_definition(kind)?.runtime_control_advisory(login_env)
}

pub(crate) fn wiring_input_path(
    kind: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    super::find_definition(kind)?.runtime_control_wiring_input_path(login_env)
}

#[cfg(test)]
pub(crate) fn max_realtime_account_usage_duration() -> std::time::Duration {
    super::adapters::codex::max_observe_duration()
}

pub(crate) fn installed_broker_bin() -> Option<PathBuf> {
    super::adapters::codex::broker::installed_bin()
}

pub fn serve_broker(
    session_name: Option<&str>,
    socket_path: &std::path::Path,
    resolve_login: impl Fn() -> Result<super::ProviderLogin, super::RoomLoginErr>
    + Send
    + Sync
    + 'static,
    should_stop: impl FnMut() -> bool,
) -> std::io::Result<()> {
    super::adapters::codex::broker::serve(
        super::adapters::codex::broker::BrokerInfo {
            session: session_name,
            socket_path,
        },
        resolve_login,
        should_stop,
    )
}
