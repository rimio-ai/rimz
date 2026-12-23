use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::model_refusal::{ModelRefusal, ModelRefusals};
use super::{AgentAccount, RoomLoginSet, find_definition};
use super::{
    AgentRateLimits, AgentTurnError, ProviderAccountScope, RateLimitWindow,
    context::RateLimitWindowKey,
};
use crate::RuntimePaths;
use crate::ids::LoginKey;

pub(crate) const INFORMATIONAL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) const ACCOUNTS_TTL: Duration = Duration::from_secs(10 * 60);

pub(super) fn probe_now() -> Timestamp {
    #[cfg(test)]
    if let Some(now) = crate::utils::time::pinned_clock() {
        return now;
    }
    Timestamp::now()
}

#[cfg(test)]
mod tests;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountsCache {
    pub logins: BTreeMap<LoginKey, ProviderRecord>,
}

impl AccountsCache {
    pub(crate) fn in_use(&self, logins: &RoomLoginSet) -> BTreeMap<LoginKey, AgentAccount> {
        let in_use = logins.keys_in_use();
        self.logins
            .iter()
            .filter(|(key, _)| in_use.contains(*key))
            .filter_map(|(key, record)| Some((key.clone(), record.display_account()?)))
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub probed_at_ms: u64,
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_probed_at_ms: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs_stamp: Option<u64>,
    pub account: Option<AgentAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<RecordedLogin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_error: Option<AccountProbeError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<AccountProfileState>,
    #[serde(default, skip_serializing_if = "AccountStamps::is_empty")]
    pub stamps: AccountStamps,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "live_credentials_seen"
    )]
    pub live_credentials: BTreeMap<String, u64>,
}

const LIVE_CREDENTIAL_TTL: Duration = Duration::from_secs(60);

fn live_credentials_seen<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Seen(BTreeMap<String, u64>),
        Names(BTreeSet<String>),
    }
    Ok(match Stored::deserialize(deserializer)? {
        Stored::Seen(seen) => seen,
        Stored::Names(names) => names.into_iter().map(|name| (name, 0)).collect(),
    })
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountStamps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub account_id_from_probe: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ReadingSource {
    Probe,
    Live,
    Usage,
}

impl AccountStamps {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn reading_is_current(stamp: Option<u64>, read_at_ms: u64) -> bool {
    stamp.is_none_or(|stamp| read_at_ms >= stamp)
}

pub(crate) fn merge_account_reading(
    account: &mut AgentAccount,
    stamps: &mut AccountStamps,
    reading: &AgentAccount,
    read_at_ms: u64,
    source: ReadingSource,
) -> bool {
    if source != ReadingSource::Probe && stamps.floor_at_ms.is_some_and(|floor| read_at_ms < floor)
    {
        return false;
    }
    let stated_id = |account: &AgentAccount| account.account_id.clone().filter(|id| !id.is_empty());
    let other_id = states_other(stated_id(account).as_ref(), stated_id(reading).as_ref());
    let other_owner = states_other(
        account.profile_fingerprint.as_ref(),
        reading.profile_fingerprint.as_ref(),
    );
    let other_credential =
        account.sub_provider != reading.sub_provider || account.scope != reading.scope;
    let before = (account.clone(), stamps.clone());
    let live_switch = source == ReadingSource::Live
        && other_id
        && !stamps.account_id_from_probe
        && reading_is_current(stamps.account_id_at_ms, read_at_ms);
    if source != ReadingSource::Probe {
        if states_other(account.sub_provider.as_ref(), reading.sub_provider.as_ref())
            || (!reading.scope.is_kind_wide() && reading.scope != account.scope)
        {
            return fill_credential_plan(account, reading);
        }
        if (other_id && !live_switch)
            || other_owner
            || states_other(account.account_key.as_ref(), reading.account_key.as_ref())
        {
            return false;
        }
    }
    let held_facts = stamps.plan_at_ms.is_some()
        || stamps.metered_at_ms.is_some()
        || stamps.account_id_at_ms.is_some();
    let switched = live_switch
        || source == ReadingSource::Probe
            && (other_id
                || other_owner
                || (held_facts && other_credential)
                || (reading_is_current(stamps.metered_at_ms, read_at_ms)
                    && states_other(account.metered.as_ref(), reading.metered.as_ref())));
    if switched {
        account.plan = None;
        account.plan_name = None;
        account.metered = None;
        account.account_id = None;
        *stamps = AccountStamps {
            floor_at_ms: Some(
                stamps
                    .floor_at_ms
                    .map_or(read_at_ms, |floor| floor.max(read_at_ms)),
            ),
            ..AccountStamps::default()
        };
    }
    if let Some(plan) = reading
        .plan
        .as_deref()
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        && reading_is_current(stamps.plan_at_ms, read_at_ms)
    {
        let plan_name = if reading.plan_name.is_some() || account.plan.as_deref() != Some(plan) {
            reading.plan_name.clone()
        } else {
            account.plan_name.clone()
        };
        if account.plan.as_deref() != Some(plan) || account.plan_name != plan_name {
            account.plan = Some(plan.to_owned());
            account.plan_name = plan_name;
            stamps.plan_at_ms = Some(read_at_ms);
        }
    }
    if let Some(metered) = reading.metered
        && reading_is_current(stamps.metered_at_ms, read_at_ms)
        && account.metered != Some(metered)
    {
        account.metered = Some(metered);
        stamps.metered_at_ms = Some(read_at_ms);
    }
    if let Some(account_id) = stated_id(reading) {
        if account.account_id.as_ref() == Some(&account_id) {
            stamps.account_id_from_probe |= source == ReadingSource::Probe;
        } else if reading_is_current(stamps.account_id_at_ms, read_at_ms) {
            account.account_id = Some(account_id);
            stamps.account_id_at_ms = Some(read_at_ms);
            stamps.account_id_from_probe = source == ReadingSource::Probe;
        }
    }
    account.version = super::version::newest_version(
        account
            .version
            .as_deref()
            .into_iter()
            .chain(reading.version.as_deref()),
    )
    .map(str::to_owned);
    (account.clone(), stamps.clone()) != before
}

fn fill_credential_plan(account: &mut AgentAccount, reading: &AgentAccount) -> bool {
    let Some(plan) = reading
        .plan
        .as_deref()
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
    else {
        return false;
    };
    let Some(credential) = account.credentials.values_mut().find(|credential| {
        credential.plan.is_none()
            && !states_other(
                credential.account_key.as_ref(),
                reading.account_key.as_ref(),
            )
            && match reading.sub_provider.as_deref() {
                Some(provider) => credential.sub_provider.as_deref() == Some(provider),
                None => credential.scope == reading.scope,
            }
    }) else {
        return false;
    };
    credential.plan = Some(plan.to_owned());
    credential.plan_name.clone_from(&reading.plan_name);
    true
}

fn states_other<T: PartialEq>(stored: Option<&T>, read: Option<&T>) -> bool {
    matches!((stored, read), (Some(stored), Some(read)) if stored != read)
}

impl ProviderRecord {
    pub(crate) fn merge_reading(
        &mut self,
        reading: &AgentAccount,
        read_at_ms: u64,
        source: ReadingSource,
    ) -> bool {
        let created = self.account.is_none();
        let account = self.account.get_or_insert_default();
        let changed = merge_account_reading(account, &mut self.stamps, reading, read_at_ms, source);
        if created && !changed {
            self.account = None;
        }
        changed
    }

