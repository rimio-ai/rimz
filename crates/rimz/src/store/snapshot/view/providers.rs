use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;

use crate::agents::AgentState;
use crate::agents::context::RateLimitWindowKey;
use crate::agents::{AgentAccount, AgentRateLimits, RateLimitWindow, SpendTally};
use crate::config::ProviderTabsMode;
use crate::ids::LoginKey;
use crate::theme::{
    BrandColor, provider_title_case, resolve_provider_brand, resolve_provider_identity,
};

use super::{ProviderPlan, RemoteControlBadge, SidebarProviderPanel, SidebarSnapshot};

impl SidebarSnapshot {
    #[cfg(test)]
    pub(crate) fn with_provider_aggregates(
        mut self,
        accounts: &crate::config::AccountsConfig,
        probed_accounts: &BTreeMap<LoginKey, AgentAccount>,
        remote_control: &BTreeMap<String, RemoteControlBadge>,
        provider_spending: &BTreeMap<LoginKey, SpendTally>,
        logins: &BTreeSet<LoginKey>,
    ) -> Self {
        self.providers = self.build_provider_panels(
            &self.theme,
            false,
            accounts,
            probed_accounts,
            remote_control,
            provider_spending,
            logins,
        );
        self
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "theme, scope override, accounts, probes, remote-control badges, spending, and shown logins stay separate inputs"
    )]
    pub(crate) fn build_provider_panels(
        &self,
        theme: &crate::config::ThemeConfig,
        all_providers: bool,
        accounts: &crate::config::AccountsConfig,
        probed_accounts: &BTreeMap<LoginKey, AgentAccount>,
        remote_control: &BTreeMap<String, RemoteControlBadge>,
        provider_spending: &BTreeMap<LoginKey, SpendTally>,
        logins: &BTreeSet<LoginKey>,
    ) -> Vec<SidebarProviderPanel> {
        let mut panels = Vec::new();
        for key in logins.iter().cloned() {
            let kind = key.kind.to_string();
            let sessions: Vec<&AgentState> = self
                .agents
                .iter()
                .filter(|agent| !agent.is_provider_subagent() && agent.login_key() == key)
                .collect();
            let active_sessions = u32::try_from(
                self.agent_panes
                    .iter()
                    .filter(|pane| {
                        pane.kind.as_str() == kind
                            && sessions
                                .iter()
                                .any(|agent| pane.agent_id.as_ref() == Some(&agent.agent_id))
                    })
                    .map(|pane| pane.pane_id.raw())
                    .collect::<BTreeSet<_>>()
                    .len(),
            )
            .unwrap_or(u32::MAX);
            let account = probed_accounts.get(&key);
            let tally = provider_spending.get(&key);
            let account_qualifies = account
                .is_some_and(|account| account_creates_provider_panel(&kind, account, tally));
            if sessions.is_empty() && !account_qualifies {
                continue;
            }

            let version = account.and_then(|account| account.version.clone());
            let sub_provider = account.and_then(|account| account.sub_provider.clone());
            let undecided = account.is_some_and(|account| account.is_undecided());

            let account_key = match account {
                Some(account) if !account.credentials.is_empty() => account.account_key.clone(),
                _ => sessions
                    .iter()
                    .filter(|agent| agent.account_key.is_some())
                    .max_by_key(|agent| (agent.registered_at, agent.agent_id.clone()))
                    .and_then(|agent| agent.account_key.clone()),
            };
            let metered = !undecided
                && account
                    .and_then(|account| account.metered)
                    .unwrap_or(account_key.is_some());
            let account_scope = account
                .map(|account| account.scope.clone())
                .unwrap_or_default();
            let plan = account.and_then(|account| {
                provider_plan(account.plan.as_deref(), account.plan_name.as_deref())
            });

            let identity = resolve_provider_identity(&kind, &theme.providers);
            let (color, color_rgb, color_role) = match identity.brand {
                BrandColor::Role(role) => (
                    resolve_provider_brand(&kind, &BTreeMap::new()).indexed(),
                    None,
                    Some(role),
                ),
                BrandColor::Indexed(index) => (index, None, None),
                BrandColor::Rgb(red, green, blue) => {
                    (identity.brand.indexed(), Some((red, green, blue)), None)
                }
                BrandColor::Brand { index, rgb } => (index, Some(rgb), None),
            };
            let remote_control = remote_control.get(&kind).copied().unwrap_or_default();
            let window_placeholders = crate::agents::spec_by_kind(&kind)
                .map(|definition| {
                    definition
                        .expected_windows
                        .iter()
                        .map(|&label| label.to_owned())
                        .collect()
                })
                .unwrap_or_default();
            let spending = tally.cloned();
            let logged_in = account.is_some_and(account_has_login_facts);
            let rank = ProviderRank {
                live: !sessions.is_empty(),
                week_sessions: tally.map_or(0, |tally| tally.week.sessions),
                month_sessions: tally.map_or(0, |tally| tally.month.sessions),
                year_sessions: tally.map_or(0, |tally| tally.year.sessions),
                logged_in: account_qualifies,
                credentials_updated_at_ms: account
                    .and_then(|account| account.credentials_updated_at_ms),
            };

            let mut panel = SidebarProviderPanel {
                kind,
                account: key.name.clone(),
                sub_provider,
                account_scope,
                entitlement: Default::default(),
                account_key,
                product_name: accounts.provider_title(&identity.product_name, &key),
                art: identity.art,
                art_tints: identity.art_tints,
                color,
                color_rgb,
                color_role,
                version,
                plan,
                metered,
                undecided,
                logged_in,
                alternates: Vec::new(),
                remote_control,
                active_sessions,
                spending: spending.map(std::sync::Arc::new),
                day_budget: None,
                month_budget: None,
                extra_credits: None,
                reset_credits: None,
                balance: None,
                redeem_forecast: None,
                window_placeholders,
                windows: Vec::new(),
            };
            panel.alternates = account
                .into_iter()
                .flat_map(|account| account.credentials.iter())
                .filter(|(provider, _)| Some(provider.as_str()) != panel.sub_provider.as_deref())
                .map(|(provider, credential)| {
                    let mut alternate = panel.clone();
                    alternate.sub_provider = Some(provider.to_owned());
                    alternate.account_scope = credential.scope.clone();
                    alternate.account_key = credential.account_key.clone();
                    alternate.plan =
                        provider_plan(credential.plan.as_deref(), credential.plan_name.as_deref());
                    alternate.metered = credential.metered.unwrap_or(false);
                    alternate.undecided = false;
                    alternate
                })
                .collect();
            panels.push((panel, rank));
        }

        let all = all_providers.then(|| "all".to_owned());
        let provider_list = all
            .as_ref()
            .map_or(theme.display.provider_list.as_slice(), std::slice::from_ref);
        resolve_provider_panels(
            panels,
            provider_list,
            theme.display.max_provider_blocks,
            theme.display.provider_tabs,
            theme.pets.enabled,
        )
    }

    #[cfg(test)]
    pub(crate) fn gather_live_windows(&mut self, floors: &BTreeMap<LoginKey, Timestamp>) {
        let mut providers = std::mem::take(&mut self.providers);
        self.gather_live_windows_into(&mut providers, floors);
        self.providers = providers;
    }

    pub(crate) fn gather_live_windows_into(
        &self,
        providers: &mut [SidebarProviderPanel],
        floors: &BTreeMap<LoginKey, Timestamp>,
    ) {
        let now = self.now;
        let agents = &self.agents;
        for panel in providers {
            let key = panel.login_key();
            let floor = floors.get(&key).copied();
            let sessions: Vec<&AgentState> = agents
                .iter()
                .filter(|agent| !agent.is_provider_subagent() && agent.login_key() == key)
                .collect();
            let sub_provider_is = |agent: &AgentState, provider: Option<&str>| {
                agent
                    .context
                    .as_ref()
                    .and_then(|context| context.sub_provider.as_deref())
                    == provider
            };
            if !panel.undecided {
                let credential_sessions: Vec<_> = sessions
                    .iter()
                    .copied()
                    .filter(|agent| {
                        sub_provider_is(agent, None)
                            || sub_provider_is(agent, panel.sub_provider.as_deref())
                    })
                    .collect();
                panel.windows = account_windows(
                    &credential_sessions,
                    panel.account_key.as_deref(),
                    floor,
                    now,
                );
            }
            for alternate in panel.alternates.iter_mut().filter(|alt| alt.metered) {
                let sessions: Vec<_> = sessions
                    .iter()
                    .copied()
                    .filter(|agent| sub_provider_is(agent, alternate.sub_provider.as_deref()))
                    .collect();
                alternate.windows =
                    account_windows(&sessions, alternate.account_key.as_deref(), floor, now);
            }
        }
    }
}

