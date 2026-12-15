use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use super::*;
use crate::agents::account::{
    AccountUsageKey, AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
    RecordedLogin,
};
use crate::agents::credits::{CreditsCache, ProviderCreditsEntry};
use crate::agents::spending::{ProviderSpendingCache, Spending};
use crate::agents::{
    AgentAccount, AgentRateLimits, Entitlement, ExtraCredits, ProviderAccountScope,
    RateLimitWindow, RedeemEffect, ResetCredits, SpendTally, SpendWindow,
};
use crate::config::MachineConfig;
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::ids::WorkspaceId;

fn test_runtime(root: &std::path::Path) -> RuntimePaths {
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(root), root).unwrap();
    runtime.ensure_shared_dirs().unwrap();
    runtime
}

fn install_claude_home(root: &std::path::Path, dir_name: &str) -> std::path::PathBuf {
    let home = root.join(dir_name);
    std::fs::create_dir_all(&home).unwrap();
    let login = ProviderLogin::named(
        AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
        home.clone(),
    )
    .unwrap();
    let base_env = BTreeMap::from([
        ("HOME".to_owned(), root.to_string_lossy().into_owned()),
        ("RIMZ_HOME".to_owned(), root.to_string_lossy().into_owned()),
    ]);
    let login_env = login.env(&base_env);
    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&login_env, Default::default())
        .unwrap();
    home
}

#[test]
fn read_cached_account_rows_excludes_invalid_kinds_and_undeclared_selections() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = test_runtime(dir.path());
    let config: MachineConfig = toml::from_str(
        r#"
[accounts.claude.work]
home = "/accounts/claude-work"

[accounts.use]
claude = "missing"
codex = "undeclared"

[accounts.codex.bad]
home = ""
"#,
    )
    .unwrap();
    let now = Timestamp::from_second(2_000_000_000).unwrap();

    let rows = read_cached_account_rows(&runtime, &config, now);
    let keys: Vec<String> = rows.iter().map(|row| row.account.to_string()).collect();

    assert!(keys.contains(&"claude@default".to_owned()));
    assert!(keys.contains(&"claude@work".to_owned()));
    assert!(!keys.contains(&"claude@missing".to_owned()));
    assert!(!keys.iter().any(|key| key.starts_with("codex@")));

    let claude_pos = keys.iter().position(|key| key == "claude@default").unwrap();
    let work_pos = keys.iter().position(|key| key == "claude@work").unwrap();
    assert!(claude_pos < work_pos);
}