    pub(crate) fn see_live_credentials<'a>(
        &mut self,
        providers: impl IntoIterator<Item = &'a str>,
        now_ms: u64,
    ) -> bool {
        let selected = self
            .account
            .as_ref()
            .and_then(|account| account.sub_provider.clone());
        let before = self.live_credentials.clone();
        self.live_credentials.retain(|provider, seen| {
            live_credential_is_fresh(*seen, now_ms) && selected.as_ref() != Some(provider)
        });
        let raise_after_ms = LIVE_CREDENTIAL_TTL.as_millis() as u64 / 3;
        for provider in providers {
            if selected.as_deref() == Some(provider) {
                continue;
            }
            let seen = self
                .live_credentials
                .entry(provider.to_owned())
                .or_default();
            if now_ms.saturating_sub(*seen) >= raise_after_ms {
                *seen = now_ms;
            }
        }
        self.live_credentials != before
    }
}

fn live_credential_is_fresh(seen_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(seen_ms) < LIVE_CREDENTIAL_TTL.as_millis() as u64
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountProfileState {
    pub attempted_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AccountProfileAnswer>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountProfileAnswer {
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    pub read_at_ms: u64,
}

impl std::fmt::Debug for AccountProfileAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountProfileAnswer")
            .field("owner", &"<redacted>")
            .field("basis", &self.basis)
            .field("plan", &self.plan)
            .field("plan_name", &self.plan_name)
            .field("read_at_ms", &self.read_at_ms)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedLogin {
    LoggedIn,
    LoggedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KnownLogin {
    pub(crate) login: RecordedLogin,
    pub(crate) at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    LoggedIn,
    LoggedOut,
    Unavailable,
}

impl ProviderRecord {
    pub(crate) fn display_account(&self) -> Option<AgentAccount> {
        let mut account = self.account.clone()?;
        if account.credentials.is_empty() {
            return Some(account);
        }
        let now_ms = crate::utils::time::unix_now_ms();
        let live: Vec<&String> = self
            .live_credentials
            .iter()
            .filter(|(_, seen)| live_credential_is_fresh(**seen, now_ms))
            .map(|(provider, _)| provider)
            .collect();
        account
            .credentials
            .retain(|provider, _| live.contains(&provider));
        for provider in live {
            account
                .credentials
                .entry(provider.clone())
                .or_insert_with(|| AgentAccount {
                    sub_provider: Some(provider.clone()),
                    ..AgentAccount::default()
                });
        }
        Some(account)
    }

    pub fn login_is_ambiguous(&self) -> bool {
        self.ok
            && self.login.is_none()
            && self.account.as_ref().is_some_and(|account| {
                let facts = AgentAccount {
                    version: None,
                    ..account.clone()
                };
                account.version.is_some() && facts == AgentAccount::default()
            })
    }

    pub(crate) fn known_login(&self) -> Option<KnownLogin> {
        let login = match ProviderStatus::from_record(Some(self)) {
            ProviderStatus::LoggedIn => RecordedLogin::LoggedIn,
            ProviderStatus::LoggedOut => RecordedLogin::LoggedOut,
            ProviderStatus::Unavailable if !self.ok => self.login?,
            ProviderStatus::Unavailable => return None,
        };
        Some(KnownLogin {
            login,
            at_ms: self.login_at_ms.unwrap_or(self.probed_at_ms),
        })
    }
}

impl ProviderStatus {
    pub fn from_record(record: Option<&ProviderRecord>) -> Self {
        let Some(record) = record.filter(|record| record.ok) else {
            return Self::Unavailable;
        };
        match record.login {
            Some(RecordedLogin::LoggedIn) => Self::LoggedIn,
            Some(RecordedLogin::LoggedOut) => Self::LoggedOut,
            None if record.login_is_ambiguous() => Self::Unavailable,
            None if record.account.is_some() => Self::LoggedIn,
            None => Self::LoggedOut,
        }
    }

    pub(crate) fn at_launch(record: Option<&ProviderRecord>, now_ms: u64) -> Self {
        let Some(record) = record.filter(|record| !record.ok) else {
            return Self::from_record(record);
        };
        record
            .known_login()
            .filter(|known| now_ms.saturating_sub(known.at_ms) <= ACCOUNTS_TTL.as_millis() as u64)
            .map_or(Self::Unavailable, |known| known.login.into())
    }
}

impl From<RecordedLogin> for ProviderStatus {
    fn from(login: RecordedLogin) -> Self {
        match login {
            RecordedLogin::LoggedIn => Self::LoggedIn,
            RecordedLogin::LoggedOut => Self::LoggedOut,
        }
    }
}

pub(crate) fn read_accounts_cache(path: &Path) -> AccountsCache {
    crate::disk::atomic::read_json_cache(path)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccountBinding {
    scope: ProviderAccountScope,
    account_key: String,
}

impl std::fmt::Debug for ProviderAccountBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderAccountBinding")
            .field("scope", &self.scope)
            .field("account_key", &"<redacted>")
            .finish()
    }
}

impl ProviderAccountBinding {
    fn new(scope: ProviderAccountScope, account_key: String) -> Option<Self> {
        (!account_key.trim().is_empty()).then_some(Self { scope, account_key })
    }

    #[doc(hidden)]
    #[cfg(any(test, feature = "testkit"))]
    pub fn scope(&self) -> &ProviderAccountScope {
        &self.scope
    }

    pub(crate) fn account_key(&self) -> &str {
        &self.account_key
    }

    #[doc(hidden)]
    #[cfg(any(test, feature = "testkit"))]
    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value)
            .ok()
            .filter(|binding: &Self| !binding.account_key.trim().is_empty())
    }

    fn display_label(&self, kind: &str) -> String {
        if let Some(label) =
            find_definition(kind).and_then(|adapter| adapter.account_label(&self.scope))
        {
            return label;
        }
        match self.scope.sub_provider_parts() {
            Some((provider, variant)) => format!("{kind} {provider} {variant}"),
            None => kind.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagedLaunchState {
    PendingResolution,
    Unsupported,
    Unresolved,
    Bound(ProviderAccountBinding),
}

impl ManagedLaunchState {
    pub fn binding(&self) -> Option<&ProviderAccountBinding> {
        match self {
            Self::Bound(binding) => Some(binding),
            Self::PendingResolution | Self::Unsupported | Self::Unresolved => None,
        }
    }

    pub(crate) fn exact_account_applies(&self) -> bool {
        matches!(self, Self::Unresolved | Self::Bound(_))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsageIdentity {
    pub scope: ProviderAccountScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_stamp: Option<u64>,
}

impl AccountUsageIdentity {
    pub(super) fn binding(&self) -> Option<ProviderAccountBinding> {
        ProviderAccountBinding::new(self.scope.clone(), self.account_key.clone()?)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderCapacity {
    pub(crate) windows: Vec<RateLimitWindow>,
    refusals: BTreeMap<String, ModelRefusal>,
}

impl ProviderCapacity {
    pub fn read(runtime: &RuntimePaths, key: &LoginKey) -> Option<Self> {
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime));
        let floor_ms = identity_floor_ms(runtime, key);
        let windows = cache
            .entries
            .get(&key.clone().into())
            .filter(|entry| entry.scope.is_kind_wide())
            .map(|entry| since_floor(entry.limits.windows.clone(), floor_ms));
        let refusals = ModelRefusals::read(&runtime.shared_model_refusals_path()).login(key);
        if windows.is_none() && refusals.is_empty() {
            return None;
        }
        Some(Self {
            windows: windows.unwrap_or_default(),
            refusals,
        })
    }

    fn read_bound(
        runtime: &RuntimePaths,
        key: &LoginKey,
        binding: &ProviderAccountBinding,
    ) -> Option<Self> {
        let cache = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime));
        let entry = cache
            .entries
            .get(&AccountUsageKey::new(key.clone(), binding.scope.clone()))?;
        entry_matches_binding(entry, binding).then(|| Self {
            windows: since_floor(
                entry
                    .bound_limits
                    .as_ref()
                    .unwrap_or(&entry.limits)
                    .windows
                    .clone(),
                identity_floor_ms(runtime, key),
            ),
            refusals: BTreeMap::new(),
        })
    }

    pub(crate) fn read_all(
        runtime: &RuntimePaths,
        logins: &RoomLoginSet,
    ) -> BTreeMap<LoginKey, Self> {
        let in_use = logins.keys_in_use();
        let mut refusals = ModelRefusals::read(&runtime.shared_model_refusals_path()).logins;
        let accounts = read_accounts_cache(&runtime.shared_accounts_path());
        let mut capacities: BTreeMap<_, _> =
            read_rate_limits_cache(&RateLimitsCache::shared_path(runtime))
                .entries
                .into_iter()
                .filter(|(key, entry)| {
                    key.scope.is_kind_wide()
                        && entry.scope.is_kind_wide()
                        && in_use.contains(&key.login)
                })
                .map(|(key, entry)| {
                    let refusals = refusals.remove(&key.login).unwrap_or_default();
                    let floor_ms = accounts
                        .logins
                        .get(&key.login)
                        .and_then(|record| record.stamps.floor_at_ms);
                    (
                        key.login,
                        Self {
                            windows: since_floor(entry.limits.windows, floor_ms),
                            refusals,
                        },
                    )
                })
                .collect();
        for (login, refusals) in refusals {
            if in_use.contains(&login) {
                capacities.insert(
                    login,
                    Self {
                        refusals,
                        ..Self::default()
                    },
                );
            }
        }
        capacities
    }

    pub(crate) fn from_windows(windows: Vec<RateLimitWindow>) -> Self {
        Self {
            windows,
            refusals: BTreeMap::new(),
        }
    }

    pub(crate) fn from_rate_limits_cache(
        rate_limits: &RateLimitsCache,
        key: &LoginKey,
        scope: &ProviderAccountScope,
        floor_ms: Option<u64>,
    ) -> Option<Self> {
        let entry = rate_limits
            .entries
            .get(&AccountUsageKey::new(key.clone(), scope.clone()))
            .filter(|entry| entry.scope == *scope)?;
        Some(Self::from_windows(since_floor(
            entry.limits.windows.clone(),
            floor_ms,
        )))
    }

    #[cfg(test)]
    pub(crate) fn with_refusal(mut self, model: &str, at: Timestamp, label: &str) -> Self {
        self.refusals.insert(
            super::model_refusal::model_key(model),
            ModelRefusal {
                refused_at: at,
                succeeded_at: None,
                label: Some(label.to_owned()),
            },
        );
        self
    }

    pub(super) fn refusal(&self, model: Option<&str>) -> Option<&ModelRefusal> {
        let key = super::model_refusal::parsed_model_key(model?)?;
        self.refusals
            .iter()
            .filter(|(recorded, _)| {
                super::model_display::ParsedModel::parse(recorded)
                    .match_key()
                    .is_some_and(|recorded| recorded.covers(&key))
            })
            .map(|(_, refusal)| refusal)
            .max_by_key(|refusal| (refusal.stands(), refusal.refused_at))
    }

    pub fn model_refused(&self, model: Option<&str>) -> bool {
        self.refusal(model).is_some_and(ModelRefusal::stands)
    }

    pub(crate) fn unscoped_windows(&self) -> Vec<RateLimitWindow> {
        self.windows
            .iter()
            .filter(|window| window.scope.is_none())
            .cloned()
            .collect()
    }

    pub(crate) fn projected_windows(
        &self,
        now: Timestamp,
    ) -> impl Iterator<Item = RateLimitWindow> + '_ {
        self.windows
            .iter()
            .cloned()
            .map(move |window| window.projected_at(now))
    }

    fn raw_window_of_span(&self, span: WindowSpan) -> Option<&RateLimitWindow> {
        self.windows
            .iter()
            .rfind(|window| window.scope.is_none() && window.duration_mins == Some(span.minutes()))
    }

    fn longer_window_spent(&self, span: WindowSpan, now: Timestamp) -> bool {
        let mins = span.minutes();
        self.duration_windows().any(|other| {
            !other.lifted
                && other
                    .duration_mins
                    .is_some_and(|other_mins| other_mins > mins)
                && window_spent_unreset(other, now)
        })
    }

    pub(crate) fn window_of_span(
        &self,
        span: WindowSpan,
        now: Timestamp,
    ) -> Option<RateLimitWindow> {
        self.raw_window_of_span(span)
            .cloned()
            .map(|window| window.projected_at(now))
    }

    pub(crate) fn window_reading(
        &self,
        span: WindowSpan,
        now: Timestamp,
    ) -> Option<ProjectedWindow> {
        let raw = self.raw_window_of_span(span)?;
        if raw.lifted {
            return Some(ProjectedWindow {
                remaining_percentage: Some(100),
                resets_at: None,
                lifted: true,
                clock: None,
            });
        }
        let projected = raw.clone().projected_at(now);
        let lapsed = raw.resets_at.is_some_and(|reset| reset <= now);
        let clock = if lapsed {
            Some(WindowClock::Lapsed)
        } else if raw.clock_not_begun(now) {
            Some(WindowClock::NotStarted)
        } else if raw.used_percentage.is_some() && raw.resets_at.is_some() {
            Some(WindowClock::Running)
        } else {
            None
        };
        let forced_spent = !projected.is_spent() && self.longer_window_spent(span, now);
        let remaining_percentage = if forced_spent {
            Some(0)
        } else {
            projected.remaining_percentage(now)
        };
        let resets_at = if forced_spent {
            None
        } else if lapsed {
            raw.fixed_period.then_some(projected.resets_at).flatten()
        } else if raw.clock_not_begun(now) {
            None
        } else {
            projected.resets_at
        };
        Some(ProjectedWindow {
            remaining_percentage,
            resets_at,
            lifted: false,
            clock,
        })
    }

    pub(crate) fn window_readings(&self, now: Timestamp) -> ProjectedWindows {
        ProjectedWindows {
            five_hour: self.window_reading(WindowSpan::FiveHour, now),
            seven_day: self.window_reading(WindowSpan::SevenDay, now),
        }
    }

    pub(crate) fn longest_window_observation(&self, now: Timestamp) -> Option<RateLimitWindow> {
        Some(self.duration_window()?.clone().projected_at(now))
    }

    pub fn latest_spent_window_reset(&self, now: Timestamp) -> Option<Timestamp> {
        self.latest_spent_window(now)?.resets_at
    }

    pub(crate) fn latest_spent_window(&self, now: Timestamp) -> Option<RateLimitWindow> {
        self.projected_duration_windows(now)
            .filter(|window| window.spent_with_future_reset(now))
            .max_by_key(|window| window.resets_at)
    }

    pub(crate) fn known_unused(&self, now: Timestamp) -> bool {
        let mut windows = self.projected_duration_windows(now).peekable();
        windows.peek().is_some()
            && windows.all(|window| {
                window.lifted
                    || window
                        .used_percentage
                        .is_some_and(|used| used == 0 || window.not_started(now))
            })
    }

    pub fn latest_spent_window_reset_for_model(
        &self,
        now: Timestamp,
        model: Option<&str>,
    ) -> Option<Timestamp> {
        self.model_windows(model)
            .filter(|window| window.is_spent())
            .filter_map(|window| window.resets_at.filter(|reset| *reset > now))
            .chain(self.latest_spent_window_reset(now))
            .max()
    }

    pub(crate) fn subscription_budget_available_for_model(
        &self,
        now: Timestamp,
        model: Option<&str>,
    ) -> bool {
        self.subscription_budget_available(now)
            && !self.model_refused(model)
            && self
                .model_windows(model)
                .all(|window| !window_spent_unreset(window, now))
    }

    pub(crate) fn window_spent(&self, agent: &super::AgentState, now: Timestamp) -> bool {
        self.subscription_exhausted_for_model(now, agent.current_model())
    }

    pub(crate) fn login_window_spent(
        runtime: &RuntimePaths,
        agent: &super::AgentState,
        now: Timestamp,
    ) -> bool {
        Self::read(runtime, &agent.login_key())
            .is_some_and(|capacity| capacity.window_spent(agent, now))
    }

    pub(crate) fn compaction_blocked(
        &self,
        agent: &super::AgentState,
        now: Timestamp,
        paid_carries: impl FnOnce() -> bool,
    ) -> bool {
        self.model_exhausted(now, agent.current_model())
            || (self.subscription_exhausted_for_model(now, None) && !paid_carries())
    }

    pub fn login_compaction_blocked(
        runtime: &RuntimePaths,
        agent: &super::AgentState,
        now: Timestamp,
    ) -> bool {
        let login = agent.login_key();
        Self::read(runtime, &login).is_some_and(|capacity| {
            capacity.compaction_blocked(agent, now, || {
                super::credits::read_credits_cache(&runtime.shared_credits_path())
                    .paid_usage_carries(&login, now)
            })
        })
    }

    pub(crate) fn subscription_exhausted_for_model(
        &self,
        now: Timestamp,
        model: Option<&str>,
    ) -> bool {
        self.duration_windows()
            .any(|window| window_spent_unreset(window, now))
            || self.model_exhausted(now, model)
    }

    pub(crate) fn model_exhausted(&self, now: Timestamp, model: Option<&str>) -> bool {
        self.model_refused(model)
            || self
                .model_windows(model)
                .any(|window| window_spent_unreset(window, now))
    }

    pub(super) fn confirms_refusal(&self, model: &str, marker: &AgentTurnError) -> bool {
        let at = marker.at;
        let Ok(deadline) = at.checked_add(super::model_refusal::CONFIRM_WINDOW) else {
            return false;
        };
        if marker.refill_at.is_some() {
            return false;
        }
        let mut covering = self.covering_windows(Some(model)).peekable();
        covering.peek().is_some()
            && covering.all(|window| {
                !window.is_spent()
                    && window.observed_at.is_some_and(|observed| {
                        observed > at
                            && observed <= deadline
                            && !renewed_after(window, observed, at)
                    })
            })
    }

    pub(crate) fn read_since(&self, model: Option<&str>, at: Timestamp) -> Option<bool> {
        let mut covering = self.covering_windows(model).peekable();
        covering.peek()?;
        Some(covering.all(|window| window.observed_at.is_some_and(|observed| observed > at)))
    }

    fn covering_windows(&self, model: Option<&str>) -> impl Iterator<Item = &RateLimitWindow> {
        self.duration_windows().chain(self.model_windows(model))
    }

    fn model_windows(&self, model: Option<&str>) -> impl Iterator<Item = &RateLimitWindow> {
        let model = model.and_then(|model| {
            crate::agents::model_display::ParsedModel::parse(launch_model_id(model)).match_key()
        });
        self.windows.iter().filter(move |window| {
            let Some(scope) = window
                .scope
                .as_ref()
                .and_then(|scope| scope.id.strip_prefix("model:"))
                .and_then(|scope| {
                    crate::agents::model_display::ParsedModel::parse(scope).match_key()
                })
            else {
                return false;
            };
            window.duration_mins.is_some_and(|mins| mins > 0)
                && model
                    .as_ref()
                    .is_some_and(|model| model.matches_scope(&scope))
        })
    }

    fn subscription_budget_available(&self, now: Timestamp) -> bool {
        let mut has_known_available = false;
        for window in self.projected_duration_windows(now) {
            if window_spent_unreset(&window, now) {
                return false;
            }
            has_known_available |= window.used_percentage.is_some() && !window.is_spent();
        }
        has_known_available
    }

    fn spent_window(&self, now: Timestamp) -> Option<RateLimitWindow> {
        self.windows
            .iter()
            .filter(|window| {
                window.scope.is_none()
                    && window.is_spent()
                    && window.resets_at.is_some_and(|reset| reset > now)
            })
            .min_by_key(|window| window.resets_at)
            .cloned()
    }

    fn duration_window(&self) -> Option<&RateLimitWindow> {
        self.duration_windows()
            .max_by_key(|window| window.duration_mins)
    }

    fn duration_windows(&self) -> impl Iterator<Item = &RateLimitWindow> {
        self.windows.iter().filter(|window| {
            window.scope.is_none() && window.duration_mins.is_some_and(|mins| mins > 0)
        })
    }

    fn projected_duration_windows(
        &self,
        now: Timestamp,
    ) -> impl Iterator<Item = RateLimitWindow> + '_ {
        self.duration_windows()
            .cloned()
            .map(move |window| window.projected_at(now))
    }
}

impl super::AgentState {
    pub(crate) fn limit_refill(
        &self,
        capacity: Option<&ProviderCapacity>,
        model: Option<&str>,
        now: Timestamp,
    ) -> Option<Timestamp> {
        let stated = self
            .displayed_turn_error(now)
            .and_then(|(_, marker)| marker.refill_at)
            .filter(|refill| *refill > now);
        let spent =
            capacity.and_then(|capacity| capacity.latest_spent_window_reset_for_model(now, model));
        stated.max(spent)
    }

    pub(crate) fn stated_refill_lifted(
        &self,
        capacity: Option<&ProviderCapacity>,
        model: Option<&str>,
        now: Timestamp,
    ) -> bool {
        self.displayed_turn_error(now)
            .and_then(|(_, marker)| marker.refill_at)
            .is_some_and(|refill| refill <= now)
            && capacity
                .is_none_or(|capacity| !capacity.subscription_exhausted_for_model(now, model))
    }
}

pub(super) fn launch_model_id(model: &str) -> &str {
    super::all_definitions()
        .flat_map(|definition| definition.spec().launch.definitions.models)
        .find(|entry| entry.name == model)
        .map_or(model, |entry| entry.id)
}

fn identity_floor_ms(runtime: &RuntimePaths, key: &LoginKey) -> Option<u64> {
    read_accounts_cache(&runtime.shared_accounts_path())
        .logins
        .get(key)
        .and_then(|record| record.stamps.floor_at_ms)
}

fn since_floor(mut windows: Vec<RateLimitWindow>, floor_ms: Option<u64>) -> Vec<RateLimitWindow> {
    windows.retain(|window| {
        floor_ms
            .zip(window.observed_at)
            .is_none_or(|(floor, observed)| observed.as_millisecond() >= floor as i64)
    });
    windows
}

fn entry_matches_binding(entry: &RateLimitCacheEntry, binding: &ProviderAccountBinding) -> bool {
    entry.scope == binding.scope && entry.account_key.as_deref() == Some(binding.account_key())
}

#[doc(hidden)]
pub fn provider_budget_gate(
    runtime: &RuntimePaths,
    key: &LoginKey,
    binding: &ProviderAccountBinding,
    now: Timestamp,
) -> Option<String> {
    let window = ProviderCapacity::read_bound(runtime, key, binding)?.spent_window(now)?;
    let reset = window.resets_at?;
    let used_percentage = window.used_percentage.unwrap_or(100);
    let window_label = window
        .duration_mins
        .map(crate::theme::fmt::window_duration_label)
        .unwrap_or_else(|| "quota".to_owned());
    Some(format!(
        "{} {window_label} window exhausted ({used_percentage}% used); resets at {reset}",
        binding.display_label(key.kind.as_str()),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowSpan {
    FiveHour,
    SevenDay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WindowClock {
    Running,
    NotStarted,
    Lapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ProjectedWindow {
    pub(crate) remaining_percentage: Option<u8>,
    pub(crate) resets_at: Option<Timestamp>,
    lifted: bool,
    clock: Option<WindowClock>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProjectedWindows {
    #[serde(rename = "5h")]
    five_hour: Option<ProjectedWindow>,
    #[serde(rename = "7d")]
    seven_day: Option<ProjectedWindow>,
}

impl WindowSpan {
    pub const fn minutes(self) -> u32 {
        match self {
            Self::FiveHour => 5 * 60,
            Self::SevenDay => 7 * 24 * 60,
        }
    }
}

impl std::fmt::Display for WindowSpan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::FiveHour => "5h",
            Self::SevenDay => "7d",
        })
    }
}

impl std::str::FromStr for WindowSpan {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "5h" => Ok(Self::FiveHour),
            "7d" => Ok(Self::SevenDay),
            other => Err(format!("unknown window span `{other}`; use 5h or 7d")),
        }
    }
}

fn window_spent_unreset(window: &RateLimitWindow, now: Timestamp) -> bool {
    window.is_spent() && window.resets_at.is_none_or(|reset| reset > now)
}

fn renewed_after(window: &RateLimitWindow, observed: Timestamp, at: Timestamp) -> bool {
    let Some(reset) = window.resets_at else {
        return false;
    };
    if reset > at && reset <= observed {
        return true;
    }
    let Some(mins) = window.duration_mins else {
        return false;
    };
    !window.fixed_period
        && !window.not_started(observed)
        && reset
            .checked_sub(jiff::SignedDuration::from_secs(i64::from(mins) * 60))
            .is_ok_and(|start| start > at)
}

const RATE_LIMITS_CACHE_VERSION: u32 = 7;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AccountUsageKey {
    pub login: LoginKey,
    pub scope: ProviderAccountScope,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid usage key `{0}`; expected `<kind>@<name>[/<provider>/<variant>]`")]
pub struct InvalidAccountUsageKey(String);

impl AccountUsageKey {
    pub fn new(login: LoginKey, scope: ProviderAccountScope) -> Self {
        Self { login, scope }
    }

    pub(super) fn deserialize_map<'de, D, V>(deserializer: D) -> Result<BTreeMap<Self, V>, D::Error>
    where
        D: serde::Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let entries = BTreeMap::<String, V>::deserialize(deserializer)?;
        Ok(entries
            .into_iter()
            .filter_map(|(key, value)| Some((key.parse().ok()?, value)))
            .collect())
    }
}

impl From<LoginKey> for AccountUsageKey {
    fn from(login: LoginKey) -> Self {
        Self::new(login, ProviderAccountScope::KindWide)
    }
}

impl std::str::FromStr for AccountUsageKey {
    type Err = InvalidAccountUsageKey;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut parts = value.split('/');
        let invalid = || InvalidAccountUsageKey(value.to_owned());
        let login = parts
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?;
        let scope = match (parts.next(), parts.next(), parts.next()) {
            (None, None, None) => ProviderAccountScope::KindWide,
            (Some(provider), Some(variant), None)
                if !provider.is_empty() && !variant.is_empty() =>
            {
                ProviderAccountScope::sub_provider(provider, variant)
            }
            _ => return Err(invalid()),
        };
        Ok(Self::new(login, scope))
    }
}

