//! Test-only deterministic sidebar account fold facade for adapter sample replay.
//!
//! Runs the production account probe, live-account merge, direct account-usage claim/completion,
//! provider aggregate projection, rate-limit fusion, and credits cache projection over isolated
//! [`RuntimePaths`] at a caller-supplied timestamp without touching host config or env.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;

use crate::RuntimePaths;
use crate::agents::account::ProviderRecord;
use crate::agents::{RoomAccounts, RoomLoginSet};
use crate::config::AccountsConfig;
use crate::store::snapshot::{SidebarProviderPanel, SidebarSnapshot};

/// Folded account record and projected sidebar provider panel produced at one replay checkpoint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReplayAccountView {
    pub record: Option<ProviderRecord>,
    pub panel: Option<SidebarProviderPanel>,
}

/// Fold `kind`'s account probe, live session context, direct account usage, rate-limit cache, and
/// credits cache over isolated `runtime` paths at `checkpoint_time`.
///
/// The caller owns the active replay clock, subprocess capture, and HTTP capture guards.
pub(crate) fn fold_account_at(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    kind: &str,
    login_env: &BTreeMap<String, String>,
    checkpoint_time: Timestamp,
) -> ReplayAccountView {
    let logins = RoomLoginSet::new(Some(RoomAccounts::default()), None, login_env.clone())
        .with_agents(&snapshot.agents);
    let Some(login) = logins.default_login(kind) else {
        return ReplayAccountView {
            record: None,
            panel: None,
        };
    };
    let login_key = login.key();
    let mut base = snapshot.clone();
    base.now = checkpoint_time;
    let now_ms = checkpoint_time.as_millisecond().max(0) as u64;

    super::accounts::merge_live_accounts(&base, runtime, &logins);
    super::accounts::probe_and_merge_login_for_replay(&base, runtime, &login, &logins, now_ms);
    super::accounts::merge_live_accounts(&base, runtime, &logins);

    let accounts_config = AccountsConfig::default();
    let login_keys = BTreeSet::from([login_key.clone()]);
    let initial_accounts = super::accounts::read_provider_accounts(runtime).in_use(&logins);
    let preliminary = base.clone().with_provider_aggregates(
        &accounts_config,
        &initial_accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &login_keys,
    );
    for panel in preliminary
        .providers
        .iter()
        .filter(|panel| panel.login_key() == login_key)
        .flat_map(|panel| std::iter::once(panel).chain(&panel.alternates))
    {
        if !panel.metered && !panel.reads_unmetered_usage() {
            continue;
        }
        super::usage::refresh_direct_account_usage_for_replay(
            runtime,
            &login,
            &logins,
            panel.sub_provider.as_deref(),
            &panel.account_scope,
            checkpoint_time,
        );
    }

    let accounts_cache = super::accounts::read_provider_accounts(runtime);
    let final_accounts = accounts_cache.in_use(&logins);
    let mut final_snapshot = base.with_provider_aggregates(
        &accounts_config,
        &final_accounts,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &login_keys,
    );
    final_snapshot.gather_live_windows(&super::rate_limits::identity_floors(runtime));
    super::rate_limits::refresh_rate_limits(&mut final_snapshot, runtime, &logins);
    super::credits::apply_credits_cache(&mut final_snapshot, runtime, &accounts_config, &logins);

    ReplayAccountView {
        record: accounts_cache.logins.get(&login_key).cloned(),
        panel: final_snapshot
            .providers
            .into_iter()
            .find(|panel| panel.login_key() == login_key),
    }
}

