use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::Serialize;

use crate::RuntimePaths;
use crate::agents::account::{
    AccountsCache, ProjectedWindows, ProviderRecord, ProviderStatus, RateLimitsCache,
    read_accounts_cache, read_rate_limits_cache,
};
use crate::agents::spending::{ProviderSpendingCache, read_provider_spending_cache};
use crate::agents::{
    AccountStatus, Entitlement, ExtraCredits, LoginCatalog, PlanCapacitySource,
    ProviderAccountScope, ProviderCapacity, ProviderLogin, RateLimitWindow, ResetCredits,
    RoomLoginSet, SpendWindow, SpendWindowMode, WalletBalance,
};
use crate::config::MachineConfig;
use crate::harness::spend_ladder::{SpendFacts, SpendStep};
use crate::ids::{AgentKind, LoginKey};
use crate::store::snapshot::{DailyBudgetView, ProviderPlan, SidebarProviderPanel};

use super::{provider_panel_for_login, provider_panels_from_caches};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PlanCapacityView {
    pub units: u32,
    pub unit: &'static str,
    pub source: PlanCapacitySource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<jiff::civil::Date>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    Lifted,
    Unknown,
    Ready,
    Spent,
    Active,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AccountWindowView {
    #[serde(flatten)]
    pub window: RateLimitWindow,
    pub state: WindowState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_percentage: Option<u8>,
}

impl AccountWindowView {
    pub fn new(window: RateLimitWindow, now: Timestamp) -> Self {
        let (state, remaining_percentage) = if window.lifted {
            (WindowState::Lifted, None)
        } else if window.used_percentage.is_none()
            || window.resets_at.is_some_and(|reset| reset <= now)
        {
            (WindowState::Unknown, None)
        } else {
            let state = if window.clock_not_begun(now) {
                WindowState::Ready
            } else if window.is_spent() {
                WindowState::Spent
            } else {
                WindowState::Active
            };
            (state, window.remaining_percentage(now))
        };
        Self {
            window,
            state,
            remaining_percentage,
        }
    }
}

impl std::ops::Deref for AccountWindowView {
    type Target = RateLimitWindow;

    fn deref(&self) -> &Self::Target {
        &self.window
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProviderSpend {
    pub today: Option<SpendWindow>,
    pub headline: SpendWindow,
    pub window: SpendWindowMode,
    pub week: SpendWindow,
    pub month: SpendWindow,
    pub year: SpendWindow,
}

pub struct ProviderReport {
    pub account: LoginKey,
    pub pool: LoginKey,
    pub product_name: String,
    pub status: ProviderStatus,
    pub login_at: Option<Timestamp>,
    pub check_failed: bool,
    pub entitlement: Entitlement,
    pub probed_at: Option<Timestamp>,
    pub probe_error: Option<String>,
    pub installed: bool,
    pub plan: Option<String>,
    pub plan_label: Option<String>,
    pub plan_key: Option<&'static str>,
    pub capacity: Option<PlanCapacityView>,
    pub account_id: Option<String>,
    pub sub_provider: Option<String>,
    pub account_scope: Option<ProviderAccountScope>,
    pub metered: Option<bool>,
    pub version: Option<String>,
    pub windows: Vec<RateLimitWindow>,
    pub window_readings: ProjectedWindows,
    pub extra_credits: Option<ExtraCredits>,
    pub reset_credits: Option<ResetCredits>,
    pub balance: Option<Vec<WalletBalance>>,
    pub spend_step: SpendStep,
    pub spending: Option<ProviderSpend>,
    pub day_budget: Option<DailyBudgetView>,
    pub month_budget: Option<DailyBudgetView>,
}

pub struct ReportContext<'a> {
    pub now: Timestamp,
    pub day_cutoff_secs: Option<u64>,
    pub config: &'a MachineConfig,
    pub installed: &'a BTreeSet<String>,
    pub rate_limits: &'a RateLimitsCache,
    pub spend_step: &'a dyn Fn(&LoginKey) -> SpendStep,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct CachedAccountRow {
    kind: AgentKind,
    pub(crate) account: LoginKey,
    status: AccountStatus,
    login: Option<ProviderStatus>,
    plan: Option<String>,
    plan_label: Option<String>,
    plan_key: Option<&'static str>,
    capacity: Option<PlanCapacityView>,
    window_readings: ProjectedWindows,
    windows: Vec<AccountWindowView>,
    spend_step: Option<SpendStep>,
    extra_credits: Option<ExtraCredits>,
    reset_credits: Option<ResetCredits>,
    day_budget: Option<DailyBudgetView>,
    month_budget: Option<DailyBudgetView>,
}

pub fn panels_for_logins(
    runtime: &RuntimePaths,
    logins: &[ProviderLogin],
    catalog: &LoginCatalog,
    config: &MachineConfig,
    accounts: &AccountsCache,
    provider_spending: &ProviderSpendingCache,
    now: Timestamp,
) -> BTreeMap<LoginKey, SidebarProviderPanel> {
    let account_facts: BTreeMap<_, _> = logins
        .iter()
        .filter(|login| login.name().is_default())
        .filter_map(|login| {
            accounts
                .logins
                .get(&login.key())?
                .display_account()
                .map(|account| (login.key(), account))
        })
        .collect();
    let native_panels = provider_panels_from_caches(
        runtime,
        &RoomLoginSet::native(),
        config,
        account_facts,
        provider_spending,
        now,
    );
    let mut panels: BTreeMap<_, _> = native_panels
        .into_iter()
        .map(|panel| {
            (
                LoginKey::default_for(AgentKind::new_unchecked(&panel.kind)),
                panel,
            )
        })
        .collect();
    for login in logins.iter().filter(|login| !login.name().is_default()) {
        let account = accounts
            .logins
            .get(&login.key())
            .and_then(ProviderRecord::display_account);
        if let Some(panel) = provider_panel_for_login(
            runtime,
            login,
            Some(catalog),
            config,
            account,
            provider_spending,
            now,
        ) {
            panels.insert(login.key(), panel);
        }
    }
    panels
}

pub fn assemble_reports(
    logins: &[ProviderLogin],
    accounts: &AccountsCache,
    panels: BTreeMap<LoginKey, SidebarProviderPanel>,
    provider_spending: &ProviderSpendingCache,
    filter: Option<&str>,
    context: &ReportContext<'_>,
) -> Vec<ProviderReport> {
    let mut reports = Vec::new();
    for login in logins {
        let kind = login.kind().as_str();
        if filter.is_some_and(|filter| filter != kind) {
            continue;
        }
        let report = build_report(
            login,
            accounts.logins.get(&login.key()),
            panels.get(&login.key()),
            provider_spending,
            context,
        );
        reports.push(report);
    }
    reports
}

pub fn build_report(
    login: &ProviderLogin,
    record: Option<&ProviderRecord>,
    panel: Option<&SidebarProviderPanel>,
    provider_spending: &ProviderSpendingCache,
    context: &ReportContext<'_>,
) -> ProviderReport {
    let kind = login.kind().as_str();
    let definition = crate::agents::spec_by_kind(kind)
        .expect("reports are assembled only for registered provider kinds");
    let account = record.and_then(|record| record.account.as_ref());
    let known = record.and_then(ProviderRecord::known_login);
    let undecided = panel.is_some_and(|panel| panel.undecided)
        || account.is_some_and(|account| account.is_undecided());
    let entitlement = panel.map_or(Entitlement::Ok, |panel| panel.entitlement);
    let reading = if undecided || matches!(entitlement, Entitlement::Lapsed { .. }) {
        None
    } else {
        panel.and_then(|panel| panel.plan.clone()).or_else(|| {
            let account = account?;
            Some(ProviderPlan {
                tier: account.plan.clone()?,
                name: account.plan_name.clone(),
            })
        })
    };
    let time_zone = context.config.time_zone();
    let sized = reading.as_ref().and_then(|reading| {
        let resolved = crate::agents::resolve_plan_capacity(
            kind,
            &reading.tier,
            &context.config.accounts.capacity,
            context.now,
            &time_zone,
        )?;
        Some((
            resolved.key,
            PlanCapacityView {
                units: resolved.units,
                unit: resolved.unit,
                source: resolved.source,
                until: resolved.until,
            },
        ))
    });
    let status = known.map_or(ProviderStatus::Unavailable, |known| known.login.into());
    let window_readings = if undecided
        || matches!(entitlement, Entitlement::Lapsed { .. })
        || status == ProviderStatus::LoggedOut
    {
        ProjectedWindows::default()
    } else if let Some(panel) = panel.filter(|panel| panel.metered) {
        let floor_ms = record.and_then(|record| record.stamps.floor_at_ms);
        let capacity = ProviderCapacity::from_rate_limits_cache(
            context.rate_limits,
            &login.key(),
            &panel.account_scope,
            floor_ms,
        )
        .unwrap_or_else(|| ProviderCapacity::from_windows(panel.windows.clone()));
        capacity.window_readings(context.now)
    } else {
        ProjectedWindows::default()
    };
    ProviderReport {
        account: login.key(),
        pool: login.pool(),
        product_name: panel
            .map(|panel| panel.product_name.clone())
            .unwrap_or_else(|| {
                let identity =
                    crate::theme::resolve_provider_identity(kind, &context.config.theme.providers);
                context
                    .config
                    .accounts
                    .provider_title(&identity.product_name, &login.key())
            }),
        status,
        login_at: known.and_then(|known| timestamp_from_millis(known.at_ms)),
        check_failed: record.is_some_and(|record| !record.ok),
        entitlement,
        probed_at: record.and_then(|record| timestamp_from_millis(record.probed_at_ms)),
        probe_error: record.and_then(|record| record.probe_error.as_ref().map(ToString::to_string)),
        installed: context.installed.contains(kind),
        plan_label: reading.as_ref().map(|reading| {
            definition
                .plan_label
                .format(&reading.tier, reading.name.as_deref())
        }),
        plan_key: sized.as_ref().map(|(key, _)| *key),
        capacity: sized.map(|(_, capacity)| capacity),
        plan: reading.map(|reading| reading.tier),
        account_id: account.and_then(|account| account.account_id.clone()),
        sub_provider: account.and_then(|account| account.sub_provider.clone()),
        account_scope: account
            .map(|account| account.scope.clone())
            .or_else(|| panel.map(|panel| panel.account_scope.clone())),
        metered: panel
            .map(|panel| panel.metered)
            .or_else(|| account.and_then(|account| account.metered))
            .filter(|_| !undecided),
        version: panel
            .and_then(|panel| panel.version.clone())
            .or_else(|| account.and_then(|account| account.version.clone())),
        windows: panel.map_or_else(Vec::new, |panel| panel.windows.clone()),
        window_readings,
        extra_credits: panel.and_then(|panel| panel.extra_credits.clone()),
        reset_credits: panel.and_then(|panel| panel.reset_credits.clone()),
        balance: panel.and_then(|panel| panel.balance.clone()),
        spend_step: (context.spend_step)(&login.key()),
        spending: panel
            .and_then(|panel| panel.spending.as_deref())
            .or_else(|| provider_spending.spending.by_login.get(&login.pool()))
            .map(|tally| ProviderSpend {
                today: (context.day_cutoff_secs == Some(provider_spending.day_cutoff_secs)).then(
                    || {
                        provider_spending
                            .day_by_login
                            .get(&login.pool())
                            .cloned()
                            .unwrap_or_default()
                    },
                ),
                headline: tally.headline.clone(),
                window: context.config.sidebar.spend_window,
                week: tally.week.clone(),
                month: tally.month.clone(),
                year: tally.year.clone(),
            }),
        day_budget: panel.and_then(|panel| panel.day_budget),
        month_budget: panel.and_then(|panel| panel.month_budget),
    }
}

pub fn fold_account_status(
    kind: &AgentKind,
    setup_status: AccountStatus,
    entitlement: Entitlement,
    login: Option<ProviderStatus>,
) -> AccountStatus {
    let status = if setup_status == AccountStatus::Ready
        && !matches!(
            login,
            Some(ProviderStatus::LoggedIn | ProviderStatus::LoggedOut)
        ) {
        AccountStatus::LoginUnknown
    } else {
        setup_status
    };
    let setup_problem = !matches!(
        status,
        AccountStatus::Ready | AccountStatus::LoggedOut | AccountStatus::LoginUnknown
    );
    if !setup_problem && matches!(entitlement, Entitlement::Lapsed { .. }) {
        return status;
    }
    if matches!(status, AccountStatus::Ready | AccountStatus::HooksUntrusted)
        && login == Some(ProviderStatus::LoggedOut)
        && crate::agents::spec_by_kind(kind.as_str())
            .is_some_and(|spec| spec.capabilities.account_login_surface)
    {
        return AccountStatus::LoggedOut;
    }
    status
}

pub(crate) fn read_cached_account_rows(
    runtime: &RuntimePaths,
    config: &MachineConfig,
    now: Timestamp,
) -> Vec<CachedAccountRow> {
    let (catalog, _errors) = LoginCatalog::room_view(&config.accounts);
    let mut logins: Vec<ProviderLogin> = catalog.all().cloned().collect();
    logins.sort_by(|a, b| {
        (a.kind(), !a.name().is_default(), a.name()).cmp(&(
            b.kind(),
            !b.name().is_default(),
            b.name(),
        ))
    });
    let accounts = read_accounts_cache(&runtime.shared_accounts_path());
    let provider_spending = read_provider_spending_cache(&runtime.shared_provider_spending_path());
    let rate_limits = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime));
    let panels = panels_for_logins(
        runtime,
        &logins,
        &catalog,
        config,
        &accounts,
        &provider_spending,
        now,
    );
    let installed = BTreeSet::new();
    let reports = assemble_reports(
        &logins,
        &accounts,
        panels,
        &provider_spending,
        None,
        &ReportContext {
            now,
            day_cutoff_secs: None,
            config,
            installed: &installed,
            rate_limits: &rate_limits,
            spend_step: &|key| {
                if accounts.logins.contains_key(key) {
                    SpendFacts::read(runtime, key, now).step(&config.harness.auto_redeem, None, now)
                } else {
                    SpendStep::Subscription
                }
            },
        },
    );
    let ambient = crate::agents::ambient_env();
    logins
        .iter()
        .zip(reports)
        .map(|(login, report)| {
            let has_record = accounts.logins.contains_key(&report.account);
            let login_status = has_record.then_some(report.status);
            let setup_status = AccountStatus::of(login.health(&ambient).err().as_ref());
            let status = fold_account_status(
                &report.account.kind,
                setup_status,
                report.entitlement,
                login_status,
            );
            CachedAccountRow {
                kind: report.account.kind.clone(),
                account: report.account,
                status,
                login: login_status,
                plan: report.plan,
                plan_label: report.plan_label,
                plan_key: report.plan_key,
                capacity: report.capacity,
                window_readings: report.window_readings,
                windows: report
                    .windows
                    .into_iter()
                    .map(|window| AccountWindowView::new(window, now))
                    .collect(),
                spend_step: has_record.then_some(report.spend_step),
                extra_credits: report.extra_credits,
                reset_credits: report.reset_credits,
                day_budget: report.day_budget,
                month_budget: report.month_budget,
            }
        })
        .collect()
}

fn timestamp_from_millis(millis: u64) -> Option<Timestamp> {
    i64::try_from(millis)
        .ok()
        .and_then(|millis| Timestamp::from_millisecond(millis).ok())
}

#[cfg(test)]
mod tests;