impl TryFrom<String> for AccountUsageKey {
    type Error = InvalidAccountUsageKey;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<AccountUsageKey> for String {
    fn from(value: AccountUsageKey) -> Self {
        value.to_string()
    }
}

impl std::fmt::Display for AccountUsageKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.login)?;
        if let ProviderAccountScope::SubProvider { provider, variant } = &self.scope {
            write!(f, "/{provider}/{variant}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitsCache {
    pub version: u32,
    pub refreshed_at_ms: u64,
    #[serde(
        default,
        deserialize_with = "AccountUsageKey::deserialize_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub entries: BTreeMap<AccountUsageKey, RateLimitCacheEntry>,
}

impl RateLimitsCache {
    pub fn shared_path(runtime: &RuntimePaths) -> PathBuf {
        runtime.shared_rate_limits_path(RATE_LIMITS_CACHE_VERSION)
    }

    pub(crate) fn shared_lock(runtime: &RuntimePaths) -> PathBuf {
        runtime.shared_rate_limits_lock(RATE_LIMITS_CACHE_VERSION)
    }
}

impl Default for RateLimitsCache {
    fn default() -> Self {
        Self {
            version: RATE_LIMITS_CACHE_VERSION,
            refreshed_at_ms: 0,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateLimitCacheEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_spotted_at_ms: Option<u64>,
    #[serde(default)]
    pub scope: ProviderAccountScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default)]
    pub limits: AgentRateLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_limits: Option<AgentRateLimits>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingRefill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_since_ms: Option<u64>,
}

impl std::fmt::Debug for RateLimitCacheEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimitCacheEntry")
            .field("reset_spotted_at_ms", &self.reset_spotted_at_ms)
            .field("scope", &self.scope)
            .field(
                "account_key",
                &self.account_key.as_ref().map(|_| "<redacted>"),
            )
            .field("limits", &self.limits)
            .field("bound_limits", &self.bound_limits)
            .field("pending", &self.pending)
            .field("unknown_since_ms", &self.unknown_since_ms)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingRefill {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
    pub used_percentage: u8,
    pub first_seen_at: Timestamp,
}

impl PendingRefill {
    pub(crate) fn key(&self) -> RateLimitWindowKey {
        self.scope_id.as_ref().map_or_else(
            || RateLimitWindowKey::Duration(self.duration_mins),
            |scope| RateLimitWindowKey::Scope(scope.clone()),
        )
    }
}

pub fn read_rate_limits_cache(path: &Path) -> RateLimitsCache {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|cache: &RateLimitsCache| cache.version == RATE_LIMITS_CACHE_VERSION)
        .unwrap_or_default()
}

