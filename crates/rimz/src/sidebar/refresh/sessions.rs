//! Producer-owned live-session context refresh.
//!
//! Heavy-lane refresh asks the adapters of selected live sessions (top-level and
//! launched, provider subagents excluded) for stat-gated transcript-tail
//! refreshes, deferring hibernated sessions between checks.
//! Rich-context helpers run only at hook boundaries or on explicit refresh.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::RuntimePaths;
use crate::agents::{
    AgentState, AgentTurnError, LifecycleRefreshCtx, LocalContextRefresh, LocalContextRefreshCtx,
    RefreshSpawn, RefreshTrigger,
};
use crate::ids::{AgentKind, AgentSessionId, LoginKey, LoginName, PaneId};

use super::SidebarSnapshot;

const CODEX_TURN_DEATH_CAPTURE_LINES: u16 = 60;
const CODEX_TURN_DEATH_RETRY_WINDOW: Duration = Duration::from_secs(10 * 60);

type SessionRefreshResult<T> = std::result::Result<T, crate::disk::atomic::AtomicErr>;

/// Refresh the adapter-owned context sidecar of each due session, top-level and
/// launched alike (provider subagents excluded), using inline transcript reads
/// with their adapter stat gate and the caller's hold clock.
pub(super) fn refresh_live_sessions(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    checks: &mut HashMap<(AgentKind, AgentSessionId), Instant>,
) {
    for_each_due_session(snapshot, checks, &Instant::now, |refresh| {
        if let Err(err) = refresh_session_transcript_context_core(
            Some(snapshot),
            runtime,
            refresh.login.as_ref(),
            &refresh.kind,
            &refresh.session_id,
            refresh.model_hint.as_deref(),
            refresh.open_permission_since,
            crate::store::agent_context::read_cached_one(
                runtime,
                &refresh.kind,
                &refresh.session_id,
            ),
            false,
            RefreshTrigger::Tick,
        ) {
            warn_session_transcript_merge(&refresh.kind, &refresh.session_id, &err);
        }
    });
}

fn for_each_due_session(
    snapshot: &SidebarSnapshot,
    checks: &mut HashMap<(AgentKind, AgentSessionId), Instant>,
    clock: &dyn Fn() -> Instant,
    mut refresh: impl FnMut(LiveSessionRefresh),
) {
    let sessions = live_session_refreshes(snapshot);
    let active: HashSet<_> = sessions
        .iter()
        .map(|session| (session.kind.as_str(), session.session_id.as_str()))
        .collect();
    checks.retain(|(kind, id), _| active.contains(&(kind.as_str(), id.as_str())));
    let held: HashSet<_> = snapshot
        .agents
        .iter()
        .filter(|agent| agent.ended_at.is_none() && agent.hibernation.is_some())
        .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
        .collect();
    for session in sessions {
        if !super::super::cache::hibernated_check_due(
            checks,
            (
                AgentKind::new_unchecked(session.kind.clone()),
                session.session_id.clone().into(),
            ),
            held.contains(&(session.kind.as_str(), session.session_id.as_str())),
            clock(),
        ) {
            continue;
        }
        refresh(session);
    }
}