/// Stamp prompt-cache countdown clocks on projected agent cards through the production
/// [`super::keep_warm::project_cache_clocks`] fold with empty keep-warm cache and default harness
/// settings over isolated `runtime` paths.
pub(crate) fn project_cache_clocks_for_replay(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
) {
    super::keep_warm::project_cache_clocks(
        snapshot,
        &super::keep_warm::KeepWarmCache::default(),
        &crate::config::HarnessConfig::default(),
        runtime,
    );
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{fold_account_at, project_cache_clocks_for_replay};
    use crate::RuntimePaths;
    use crate::agents::context::{AgentAccount, AgentContext};
    use crate::agents::credits::http_replay::{self, CapturedHttp};
    use crate::agents::state::{AgentState, AgentStatus};
    use crate::ids::{AgentKind, AgentSessionId, WorkspaceId};
    use crate::proc::replay::{self, CapturedSubprocess};
    use crate::proc::testkit::spawn_count;
    use crate::store::snapshot::SidebarSnapshot;
    use crate::utils::time::pin_clock;

    #[test]
    fn fold_account_at_runs_production_chain_over_isolated_paths_and_pinned_clock() {
        let provider_home = TempDir::new().unwrap();
        let state_root = TempDir::new().unwrap();
        let workspace_id = WorkspaceId::from_project_root(Path::new("/workspace/sample"));
        let runtime = RuntimePaths::under(workspace_id.clone(), state_root.path()).unwrap();
        runtime.ensure_dirs().unwrap();

        let checkpoint_time = "2026-10-09T12:00:10Z".parse::<Timestamp>().unwrap();
        let auth_path = provider_home.path().join("auth.json");
        fs::write(
            &auth_path,
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"tok-sample","account_id":"acct-codex-1"}}"#,
        )
        .unwrap();
        let modified = UNIX_EPOCH + Duration::from_millis(checkpoint_time.as_millisecond() as u64);
        fs::OpenOptions::new()
            .write(true)
            .open(&auth_path)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        let five_hour_reset = "2026-10-09T15:00:00Z".parse::<Timestamp>().unwrap();
        let weekly_reset = "2026-10-14T12:00:00Z".parse::<Timestamp>().unwrap();
        let http_responses = BTreeMap::from([(
            "https://chatgpt.com/backend-api/wham/usage".to_owned(),
            CapturedHttp {
                status: 200,
                body: serde_json::json!({
                    "plan_type": "plus",
                    "rate_limit": {
                        "primary_window": {
                            "used_percent": 22.0,
                            "reset_at": five_hour_reset.as_second(),
                            "limit_window_seconds": 18000
                        },
                        "secondary_window": {
                            "used_percent": 41.0,
                            "reset_at": weekly_reset.as_second(),
                            "limit_window_seconds": 604800
                        }
                    }
                })
                .to_string(),
            },
        )]);

        let login_env = BTreeMap::from([(
            "CODEX_HOME".to_owned(),
            provider_home.path().to_string_lossy().into_owned(),
        )]);
        let snapshot =
            SidebarSnapshot::build_with_agents(workspace_id, Vec::new(), checkpoint_time);

        let before_spawns = spawn_count();
        let _clock = pin_clock(checkpoint_time);
        let _subproc = replay::enter(BTreeMap::new());
        let _http = http_replay::enter(http_responses);

        let view = fold_account_at(&snapshot, &runtime, "codex", &login_env, checkpoint_time);
        assert_eq!(
            spawn_count(),
            before_spawns,
            "replay fold must spawn nothing"
        );

        let record = view.record.expect("folded provider record");
        assert_eq!(
            record
                .account
                .as_ref()
                .and_then(|acct| acct.account_id.as_deref()),
            Some("acct-codex-1")
        );
        let panel = view.panel.expect("projected sidebar provider panel");
        assert_eq!(
            panel.plan.as_ref().map(|plan| plan.tier.as_str()),
            Some("plus")
        );
        assert_eq!(panel.windows.len(), 2);
        assert_eq!(panel.windows[0].duration_mins, Some(300));
        assert_eq!(panel.windows[0].used_percentage, Some(22));
        assert_eq!(panel.windows[0].resets_at, Some(five_hour_reset));
        assert_eq!(panel.windows[1].duration_mins, Some(10_080));
        assert_eq!(panel.windows[1].used_percentage, Some(41));
        assert_eq!(panel.windows[1].resets_at, Some(weekly_reset));
        assert!(runtime.shared_accounts_path().is_file());
        assert!(runtime.shared_credits_path().is_file());
    }

    #[test]
    fn fold_account_at_pins_antigravity_observed_at_for_historical_reset_timestamps() {
        let provider_home = TempDir::new().unwrap();
        let state_root = TempDir::new().unwrap();
        let workspace_id = WorkspaceId::from_project_root(Path::new("/workspace/sample"));
        let runtime = RuntimePaths::under(workspace_id.clone(), state_root.path()).unwrap();
        runtime.ensure_dirs().unwrap();

        // Year 2016: wall clock is years later, so unpinned `Timestamp::now()` in
        // `antigravity/usage.rs` would drop both buckets as `reset <= observed_at`.
        let checkpoint_time = "2016-10-09T12:00:10Z".parse::<Timestamp>().unwrap();
        let token_path = provider_home.path().join("antigravity-oauth-token");
        fs::write(&token_path, r#"{"id_token_email":"agy-sample-user"}"#).unwrap();
        let modified = UNIX_EPOCH + Duration::from_millis(checkpoint_time.as_millisecond() as u64);
        fs::OpenOptions::new()
            .write(true)
            .open(&token_path)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        let five_hour_reset = "2016-10-09T15:30:00Z";
        let weekly_reset = "2016-10-14T12:00:00Z";
        let subproc_responses = BTreeMap::from([(
            (
                "agy".to_owned(),
                vec![
                    "-p".to_owned(),
                    "/usage".to_owned(),
                    "--output-format".to_owned(),
                    "json".to_owned(),
                ],
            ),
            CapturedSubprocess {
                exit_code: 0,
                stdout: serde_json::json!({
                    "status": "SUCCESS",
                    "command": {
                        "name": "usage",
                        "data": {
                            "groups": [{
                                "buckets": [
                                    {
                                        "id": "gemini-5h",
                                        "remaining_fraction": 0.72,
                                        "reset_time": five_hour_reset
                                    },
                                    {
                                        "id": "gemini-weekly",
                                        "remaining_fraction": 0.55,
                                        "reset_time": weekly_reset
                                    }
                                ]
                            }]
                        }
                    }
                })
                .to_string()
                .into_bytes(),
                stderr: Vec::new(),
            },
        )]);

        let login_env = BTreeMap::from([(
            "RIMZ_ANTIGRAVITY_HOME".to_owned(),
            provider_home.path().to_string_lossy().into_owned(),
        )]);
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("antigravity"),
            AgentSessionId::from("00000000-0000-4000-8000-000000000301"),
            AgentStatus::Running,
            checkpoint_time,
        );
        agent.context = Some(AgentContext {
            account: Some(AgentAccount {
                plan: Some("Google AI Pro".to_owned()),
                metered: Some(true),
                ..AgentAccount::default()
            }),
            ..AgentContext::new("antigravity", checkpoint_time)
        });
        let snapshot =
            SidebarSnapshot::build_with_agents(workspace_id, vec![agent], checkpoint_time);

        let before_spawns = spawn_count();
        let _clock = pin_clock(checkpoint_time);
        let _subproc = replay::enter(subproc_responses);
        let _http = http_replay::enter(BTreeMap::new());

        let view = fold_account_at(
            &snapshot,
            &runtime,
            "antigravity",
            &login_env,
            checkpoint_time,
        );
        assert_eq!(
            spawn_count(),
            before_spawns,
            "antigravity replay must spawn nothing"
        );

        let record = view.record.expect("folded antigravity record");
        assert_eq!(
            record
                .account
                .as_ref()
                .and_then(|acct| acct.account_id.as_deref()),
            Some("agy-sample-user")
        );
        let panel = view.panel.expect("projected antigravity panel");
        assert_eq!(
            panel.plan.as_ref().map(|plan| plan.tier.as_str()),
            Some("Google AI Pro")
        );
        assert_eq!(panel.windows.len(), 2);
        assert_eq!(panel.windows[0].duration_mins, Some(300));
        assert_eq!(panel.windows[0].used_percentage, Some(28));
        assert_eq!(panel.windows[1].duration_mins, Some(10_080));
        assert_eq!(panel.windows[1].used_percentage, Some(45));
    }

    #[test]
    fn project_cache_clocks_for_replay_stamps_cards_over_isolated_pricing() {
        let state_root = TempDir::new().unwrap();
        let workspace_id = WorkspaceId::from_project_root(Path::new("/workspace/sample"));
        let runtime = RuntimePaths::under(workspace_id.clone(), state_root.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        crate::agents::pricing::testkit::seed_cache_at(
            &runtime.shared_pricing_table_path(),
            r#"{"claude-sonnet-4-6":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015}}"#,
        );

        let started = "2026-10-09T12:00:00Z".parse::<Timestamp>().unwrap();
        let ended = "2026-10-09T12:00:10Z".parse::<Timestamp>().unwrap();

        let mut pane1 = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
            crate::ids::MuxName::Tmux,
            "%1",
        ));
        pane1.session_name = "replay-test".to_owned();
        pane1.cwd = Some("/workspace/sample".to_owned());
        pane1.hosted_agent_kind = Some(AgentKind::new_unchecked("claude"));

        let mut pane2 = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
            crate::ids::MuxName::Tmux,
            "%2",
        ));
        pane2.session_name = "replay-test".to_owned();
        pane2.cwd = Some("/workspace/sample".to_owned());
        pane2.hosted_agent_kind = Some(AgentKind::new_unchecked("codex"));

        let mut closed = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("00000000-0000-4000-8000-000000000401"),
            AgentStatus::Success,
            ended,
        );
        closed.pane = Some(pane1.clone());
        closed.turn_started_at = Some(started);
        closed.turn_ended_at = Some(ended);

        let mut open = AgentState::seed(
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("00000000-0000-4000-8000-000000000402"),
            AgentStatus::Running,
            ended,
        );
        open.pane = Some(pane2.clone());
        open.turn_started_at = Some(started);

        let mut snapshot =
            SidebarSnapshot::build_with_agents(workspace_id, vec![closed, open], ended)
                .with_live_panes(vec![pane1, pane2], None);
        project_cache_clocks_for_replay(&mut snapshot, &runtime);

        let claude_card = snapshot
            .rows()
            .find(|row| row.name == "claude")
            .and_then(|row| row.as_agent())
            .expect("claude card present");
        let claude_clock = claude_card.cache.expect("claude cache clock projected");
        assert_eq!(claude_clock.ceiling_secs, 3600);
        assert_eq!(claude_clock.last_request_at, Some(started));

        let codex_card = snapshot
            .rows()
            .find(|row| row.name == "codex")
            .and_then(|row| row.as_agent())
            .expect("codex card present");
        let codex_clock = codex_card.cache.expect("codex cache clock projected");
        assert_eq!(codex_clock.ceiling_secs, 1800);
        assert_eq!(codex_clock.last_request_at, None);
    }
}