pub fn cached_usage_read_at(runtime: &RuntimePaths, key: &LoginKey) -> Option<Timestamp> {
    let floor_ms = identity_floor_ms(runtime, key);
    read_rate_limits_cache(&RateLimitsCache::shared_path(runtime))
        .entries
        .into_iter()
        .filter(|(usage_key, _)| usage_key.login == *key)
        .flat_map(|(_, entry)| {
            since_floor(entry.limits.windows, floor_ms)
                .into_iter()
                .filter_map(|window| window.observed_at)
        })
        .max()
        .or_else(|| {
            let cache = crate::agents::credits::read_credits_cache(&runtime.shared_credits_path());
            cache
                .logins
                .get(key)
                .into_iter()
                .chain(
                    cache
                        .scoped
                        .iter()
                        .filter(|(usage_key, _)| usage_key.login == *key)
                        .map(|(_, entry)| entry),
                )
                .filter(|entry| {
                    entry.ok && floor_ms.is_none_or(|floor| entry.observed_at_ms >= floor)
                })
                .filter_map(|entry| i64::try_from(entry.observed_at_ms).ok())
                .filter_map(|ms| Timestamp::from_millisecond(ms).ok())
                .max()
        })
}

pub(super) fn file_mtime_ms(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "account facts move directly into the cache without another allocation"
)]
pub enum AccountProbe {
    Found(super::AgentAccount),
    LoggedOut,
    Unavailable(AccountProbeError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountProbeError {
    SpawnFailed,
    TimedOut,
    ExitNonZero(Option<i32>),
    UnparseableOutput,
    ReadFailed,
    SourceUnavailable,
}

impl std::fmt::Display for AccountProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed => f.write_str("could not start"),
            Self::TimedOut => f.write_str("timed out"),
            Self::ExitNonZero(Some(code)) => write!(f, "exited {code}"),
            Self::ExitNonZero(None) => f.write_str("terminated by signal"),
            Self::UnparseableOutput => f.write_str("unparseable output"),
            Self::ReadFailed => f.write_str("could not read credentials"),
            Self::SourceUnavailable => f.write_str("account source unavailable"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedemptionCode {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
    Unknown,
    Cooldown,
}

impl RedemptionCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::NothingToReset => "nothing_to_reset",
            Self::NoCredit => "no_credit",
            Self::AlreadyRedeemed => "already_redeemed",
            Self::Unknown => "unknown",
            Self::Cooldown => "cooldown",
        }
    }
}