/// Refresh one watched transcript without running adapter full-history work.
pub fn refresh_session_transcript_context_from_watch(
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    model_hint: Option<&str>,
    login: Option<&LoginName>,
    open_permission_since: Option<Timestamp>,
) {
    refresh_session_transcript_context_with_snapshot(
        None,
        runtime,
        kind,
        session_id,
        model_hint,
        login,
        RefreshTrigger::Watch,
        open_permission_since,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForcedSessionRefresh {
    pub transcript_refreshed: bool,
    pub helper_spawned: bool,
}

/// Force one session's local context refresh for a user-requested card update.
/// The transcript stat gate is bypassed, while the remembered transcript path
/// stays in use so the adapter re-reads the known rollout tail before falling
/// back to discovery.
pub fn force_refresh_session_context(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    agent: &AgentState,
) -> SessionRefreshResult<ForcedSessionRefresh> {
    let kind = agent.kind.as_str();
    let session_id = agent.agent_id.as_str();
    let model_hint = session_model_hint(agent);
    let transcript_refreshed = refresh_session_transcript_context_core(
        Some(snapshot),
        runtime,
        agent.login.as_ref(),
        kind,
        session_id,
        model_hint,
        agent.settleable_permission_since(),
        crate::store::agent_context::read_one(runtime, kind, session_id).map(Arc::new),
        true,
        RefreshTrigger::Tick,
    )?;
    let spawn = session_context_refresh_spawn(runtime, kind, session_id, model_hint);
    let helper_spawned = spawn.is_some();
    if let Some(spawn) = spawn {
        spawn_forced_session_context_refresh(runtime, kind, session_id, spawn);
    }
    Ok(ForcedSessionRefresh {
        transcript_refreshed,
        helper_spawned,
    })
}

fn spawn_forced_session_context_refresh(
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    spawn: RefreshSpawn,
) {
    // Unit tests exercise the inline merge without forking a detached helper.
    if cfg!(test) {
        return;
    }
    spawn_session_context_refresh(runtime, kind, session_id, spawn);
}

#[expect(
    clippy::too_many_arguments,
    reason = "the watcher supplies the ask arrival without loading a snapshot"
)]
fn refresh_session_transcript_context_with_snapshot(
    snapshot: Option<&SidebarSnapshot>,
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    model_hint: Option<&str>,
    login: Option<&LoginName>,
    trigger: RefreshTrigger<'_>,
    open_permission_since: Option<Timestamp>,
) {
    if let Err(err) = refresh_session_transcript_context_core(
        snapshot,
        runtime,
        login,
        kind,
        session_id,
        model_hint,
        open_permission_since,
        crate::store::agent_context::read_one(runtime, kind, session_id).map(Arc::new),
        false,
        trigger,
    ) {
        warn_session_transcript_merge(kind, session_id, &err);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one session's refresh inputs, shared by the tick, watch, and forced paths"
)]
fn refresh_session_transcript_context_core(
    snapshot: Option<&SidebarSnapshot>,
    runtime: &RuntimePaths,
    login: Option<&LoginName>,
    kind: &str,
    session_id: &str,
    model_hint: Option<&str>,
    open_permission_since: Option<Timestamp>,
    prior: Option<Arc<crate::agents::context::record::AgentContextRecord>>,
    force: bool,
    trigger: RefreshTrigger<'_>,
) -> SessionRefreshResult<bool> {
    let Some(adapter) = crate::agents::find_definition(kind) else {
        return Ok(false);
    };
    let shared_pricing_cache_path = runtime.shared_pricing_table_path();
    let kind_id = crate::ids::AgentKind::new_unchecked(kind);
    // A removed session account has no home to read; never fall back to the room default.
    let Ok(login_env) = crate::agents::session_login_env(&kind_id, login) else {
        return Ok(false);
    };
    let login_key = LoginKey::new(kind_id, login.cloned().unwrap_or_default());
    let ctx = LocalContextRefreshCtx {
        open_permission_since,
        prior_permission_settle: prior
            .as_ref()
            .and_then(|record| record.context.permission_settle),
        login_env: &login_env,
        agent_id: session_id,
        model_hint,
        prior_session_name: prior
            .as_ref()
            .and_then(|record| record.context.session_name.as_deref()),
        prior_model_display_name: prior
            .as_ref()
            .and_then(|record| record.context.model_display_name.as_deref()),
        current_transcript_path: None,
        prior_transcript_path: prior
            .as_ref()
            .and_then(|record| record.transcript_path.as_deref()),
        prior_transcript_stat: if force {
            None
        } else {
            prior
                .as_ref()
                .and_then(|record| record.transcript_stat.as_ref())
        },
        prior_spend_fold: prior.as_ref().and_then(|record| record.spend_fold.as_ref()),
        prior_model_context_limits_key: prior
            .as_ref()
            .and_then(|record| record.model_context_limits_key.as_ref()),
        shared_pricing_cache_path: &shared_pricing_cache_path,
    };
    let refresh = adapter.local_context_refresh(trigger, &ctx);
    let Some(refresh) = refresh else {
        return retry_unconfirmed_codex_turn_death(
            snapshot,
            runtime,
            kind,
            session_id,
            prior.as_deref(),
            &login_key,
        );
    };
    let mut refresh = refresh;
    if let Some(snapshot) = snapshot {
        confirm_codex_turn_death_from_snapshot(
            snapshot,
            runtime,
            kind,
            session_id,
            &login_key,
            &mut refresh,
        );
    }
    crate::store::agent_context::merge_local_context(
        runtime,
        adapter.spec(),
        session_id,
        refresh,
        Timestamp::now(),
    )?;
    let _ = crate::wakeup::wake_store_delta(runtime, None, None);
    Ok(true)
}