#[test]
fn read_cached_account_rows_folds_caches_at_injected_clock() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = test_runtime(dir.path());
    let now = Timestamp::from_second(2_000_000_000).unwrap();
    let now_ms = now.as_millisecond() as u64;
    let work_home = install_claude_home(dir.path(), "claude-work");
    let out_home = install_claude_home(dir.path(), "claude-out");
    let lapsed_home = install_claude_home(dir.path(), "claude-lapsed");
    let unprobed_home = install_claude_home(dir.path(), "claude-unprobed");
    let no_home = dir.path().join("claude-no-home");
    let no_hooks = dir.path().join("claude-no-hooks");
    std::fs::create_dir_all(&no_hooks).unwrap();

    let config_toml = format!(
        r#"
[accounts.claude.work]
home = {work_home:?}
history = "standalone"
budget = "25/day"

[accounts.claude.logged_out]
home = {out_home:?}

[accounts.claude.lapsed]
home = {lapsed_home:?}

[accounts.claude.unprobed]
home = {unprobed_home:?}

[accounts.claude.no_home]
home = {no_home:?}

[accounts.claude.no_hooks]
home = {no_hooks:?}
"#
    );
    let config: MachineConfig = toml::from_str(&config_toml).unwrap();

    let work_key: LoginKey = "claude@work".parse().unwrap();
    let out_key: LoginKey = "claude@logged_out".parse().unwrap();
    let lapsed_key: LoginKey = "claude@lapsed".parse().unwrap();
    let no_home_key: LoginKey = "claude@no_home".parse().unwrap();
    let no_hooks_key: LoginKey = "claude@no_hooks".parse().unwrap();

    let mut accounts = AccountsCache::default();
    accounts.logins.insert(
        work_key.clone(),
        ProviderRecord {
            ok: true,
            probed_at_ms: now_ms,
            login: Some(RecordedLogin::LoggedIn),
            account: Some(AgentAccount {
                plan: Some("max_5x".to_owned()),
                plan_name: Some("Max 5x".to_owned()),
                metered: Some(true),
                ..AgentAccount::default()
            }),
            ..ProviderRecord::default()
        },
    );
    accounts.logins.insert(
        out_key.clone(),
        ProviderRecord {
            ok: true,
            probed_at_ms: now_ms,
            login: Some(RecordedLogin::LoggedOut),
            account: Some(AgentAccount {
                plan: Some("pro".to_owned()),
                metered: Some(true),
                ..AgentAccount::default()
            }),
            ..ProviderRecord::default()
        },
    );
    accounts.logins.insert(
        lapsed_key.clone(),
        ProviderRecord {
            ok: true,
            probed_at_ms: now_ms,
            login: Some(RecordedLogin::LoggedIn),
            account: Some(AgentAccount {
                plan: Some("pro".to_owned()),
                metered: Some(true),
                ..AgentAccount::default()
            }),
            ..ProviderRecord::default()
        },
    );
    for key in [&no_home_key, &no_hooks_key] {
        accounts.logins.insert(
            key.clone(),
            ProviderRecord {
                ok: true,
                probed_at_ms: now_ms,
                login: Some(RecordedLogin::LoggedIn),
                ..ProviderRecord::default()
            },
        );
    }
    write_temp_then_rename_cache(&runtime.shared_accounts_path(), &accounts).unwrap();

    let observed = now - SignedDuration::from_mins(5);
    let reset_5h = now + SignedDuration::from_hours(3);
    let reset_7d = now + SignedDuration::from_hours(48);
    let mut rate_limits = RateLimitsCache::default();
    for key in [&work_key, &out_key, &lapsed_key] {
        rate_limits.entries.insert(
            AccountUsageKey::new(key.clone(), ProviderAccountScope::KindWide),
            RateLimitCacheEntry {
                limits: AgentRateLimits {
                    windows: vec![
                        RateLimitWindow {
                            duration_mins: Some(300),
                            used_percentage: Some(25),
                            observed_at: Some(observed),
                            resets_at: Some(reset_5h),
                            ..Default::default()
                        },
                        RateLimitWindow {
                            duration_mins: Some(10_080),
                            used_percentage: Some(40),
                            observed_at: Some(observed),
                            resets_at: Some(reset_7d),
                            ..Default::default()
                        },
                    ],
                },
                ..Default::default()
            },
        );
    }
    write_temp_then_rename_cache(&RateLimitsCache::shared_path(&runtime), &rate_limits).unwrap();

    let mut credits = CreditsCache::default();
    credits.logins.insert(
        work_key.clone(),
        ProviderCreditsEntry {
            ok: true,
            observed_at_ms: now_ms.saturating_sub(60_000),
            extra_credits: Some(ExtraCredits::known(Some(4.5), Some(15.5), Some(20.0))),
            reset_credits: Some(ResetCredits {
                count: 2,
                soonest_expiry: Some(now + SignedDuration::from_hours(12)),
                expiries: vec![now + SignedDuration::from_hours(12); 2],
                effect: RedeemEffect::KeepsSchedule,
                grants: Vec::new(),
            }),
            ..ProviderCreditsEntry::default()
        },
    );
    credits.logins.insert(
        lapsed_key.clone(),
        ProviderCreditsEntry {
            ok: false,
            entitlement: Entitlement::Lapsed { since_ms: now_ms },
            observed_at_ms: now_ms,
            ..ProviderCreditsEntry::default()
        },
    );
    write_temp_then_rename_cache(&runtime.shared_credits_path(), &credits).unwrap();

    let day_cutoff_secs = now
        .to_zoned_datetime(config.time_zone())
        .start_of_day()
        .unwrap()
        .timestamp()
        .as_second() as u64;
    let day_spend = SpendWindow {
        usd: 6.25,
        tokens: 1_000,
        sessions: 1,
        ..SpendWindow::default()
    };
    let spending = ProviderSpendingCache {
        day_cutoff_secs,
        day_by_login: BTreeMap::from([(work_key.clone(), day_spend.clone())]),
        spending: Spending {
            by_login: BTreeMap::from([(
                work_key.clone(),
                SpendTally {
                    headline: day_spend,
                    ..SpendTally::default()
                },
            )]),
            ..Spending::default()
        },
        ..ProviderSpendingCache::default()
    };
    write_temp_then_rename_cache(&runtime.shared_provider_spending_path(), &spending).unwrap();

    let rows = read_cached_account_rows(&runtime, &config, now);
    let by_key = |target: &str| {
        rows.iter()
            .find(|row| row.account.to_string() == target)
            .unwrap()
    };

    let work = by_key("claude@work");
    assert_eq!(work.status, AccountStatus::Ready);
    assert_eq!(work.login, Some(ProviderStatus::LoggedIn));
    assert_eq!(work.plan.as_deref(), Some("max_5x"));
    assert_eq!(work.plan_label.as_deref(), Some("Claude Max 5x"));
    assert_eq!(work.plan_key, Some("max"));
    assert!(work.capacity.is_some());
    let readings = serde_json::to_value(work.window_readings).unwrap();
    assert_eq!(readings["5h"]["remaining_percentage"], 75);
    assert_eq!(readings["7d"]["remaining_percentage"], 60);
    assert_eq!(work.windows.len(), 2);
    assert_eq!(work.windows[0].state, WindowState::Active);
    assert_eq!(work.windows[0].remaining_percentage, Some(75));
    assert_eq!(work.windows[0].observed_at, Some(observed));
    assert_eq!(work.spend_step, Some(SpendStep::Subscription));
    assert!(work.extra_credits.is_some());
    assert_eq!(
        work.reset_credits.as_ref().map(|credits| credits.count),
        Some(2)
    );
    assert_eq!(
        work.day_budget,
        Some(DailyBudgetView {
            cap_usd: 25.0,
            spend_usd: 6.25,
            parked: false,
        })
    );
    assert_eq!(work.month_budget, None);

    let out = by_key("claude@logged_out");
    assert_eq!(out.status, AccountStatus::LoggedOut);
    assert_eq!(out.login, Some(ProviderStatus::LoggedOut));
    assert_eq!(out.window_readings, ProjectedWindows::default());
    assert_eq!(out.spend_step, Some(SpendStep::Subscription));

    let lapsed = by_key("claude@lapsed");
    assert_eq!(lapsed.status, AccountStatus::Ready);
    assert_eq!(lapsed.login, Some(ProviderStatus::LoggedIn));
    assert_eq!(lapsed.plan, None);
    assert_eq!(lapsed.window_readings, ProjectedWindows::default());
    assert!(lapsed.windows.is_empty());

    let unprobed = by_key("claude@unprobed");
    assert_eq!(unprobed.status, AccountStatus::LoginUnknown);
    assert_eq!(unprobed.login, None);
    assert_eq!(unprobed.spend_step, None);
    assert_eq!(unprobed.extra_credits, None);
    assert_eq!(unprobed.reset_credits, None);

    let missing_home = by_key("claude@no_home");
    assert_eq!(missing_home.status, AccountStatus::HomeMissing);
    assert_eq!(missing_home.login, Some(ProviderStatus::LoggedIn));

    let missing_hooks = by_key("claude@no_hooks");
    assert_eq!(missing_hooks.status, AccountStatus::HooksMissing);
    assert_eq!(missing_hooks.login, Some(ProviderStatus::LoggedIn));

    let serialized = serde_json::to_value(unprobed).unwrap();
    let obj = serialized.as_object().unwrap();
    for field in [
        "kind",
        "account",
        "status",
        "login",
        "plan",
        "plan_label",
        "plan_key",
        "capacity",
        "window_readings",
        "windows",
        "spend_step",
        "extra_credits",
        "reset_credits",
        "day_budget",
        "month_budget",
    ] {
        assert!(obj.contains_key(field), "missing field {field} in {obj:?}");
    }
    assert_eq!(obj.len(), 15);
}