fn account_windows(
    sessions: &[&AgentState],
    account_key: Option<&str>,
    floor: Option<Timestamp>,
    now: Timestamp,
) -> Vec<RateLimitWindow> {
    let readings: Vec<AgentRateLimits> = sessions
        .iter()
        .filter(|agent| {
            account_key.is_none_or(|panel_key| {
                agent
                    .account_key
                    .as_deref()
                    .is_none_or(|key| key == panel_key)
            })
        })
        .filter_map(|agent| agent.context.as_ref()?.rate_limits.as_ref())
        .map(|limits| AgentRateLimits {
            windows: limits
                .windows
                .iter()
                .filter(|window| {
                    floor
                        .zip(window.observed_at)
                        .is_none_or(|(floor, observed)| observed >= floor)
                })
                .cloned()
                .collect(),
        })
        .collect();
    fresh_windows(readings.iter(), now)
}

fn provider_plan(plan: Option<&str>, name: Option<&str>) -> Option<ProviderPlan> {
    plan.filter(|plan| !plan.is_empty())
        .map(|tier| ProviderPlan {
            tier: tier.to_owned(),
            name: name.map(ToOwned::to_owned),
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct ProviderRank {
    live: bool,
    week_sessions: u32,
    month_sessions: u32,
    year_sessions: u32,
    logged_in: bool,
    credentials_updated_at_ms: Option<u64>,
}

fn sort_ranked_panels(panels: &mut [(SidebarProviderPanel, ProviderRank)]) {
    panels.sort_by(|(left_panel, left_rank), (right_panel, right_rank)| {
        right_rank
            .cmp(left_rank)
            .then_with(|| display_order(left_panel, right_panel))
    });
}

fn account_has_login_facts(account: &AgentAccount) -> bool {
    AgentAccount {
        version: None,
        ..account.clone()
    } != AgentAccount::default()
}

fn account_creates_provider_panel(
    kind: &str,
    account: &AgentAccount,
    tally: Option<&SpendTally>,
) -> bool {
    account.metered == Some(true)
        || (account.metered == Some(false)
            && !account.is_undecided()
            && super::model::kind_reads_unmetered_usage(kind))
        || account
            .account_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        || tally.is_some_and(|tally| tally.year.sessions > 0)
}

fn resolve_provider_panels(
    mut panels: Vec<(SidebarProviderPanel, ProviderRank)>,
    provider_list: &[String],
    max_provider_blocks: usize,
    provider_tabs: ProviderTabsMode,
    pets_enabled: bool,
) -> Vec<SidebarProviderPanel> {
    if provider_list.is_empty() {
        sort_ranked_panels(&mut panels);
        if !pets_enabled && !provider_tabs.tabs(panels.len()) {
            panels.truncate(max_provider_blocks);
        }
        return panels.into_iter().map(|(panel, _)| panel).collect();
    }

    let explicitly_named: BTreeSet<&str> = provider_list
        .iter()
        .filter_map(|kind| (kind != "all").then_some(kind.as_str()))
        .collect();
    let by_login: BTreeMap<LoginKey, (SidebarProviderPanel, ProviderRank)> = panels
        .into_iter()
        .map(|entry| (entry.0.login_key(), entry))
        .collect();
    let mut resolved = Vec::new();
    let mut emitted_named = BTreeSet::new();
    let mut emitted_all = false;
    for kind in provider_list {
        if kind == "all" {
            if !emitted_all {
                let mut remaining: Vec<(SidebarProviderPanel, ProviderRank)> = by_login
                    .values()
                    .filter(|(panel, _)| !explicitly_named.contains(panel.kind.as_str()))
                    .cloned()
                    .collect();
                sort_ranked_panels(&mut remaining);
                resolved.extend(remaining.into_iter().map(|(panel, _)| panel));
                emitted_all = true;
            }
            continue;
        }
        if emitted_named.insert(kind.as_str()) {
            let mut named: Vec<_> = by_login
                .values()
                .filter(|(panel, _)| &panel.kind == kind)
                .map(|(panel, _)| panel.clone())
                .collect();
            named.sort_by(display_order);
            resolved.extend(named);
        }
    }
    resolved
}

fn display_order(left: &SidebarProviderPanel, right: &SidebarProviderPanel) -> Ordering {
    display_rank(&left.kind)
        .cmp(&display_rank(&right.kind))
        .then_with(|| left.kind.cmp(&right.kind))
        .then_with(|| right.account.is_default().cmp(&left.account.is_default()))
        .then_with(|| left.account.cmp(&right.account))
}

fn display_rank(kind: &str) -> usize {
    crate::agents::known_kinds()
        .position(|known| known == kind)
        .unwrap_or(usize::MAX)
}

const LIVE_RENDER_LAG_BAND: jiff::SignedDuration = jiff::SignedDuration::from_secs(10);

pub(super) fn fresh_windows<'a>(
    readings: impl Iterator<Item = &'a AgentRateLimits>,
    now: Timestamp,
) -> Vec<RateLimitWindow> {
    let mut by_window: BTreeMap<RateLimitWindowKey, Vec<&RateLimitWindow>> = BTreeMap::new();
    for reading in readings {
        if reading.content_stale_at(now) {
            continue;
        }
        for window in &reading.windows {
            if window.used_percentage.is_none() {
                continue;
            }
            if window.resets_at.is_some_and(|reset| reset <= now) {
                continue;
            }
            by_window.entry(window.key()).or_default().push(window);
        }
    }
    let mut windows: Vec<RateLimitWindow> = by_window
        .into_values()
        .filter_map(|windows| {
            let newest = windows.iter().filter_map(|window| window.observed_at).max();
            windows
                .into_iter()
                .filter(|window| {
                    newest.is_none_or(|newest| {
                        window
                            .observed_at
                            .is_some_and(|at| newest.duration_since(at) <= LIVE_RENDER_LAG_BAND)
                    })
                })
                .max_by_key(|window| {
                    (
                        window.used_percentage,
                        window.observed_at,
                        window.source.is_authoritative(),
                        window.resets_at,
                        window.lifted,
                        window.duration_mins,
                        window.scope.as_ref().map(|scope| scope.label.as_str()),
                    )
                })
                .cloned()
        })
        .collect();
    sort_windows(&mut windows);
    windows
}

pub(crate) fn sort_windows(windows: &mut [RateLimitWindow]) {
    windows.sort_by(|left, right| match (&left.scope, &right.scope) {
        (None, None) => left
            .duration_mins
            .unwrap_or(u32::MAX)
            .cmp(&right.duration_mins.unwrap_or(u32::MAX)),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(_), Some(_)) => left.key().cmp(&right.key()),
    });
}

pub(super) fn format_plan_label(kind: &str, raw: &str, name: Option<&str>) -> String {
    match crate::agents::spec_by_kind(kind).map(|definition| &definition.plan_label) {
        Some(label) => label.format(raw, name),
        None => provider_title_case(raw),
    }
}