pub struct ResetCreditOffer {
    pub(crate) capacity: Option<ProviderCapacity>,
    pub(crate) credits: super::ResetCredits,
    pub(crate) extra_credits: Option<super::ExtraCredits>,
    pub(crate) hold: Option<RedeemHold>,
    action: Box<dyn ResetCreditAction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedeemHold {
    pub code: RedemptionCode,
    pub reason: String,
}

impl ResetCreditOffer {
    pub(crate) fn new(
        capacity: Option<ProviderCapacity>,
        credits: super::ResetCredits,
        extra_credits: Option<super::ExtraCredits>,
        action: impl ResetCreditAction + 'static,
    ) -> Self {
        Self {
            capacity,
            credits,
            extra_credits,
            hold: None,
            action: Box::new(action),
        }
    }

    pub(crate) fn consume(self, request_id: &str) -> Result<ResetCreditResult, String> {
        self.action.consume(request_id)
    }
}

pub(crate) trait ResetCreditAction: Send {
    fn consume(self: Box<Self>, request_id: &str) -> Result<ResetCreditResult, String>;
}

pub(crate) struct ResetCreditResult {
    pub(crate) outcome: RedemptionCode,
    pub(crate) windows_reset: i64,
    pub(crate) refreshed: Option<(super::AccountUsageIdentity, super::AccountUsageSnapshot)>,
    pub(crate) refresh_error: Option<String>,
}

pub type ResetCreditRedeemer = fn(&BTreeMap<String, String>) -> Result<ResetCreditOffer, String>;

pub(crate) fn prepare_reset_credit_redemption(
    kind: &str,
    login_env: &std::collections::BTreeMap<String, String>,
) -> Result<ResetCreditOffer, String> {
    let Some(definition) = super::find_definition(kind) else {
        return Err(format!("{kind} does not support reset-credit redemption"));
    };
    let Some(redeem) = definition.reset_credit_redeemer() else {
        return Err(format!(
            "{} does not support reset-credit redemption",
            definition.spec().kind
        ));
    };
    redeem(login_env)
}