fn warn_session_transcript_merge(
    kind: &str,
    session_id: &str,
    err: &crate::disk::atomic::AtomicErr,
) {
    tracing::warn!(
        kind,
        session = %session_id,
        tags.operation = "session.transcript_merge",
        error = err as &dyn std::error::Error,
        "sidebar: failed to merge session transcript context",
    );
}

fn confirm_codex_turn_death_from_snapshot(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    login: &LoginKey,
    refresh: &mut LocalContextRefresh,
) {
    let crate::agents::FieldPatch::Set(error) = &mut refresh.context.turn_error else {
        return;
    };
    if kind != "codex"
        || !crate::agents::session::turn_death_needs_pane_confirmation("codex", error)
    {
        return;
    }
    let pane = session_pane_from_snapshot(snapshot, kind, session_id);
    confirm_codex_turn_death_from_pane(runtime, login, pane, error);
}

fn session_pane_from_snapshot<'a>(
    snapshot: &'a SidebarSnapshot,
    kind: &str,
    session_id: &str,
) -> Option<(&'a PaneId, &'a str)> {
    let session = snapshot.pane_session_name.as_deref()?;
    snapshot
        .agent_panes
        .iter()
        .find(|pane| {
            pane.kind.as_str() == kind
                && pane
                    .agent_id
                    .as_ref()
                    .is_some_and(|agent_id| agent_id.as_str() == session_id)
        })
        .map(|pane| (&pane.pane_id, session))
}

/// `pane` is the agent's pane with the session that holds it; a pane whose
/// session is unknown is not read.
pub fn confirm_codex_turn_death_from_pane(
    runtime: &RuntimePaths,
    login: &LoginKey,
    pane: Option<(&PaneId, &str)>,
    error: &mut AgentTurnError,
) {
    if !crate::agents::session::turn_death_needs_pane_confirmation("codex", error) {
        return;
    }
    if let Some((pane, session)) = pane {
        let backend = crate::mux::backend_for(pane.mux());
        let lines = Some(CODEX_TURN_DEATH_CAPTURE_LINES);
        // rimz-invariant: codex-turn-death-confirmation
        if let Ok(capture) = backend.capture_pane(pane, session, lines, false) {
            crate::agents::session::refine_turn_death_from_frame("codex", error, &capture.raw_text);
        }
    }
    if crate::agents::session::turn_death_needs_pane_confirmation("codex", error) {
        let now = Timestamp::now();
        let capacity = crate::agents::ProviderCapacity::read(runtime, login);
        crate::agents::session::infer_turn_death_from_spent_window(
            "codex",
            error,
            capacity.as_ref(),
            now,
        );
    }
}

