use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::aggregate::{DaySpend, SpendTally, SpendWindow, Spending};
use super::cache::{keeps_newer_cache, replace_swept_cache};
use super::{SPENDING_TTL, ScopedSpending, SpendingWalkResult, local_day_index};
use crate::disk::atomic;

pub(crate) const PROVIDER_SPENDING_VERSION: u32 = 26;

pub(crate) const WORKSPACE_SPENDING_VERSION: u32 = 10;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProviderSpendingCache {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub refreshed_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_start_secs: Option<u64>,
    #[serde(default)]
    pub day_by_provider: BTreeMap<String, SpendWindow>,
    #[serde(default)]
    pub day_by_login: BTreeMap<crate::ids::LoginKey, SpendWindow>,
    #[serde(default)]
    pub day_cutoff_secs: u64,
    #[serde(default)]
    pub month_by_login: BTreeMap<crate::ids::LoginKey, SpendWindow>,
    #[serde(default)]
    pub month_cutoff_secs: u64,
    #[serde(default)]
    pub timezone: String,
    #[serde(default)]
    pub days: BTreeMap<i64, DaySpend>,
    #[serde(default)]
    pub chart: super::ChartSpend,
    #[serde(default)]
    pub models: BTreeMap<String, super::ModelTally>,
    #[serde(default)]
    pub roles: super::RoleTallies,
    #[serde(flatten)]
    pub spending: Spending,
}

impl ProviderSpendingCache {
    pub(crate) fn from_walk(result: &SpendingWalkResult, refreshed_at_ms: u64) -> Self {
        Self {
            version: PROVIDER_SPENDING_VERSION,
            refreshed_at_ms,
            session_start_secs: result.session_start_secs,
            day_by_provider: result.provider_day.clone(),
            day_by_login: result.login_day.clone(),
            day_cutoff_secs: result.day_cutoff_secs,
            month_by_login: result.login_month.clone(),
            month_cutoff_secs: result.month_cutoff_secs,
            days: result.days.clone(),
            chart: result.chart.clone(),
            timezone: result.timezone.clone(),
            models: result.models.clone(),
            roles: result.roles.clone(),
            spending: result.spending.clone(),
        }
    }

    pub fn is_current_version(&self) -> bool {
        self.version == PROVIDER_SPENDING_VERSION
    }

    pub fn is_from_today(&self, now_secs: u64) -> bool {
        Some(self.chart.today) == local_day_index(now_secs, Some(&self.timezone))
    }

    pub fn is_fresh(&self, now_ms: u64) -> bool {
        self.is_fresh_within(now_ms, SPENDING_TTL)
    }

    pub(crate) fn is_fresh_within(&self, now_ms: u64, max_age: Duration) -> bool {
        self.is_current_version()
            && now_ms.saturating_sub(self.refreshed_at_ms) <= max_age.as_millis() as u64
            && self.is_from_today(now_ms / 1000)
            && super::utc_month_start_secs(now_ms / 1000) == Some(self.month_cutoff_secs)
    }
}

pub fn write_provider_spending_cache(path: &Path, cache: &ProviderSpendingCache) -> bool {
    let cache = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        ..cache.clone()
    };
    keeps_newer_cache(
        path,
        cache.version,
        "skip provider spending cache downgrade",
    ) || replace_swept_cache(path, "provider spending cache write failed", || {
        atomic::write_temp_then_rename_cache(path, &cache)
    })
}

pub fn read_provider_spending_cache(path: &Path) -> ProviderSpendingCache {
    atomic::read_json_cache(path)
}

pub(crate) fn cached_provider_spending(path: &Path) -> Arc<ProviderSpendingCache> {
    thread_local! {
        static CACHE: crate::disk::parse_cache::KeyedParseCache<ProviderSpendingCache> =
            crate::disk::parse_cache::KeyedParseCache::default();
    }
    CACHE.with(|cache| cache.read_json(path).ok().flatten().unwrap_or_default())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSpendingCache {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub refreshed_at_ms: u64,
    #[serde(default)]
    pub scope_hash: String,
    #[serde(default)]
    pub tally: SpendTally,
    #[serde(default)]
    pub day: SpendWindow,
    #[serde(default)]
    pub day_cutoff_secs: u64,
    #[serde(default)]
    pub headline_cutoff_secs: u64,
    #[serde(default)]
    pub live_baselines: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headline_live_baselines: BTreeMap<String, f64>,
}

impl WorkspaceSpendingCache {
    pub(super) fn from_scoped(
        scope_hash: &str,
        refreshed_at_ms: u64,
        scoped: ScopedSpending,
    ) -> Self {
        Self {
            version: WORKSPACE_SPENDING_VERSION,
            refreshed_at_ms,
            scope_hash: scope_hash.to_owned(),
            tally: scoped.tally,
            headline_cutoff_secs: scoped.headline_cutoff_secs,
            day: scoped.day,
            day_cutoff_secs: scoped.day_cutoff_secs,
            live_baselines: scoped.live_baselines,
            headline_live_baselines: scoped.headline_live_baselines,
        }
    }

    pub fn is_current_version(&self) -> bool {
        self.version == WORKSPACE_SPENDING_VERSION
    }

    pub fn is_fresh(&self, now_ms: u64, scope_hash: &str) -> bool {
        self.is_current_version()
            && self.scope_hash == scope_hash
            && now_ms.saturating_sub(self.refreshed_at_ms) <= SPENDING_TTL.as_millis() as u64
    }
}

pub fn write_workspace_spending_cache(path: &Path, cache: &WorkspaceSpendingCache) -> bool {
    let cache = WorkspaceSpendingCache {
        version: WORKSPACE_SPENDING_VERSION,
        ..cache.clone()
    };
    keeps_newer_cache(
        path,
        cache.version,
        "skip workspace spending cache downgrade",
    ) || atomic::write_temp_then_rename_cache(path, &cache)
        .inspect_err(
            |error| warn!(path = %path.display(), %error, "workspace spending cache write failed"),
        )
        .is_ok()
}

pub fn read_workspace_spending_cache(path: &Path) -> WorkspaceSpendingCache {
    atomic::read_json_cache(path)
}

pub(super) fn cached_workspace_spending(path: &Path) -> Arc<WorkspaceSpendingCache> {
    thread_local! {
        static CACHE: crate::disk::parse_cache::KeyedParseCache<WorkspaceSpendingCache> =
            crate::disk::parse_cache::KeyedParseCache::default();
    }
    CACHE.with(|cache| cache.read_json(path).ok().flatten().unwrap_or_default())
}