fn retry_unconfirmed_codex_turn_death(
    snapshot: Option<&SidebarSnapshot>,
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    prior: Option<&crate::agents::context::record::AgentContextRecord>,
    login: &LoginKey,
) -> SessionRefreshResult<bool> {
    let Some(error) = prior.and_then(|record| record.context.turn_error.as_ref()) else {
        return Ok(false);
    };
    if !codex_turn_death_retry_due(kind, error, Timestamp::now()) {
        return Ok(false);
    }
    let mut marker = error.clone();
    let pane = snapshot.and_then(|snapshot| session_pane_from_snapshot(snapshot, kind, session_id));
    confirm_codex_turn_death_from_pane(runtime, login, pane, &mut marker);
    if marker == *error {
        return Ok(false);
    }
    let changed = crate::store::agent_context::merge_turn_error(runtime, kind, session_id, marker)?;
    if changed {
        let _ = crate::wakeup::wake_store_delta(runtime, None, None);
    }
    Ok(changed)
}

fn codex_turn_death_retry_due(kind: &str, error: &AgentTurnError, now: Timestamp) -> bool {
    // A marker stamped ahead of this clock is not recent; it becomes due once the clock passes it.
    let age = now.duration_since(error.at);
    kind == "codex"
        && crate::agents::session::turn_death_needs_pane_confirmation("codex", error)
        && !age.is_negative()
        && age.as_secs() <= CODEX_TURN_DEATH_RETRY_WINDOW.as_secs() as i64
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveSessionRefresh {
    pub login: Option<LoginName>,
    pub kind: String,
    pub session_id: String,
    pub model_hint: Option<String>,
    pub open_permission_since: Option<Timestamp>,
}

fn live_session_refreshes(snapshot: &SidebarSnapshot) -> Vec<LiveSessionRefresh> {
    snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .filter(|agent| !agent.agent_id.is_empty())
        .filter(|agent| crate::agents::find_definition(agent.kind.as_str()).is_some())
        .map(|agent| LiveSessionRefresh {
            login: agent.login.clone(),
            kind: agent.kind.as_str().to_owned(),
            session_id: agent.agent_id.to_string(),
            model_hint: session_model_hint(agent).map(str::to_owned),
            open_permission_since: agent.settleable_permission_since(),
        })
        .collect()
}

fn session_model_hint(agent: &AgentState) -> Option<&str> {
    agent.model.as_deref().or_else(|| {
        agent
            .context
            .as_ref()
            .and_then(|context| context.model_id.as_deref())
    })
}

fn session_context_refresh_spawn(
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    model_hint: Option<&str>,
) -> Option<RefreshSpawn> {
    let adapter = crate::agents::find_definition(kind)?;
    let refresh_ctx = LifecycleRefreshCtx {
        agent_id: session_id,
        workspace_id: &runtime.workspace_id,
        model_hint,
        server_url: None,
    };
    adapter.context_refresh_spawn(RefreshTrigger::Tick, &refresh_ctx)
}

/// Spawn the detached, fresh-stdio helper an adapter requests for one active
/// session. Best-effort: a spawn failure is logged and dropped.
fn spawn_session_context_refresh(
    runtime: &RuntimePaths,
    kind: &str,
    session_id: &str,
    spawn: RefreshSpawn,
) {
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        kind,
        session = %session_id,
        "sidebar: spawning session context refresh",
    );
    if let Err(err) = crate::child_process::spawn_detached_reaped(
        crate::proc::rimz_exe(),
        |cmd| {
            crate::child_process::anchor_detached_command(cmd, runtime).args(&spawn.args);
            Ok(())
        },
        "session-refresh-context",
    ) {
        // Best-effort enrichment on a per-frame path. The CWD anchor clears the
        // gc'd-worktree ENOENT; a bad RIMZ_BIN/PATH is an environment fact, not
        // a RimZ fault. Keep it at debug! so it never reaches Sentry.
        tracing::debug!(
            kind,
            session = %session_id,
            workspace = %runtime.workspace_id,
            tags.operation = "session.context_refresh.spawn",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn session context refresh",
        );
    }
}

#[cfg(test)]
mod tests;
