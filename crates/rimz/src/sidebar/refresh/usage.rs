//! Uniform provider account-usage refresh.
//!
//! Sidebar producers claim due direct reads in `credits.json` before spawning a
//! helper. Provider calls run outside cache locks; a matching nonce alone may
//! publish the result, and only a saved claim, renewal, or completion lets the
//! work behind it go ahead. Realtime and direct readings share one snapshot
//! shape and one cache-publication path, with window precedence resolved
//! during per-frame fusion.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::RuntimePaths;
use crate::agents::account::{AccountUsageKey, read_accounts_cache};
use crate::agents::{
    AccountUsageIdentity, AccountUsageSnapshot, Entitlement, ProviderAccountScope, ProviderLogin,
    RoomLoginSet,
};
use crate::ids::{LoginKey, WorkspaceId};
use crate::store::snapshot::SidebarProviderPanel;
#[cfg(test)]
use crate::store::snapshot::SidebarSnapshot;

use super::accounts::{cached_account_usage_hint, map_by_kind, merge_usage_plan};
use super::credits::{
    CreditsWrite, account_usage_claim_matches, cancel_provider_account_usage_claim,
    claim_idle_account_usage, claim_provider_account_usage, complete_provider_account_usage,
    merge_provider_realtime_usage, read_credits_cache, renew_provider_account_usage_claim,
    write_credits_cache,
};
use super::rate_limits::{drop_account_rate_limits, merge_account_rate_limits};
use super::trace;
use super::trace::{TraceEvent, duration_ms};
use crate::utils::time::unix_now_ms;

/// Record subscription-access rejection for a login and clear direct-read
/// freshness so the next direct read runs once its per-account floor allows.
pub fn mark_entitlement_lapsed(runtime: &RuntimePaths, key: &LoginKey, at_ms: u64) {
    let _guard = match crate::disk::lock::WorkspaceLock::acquire(&runtime.shared_credits_lock()) {
        Ok(guard) => guard,
        Err(err) => {
            tracing::warn!(login = %key, error = %err, "entitlement marker could not lock credits cache");
            return;
        }
    };
    let path = runtime.shared_credits_path();
    let mut cache = read_credits_cache(&path);
    let entry = cache.entry_mut(&key.clone().into());
    if entry.entitlement == Entitlement::Ok {
        entry.entitlement = Entitlement::Lapsed { since_ms: at_ms };
    }
    entry.invalidate_oauth_read();
    cache.refreshed_at_ms = crate::utils::time::unix_now_ms();
    // Best-effort: the writer logs a failure, and the next rejection marks again.
    let _ = write_credits_cache(&path, &cache);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsageRefreshRequest {
    pub workspace_id: WorkspaceId,
    pub login: LoginKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    pub claim_id: Uuid,
}

/// Claim and spawn each metered credential's direct account-usage refresh, then
/// each idle account's.
pub(super) fn refresh_account_usage(
    providers: &[SidebarProviderPanel],
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) {
    refresh_account_usage_panels_with(providers, runtime, logins, spawn_usage_refresh);
}

#[cfg(test)]
fn refresh_account_usage_with(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
    spawn: impl FnMut(&RuntimePaths, &LoginKey, Uuid, Option<&str>) -> bool,
) {
    refresh_account_usage_panels_with(&snapshot.providers, runtime, logins, spawn);
}

fn refresh_account_usage_panels_with(
    providers: &[SidebarProviderPanel],
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
    mut spawn: impl FnMut(&RuntimePaths, &LoginKey, Uuid, Option<&str>) -> bool,
) {
    if crate::agents::credits::oauth_usage_offline() {
        return;
    }
    for panel in providers
        .iter()
        .flat_map(|panel| std::iter::once(panel).chain(&panel.alternates))
    {
        if !panel.metered && !panel.reads_unmetered_usage() {
            continue;
        }
        let started = Instant::now();
        let kind = panel.kind.as_str();
        let Some(login) = logins
            .in_use(kind)
            .into_iter()
            .find(|login| login.key() == panel.login_key())
        else {
            trace_claim(runtime, kind, "login_unresolved", started.elapsed());
            continue;
        };
        claim_and_spawn(
            runtime,
            &login.key(),
            started,
            panel.sub_provider.as_deref(),
            Some(&panel.account_scope),
            claim_provider_account_usage,
            &mut spawn,
        );
    }
    // An idle account has no panel: auto-redeem's expiry rescue is its one
    // reader, so it is claimed on the slow idle floor.
    for login in crate::harness::auto_redeem::idle_logins(logins) {
        claim_and_spawn(
            runtime,
            &login.key(),
            Instant::now(),
            None,
            None,
            claim_idle_account_usage,
            &mut spawn,
        );
    }
}

fn claim_and_spawn(
    runtime: &RuntimePaths,
    key: &LoginKey,
    started: Instant,
    sub_provider: Option<&str>,
    scope: Option<&ProviderAccountScope>,
    claim: fn(&RuntimePaths, &LoginKey, Option<AccountUsageIdentity>) -> CreditsWrite<Uuid>,
    spawn: &mut impl FnMut(&RuntimePaths, &LoginKey, Uuid, Option<&str>) -> bool,
) {
    let kind = key.kind.as_str();
    let Some(adapter) = crate::agents::find_definition(kind) else {
        trace_claim(runtime, kind, "adapter_missing", started.elapsed());
        return;
    };
    if !adapter.spec().capabilities.direct_account_usage {
        trace_claim(runtime, kind, "unsupported", started.elapsed());
        return;
    }
    let cached_hint = cached_account_usage_hint(runtime, key, sub_provider)
        .filter(|hint| scope.is_none_or(|scope| hint.scope == *scope))
        .or_else(|| {
            scope
                .filter(|scope| !scope.is_kind_wide())
                .map(|scope| AccountUsageIdentity {
                    scope: scope.clone(),
                    ..Default::default()
                })
        });
    let claim_id = match claim(runtime, key, cached_hint) {
        CreditsWrite::Saved(claim_id) => claim_id,
        CreditsWrite::Skipped => {
            trace_claim(runtime, kind, "not_due", started.elapsed());
            return;
        }
        CreditsWrite::Failed => {
            trace_claim(runtime, kind, "write_failed", started.elapsed());
            return;
        }
    };
    trace_claim(runtime, kind, "claimed", started.elapsed());
    let spawn_started = Instant::now();
    let spawned = spawn(runtime, key, claim_id, sub_provider);
    trace::record(runtime, || TraceEvent::HelperSpawn {
        kind,
        outcome: if spawned { "spawned" } else { "failed" },
        elapsed_ms: duration_ms(spawn_started.elapsed()),
    });
    if !spawned {
        cancel_provider_account_usage_claim(runtime, key, claim_id);
    }
}

fn trace_claim(runtime: &RuntimePaths, kind: &str, outcome: &str, elapsed: Duration) {
    let elapsed_ms = duration_ms(elapsed);
    trace::record(runtime, || TraceEvent::Claim {
        kind,
        outcome,
        elapsed_ms,
    });
}

/// Run one producer-created claim. The helper validates the nonce before any
/// provider call; late or superseded workers leave both caches untouched. A
/// login neither in use nor an idle account cancels its claim.
pub fn refresh_claimed_account_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    claim_id: Uuid,
    sub_provider: Option<&str>,
) -> bool {
    refresh_claimed_account_usage_with(
        runtime,
        key,
        claim_id,
        sub_provider,
        &crate::store::room_logins_in_use(runtime),
        |adapter, runtime, env| adapter.probe_realtime_account_usage(runtime, env),
        |adapter, env, provider| adapter.probe_account_usage_for(env, provider),
    )
}

fn refresh_claimed_account_usage_with(
    runtime: &RuntimePaths,
    key: &LoginKey,
    claim_id: Uuid,
    sub_provider: Option<&str>,
    set: &RoomLoginSet,
    probe_realtime: impl FnOnce(
        &crate::agents::AgentDefinition,
        &RuntimePaths,
        &std::collections::BTreeMap<String, String>,
    ) -> Option<(AccountUsageIdentity, AccountUsageSnapshot)>,
    probe: impl FnOnce(
        &crate::agents::AgentDefinition,
        &std::collections::BTreeMap<String, String>,
        Option<&str>,
    ) -> crate::agents::AccountUsageProbe,
) -> bool {
    let started = Instant::now();
    let kind = key.kind.as_str();
    let is_key = |login: &ProviderLogin| login.key() == *key;
    let in_use = set.in_use(kind).into_iter().find(is_key);
    let Some(login) = in_use.or_else(|| {
        crate::harness::auto_redeem::idle_logins(set)
            .into_iter()
            .find(is_key)
    }) else {
        cancel_provider_account_usage_claim(runtime, key, claim_id);
        trace_usage_helper(
            runtime,
            kind,
            "login_undeclared",
            0,
            0,
            0,
            started.elapsed(),
        );
        return false;
    };
    let login_env = set.env(&login);
    if crate::agents::credits::oauth_usage_offline() {
        cancel_provider_account_usage_claim(runtime, key, claim_id);
        trace_usage_helper(runtime, kind, "offline", 0, 0, 0, started.elapsed());
        return false;
    }
    if !account_usage_claim_matches(runtime, key, claim_id) {
        trace_usage_helper(runtime, kind, "superseded", 0, 0, 0, started.elapsed());
        return false;
    }
    let Some(adapter) = crate::agents::find_definition(kind) else {
        cancel_provider_account_usage_claim(runtime, key, claim_id);
        trace_usage_helper(runtime, kind, "adapter_missing", 0, 0, 0, started.elapsed());
        return false;
    };
    let realtime_started = Instant::now();
    let realtime_read_at_ms = unix_now_ms();
    // The realtime leg asks this room's app server, which speaks for the
    // room's own login; other accounts are read by the direct probe alone.
    let realtime = if set.default_key(kind).as_ref() == Some(key) {
        probe_realtime(adapter, runtime, &login_env)
    } else {
        None
    };
    let realtime_ms = duration_ms(realtime_started.elapsed());
    if !account_usage_claim_matches(runtime, key, claim_id) {
        trace_usage_helper(
            runtime,
            kind,
            "superseded",
            realtime_ms,
            0,
            0,
            started.elapsed(),
        );
        return false;
    }
    let mut wrote = false;
    let mut cache_publication_ms = 0;
    if let Some((identity, usage)) = realtime {
        let publication_started = Instant::now();
        wrote |= publish_account_usage_snapshot(
            runtime,
            key,
            Some((&login, &login_env)),
            identity,
            usage,
            realtime_read_at_ms,
        );
        cache_publication_ms += duration_ms(publication_started.elapsed());
    }
    if !renew_provider_account_usage_claim(runtime, key, claim_id) {
        trace_usage_helper(
            runtime,
            kind,
            "renewal_failed",
            realtime_ms,
            0,
            cache_publication_ms,
            started.elapsed(),
        );
        return wrote;
    }
    let direct_started = Instant::now();
    let direct_read_at_ms = unix_now_ms();
    let direct_probe = probe(adapter, &login_env, sub_provider);
    let direct_ms = duration_ms(direct_started.elapsed());
    let mut outcome = account_usage_outcome(&direct_probe);
    let publication_started = Instant::now();
    let completed = complete_direct_account_usage_with_login(
        runtime,
        key,
        Some((&login, &login_env)),
        claim_id,
        direct_probe,
        direct_read_at_ms,
    );
    cache_publication_ms += duration_ms(publication_started.elapsed());
    if completed == CreditsWrite::Failed {
        outcome = "write_failed";
    }
    wrote |= completed.is_saved();
    trace_usage_helper(
        runtime,
        kind,
        outcome,
        realtime_ms,
        direct_ms,
        cache_publication_ms,
        started.elapsed(),
    );
    wrote
}

fn account_usage_outcome(probe: &crate::agents::AccountUsageProbe) -> &'static str {
    match probe {
        crate::agents::AccountUsageProbe::Found { .. } => "success",
        crate::agents::AccountUsageProbe::NoCredentials(_) => "no_credentials",
        crate::agents::AccountUsageProbe::NotEntitled(_) => "not_entitled",
        crate::agents::AccountUsageProbe::Failed(_) => "failed",
        crate::agents::AccountUsageProbe::Unsupported => "unsupported",
    }
}

fn trace_usage_helper(
    runtime: &RuntimePaths,
    kind: &str,
    outcome: &str,
    realtime_ms: u64,
    direct_ms: u64,
    cache_publication_ms: u64,
    total: Duration,
) {
    let total_ms = duration_ms(total);
    trace::record(runtime, || TraceEvent::UsageHelper {
        kind,
        outcome,
        realtime_ms,
        direct_ms,
        cache_publication_ms,
        total_ms,
    });
}

/// Complete one synchronous provider refresh from realtime data and a
/// due direct probe. Codex uses this after its app-server read so publication,
/// fallback, and window precedence stay owned by the sidebar cache layer.
pub fn complete_realtime_account_usage(
    runtime: &RuntimePaths,
    login: &ProviderLogin,
    logins: &RoomLoginSet,
    realtime: (AccountUsageIdentity, AccountUsageSnapshot),
    read_at_ms: u64,
) -> bool {
    let login_env = logins.env(login);
    complete_realtime_account_usage_for(
        runtime,
        Some((login, &login_env)),
        &login.key(),
        realtime,
        read_at_ms,
        |runtime, _| merge_account_usage_if_due(runtime, login, logins),
    )
}

/// Refresh the account usage of `logins` for `rimz accounts`, forcing each read
/// when requested or otherwise following its durable cadence. A worker per kind
/// reads that kind's logins in list order, so a provider sees one read at a time
/// while kinds read in parallel. Cache publication remains nonce-guarded by the
/// normal claim path.
pub fn refresh_logins_usage(
    runtime: &RuntimePaths,
    logins: &[ProviderLogin],
    set: &RoomLoginSet,
    force: bool,
) {
    if crate::agents::credits::oauth_usage_offline() {
        return;
    }
    refresh_logins_usage_with(runtime, logins, |login| {
        refresh_provider_usage_with(runtime, login, force, |runtime, login| {
            merge_account_usage_if_due(runtime, login, set)
        })
    });
}

fn refresh_logins_usage_with(
    runtime: &RuntimePaths,
    logins: &[ProviderLogin],
    refresh: impl Fn(&ProviderLogin) -> bool + Sync,
) {
    let started = Instant::now();
    map_by_kind(usize::MAX, logins, |login| {
        let read_started = Instant::now();
        let landed = refresh(login);
        let elapsed_ms = duration_ms(read_started.elapsed());
        trace::record(runtime, || TraceEvent::UsageRead {
            kind: login.kind().as_str(),
            login: login.name().as_str(),
            elapsed_ms,
            landed,
        });
    });
    let total_ms = duration_ms(started.elapsed());
    trace::record(runtime, || TraceEvent::UsagePass {
        login_count: logins.len(),
        total_ms,
    });
}

fn refresh_provider_usage_with(
    runtime: &RuntimePaths,
    login: &ProviderLogin,
    force: bool,
    refresh: impl FnOnce(&RuntimePaths, &ProviderLogin) -> bool,
) -> bool {
    if force {
        let key = login.key();
        let scope = cached_account_usage_hint(runtime, &key, None)
            .map(|hint| hint.scope)
            .unwrap_or_default();
        super::credits::force_invalidate_oauth_read(runtime, &AccountUsageKey::new(key, scope));
    }
    refresh(runtime, login)
}

#[cfg(test)]
fn complete_realtime_account_usage_with(
    runtime: &RuntimePaths,
    key: &LoginKey,
    realtime: (AccountUsageIdentity, AccountUsageSnapshot),
    read_at_ms: u64,
    complete_direct: impl FnOnce(&RuntimePaths, &LoginKey) -> bool,
) -> bool {
    complete_realtime_account_usage_for(runtime, None, key, realtime, read_at_ms, complete_direct)
}

fn complete_realtime_account_usage_for(
    runtime: &RuntimePaths,
    resolved: Option<(&ProviderLogin, &BTreeMap<String, String>)>,
    key: &LoginKey,
    (identity, realtime): (AccountUsageIdentity, AccountUsageSnapshot),
    read_at_ms: u64,
    complete_direct: impl FnOnce(&RuntimePaths, &LoginKey) -> bool,
) -> bool {
    if crate::agents::credits::oauth_usage_offline() {
        return false;
    }
    let publish = realtime.plan.is_some()
        || realtime.extra_credits.is_some()
        || realtime.reset_credits.is_some()
        || realtime.balance.is_some();
    let run_direct = realtime.plan.is_none()
        || realtime.extra_credits.is_none()
        || realtime.rate_limits.is_none();
    let mut wrote = false;
    if publish {
        wrote |=
            publish_account_usage_snapshot(runtime, key, resolved, identity, realtime, read_at_ms);
    }
    if run_direct {
        wrote |= complete_direct(runtime, key);
    }
    wrote
}

/// Claim and execute a direct read in-process. Codex synchronous refresh paths
/// use this instead of maintaining a separate cadence.
fn merge_account_usage_if_due(
    runtime: &RuntimePaths,
    login: &ProviderLogin,
    logins: &RoomLoginSet,
) -> bool {
    let login_env = logins.env(login);
    let Some(adapter) = crate::agents::find_definition(login.kind().as_str()) else {
        return false;
    };
    if !adapter.spec().capabilities.direct_account_usage {
        return false;
    }
    let key = login.key();
    let cached_hint = cached_account_usage_hint(runtime, &key, None);
    if read_accounts_cache(&runtime.shared_accounts_path())
        .logins
        .get(&key)
        .and_then(|record| record.account.as_ref())
        .is_some_and(|account| account.is_undecided())
    {
        return false;
    }
    let CreditsWrite::Saved(claim_id) = claim_provider_account_usage(runtime, &key, cached_hint)
    else {
        return false;
    };
    let read_at_ms = unix_now_ms();
    complete_direct_account_usage_with_login(
        runtime,
        &key,
        Some((login, &login_env)),
        claim_id,
        adapter.probe_account_usage(&login_env),
        read_at_ms,
    )
    .is_saved()
}

/// Complete a claimed direct read, then publish its windows. Windows follow
/// only a saved completion, so they never describe a read `credits.json` lacks.
#[cfg(test)]
fn complete_direct_account_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    claim_id: Uuid,
    probe: crate::agents::AccountUsageProbe,
    read_at_ms: u64,
) -> CreditsWrite<()> {
    complete_direct_account_usage_with_login(runtime, key, None, claim_id, probe, read_at_ms)
}

/// Force-invalidate, claim, probe, and complete one login's direct account-usage read on the
/// calling thread at `now` without spawning helpers or writing the shared quota ledger.
#[cfg(test)]
pub(super) fn refresh_direct_account_usage_for_replay(
    runtime: &RuntimePaths,
    login: &ProviderLogin,
    set: &RoomLoginSet,
    sub_provider: Option<&str>,
    scope: &ProviderAccountScope,
    now: jiff::Timestamp,
) -> bool {
    let Some(adapter) = crate::agents::find_definition(login.kind().as_str()) else {
        return false;
    };
    if !adapter.spec().capabilities.direct_account_usage {
        return false;
    }
    let key = login.key();
    super::credits::force_invalidate_oauth_read(
        runtime,
        &AccountUsageKey::new(key.clone(), scope.clone()),
    );
    let cached_hint = cached_account_usage_hint(runtime, &key, sub_provider)
        .filter(|hint| hint.scope == *scope)
        .or_else(|| {
            (!scope.is_kind_wide()).then(|| AccountUsageIdentity {
                scope: scope.clone(),
                ..Default::default()
            })
        });
    let CreditsWrite::Saved(claim_id) = claim_provider_account_usage(runtime, &key, cached_hint)
    else {
        return false;
    };
    let _clock = crate::utils::time::pin_clock(now);
    let login_env = set.env(login);
    let read_at_ms = now.as_millisecond().max(0) as u64;
    let probe = adapter.probe_account_usage_for(&login_env, sub_provider);
    complete_direct_account_usage_with_login(runtime, &key, None, claim_id, probe, read_at_ms)
        .is_saved()
}

fn complete_direct_account_usage_with_login(
    runtime: &RuntimePaths,
    key: &LoginKey,
    resolved: Option<(&ProviderLogin, &BTreeMap<String, String>)>,
    claim_id: Uuid,
    probe: crate::agents::AccountUsageProbe,
    read_at_ms: u64,
) -> CreditsWrite<()> {
    let completion = match complete_provider_account_usage(runtime, key, claim_id, probe) {
        CreditsWrite::Saved(completion) => completion,
        CreditsWrite::Skipped => return CreditsWrite::Skipped,
        CreditsWrite::Failed => return CreditsWrite::Failed,
    };
    if let Some(plan) = completion
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.plan.as_deref())
    {
        merge_usage_plan(runtime, key, &completion.identity, plan, read_at_ms);
    }
    let windows = completion
        .snapshot
        .and_then(|snapshot| snapshot.rate_limits);
    if completion.account_changed {
        tracing::info!(
            target: crate::observability::BREADCRUMB_TARGET,
            kind = key.kind.as_str(),
            "provider account changed; dropping cached windows",
        );
        // A new reading replaces the entry under the merge's lock instead: its
        // identity filter keeps the old account's windows out of fusion, while
        // its reset check still compares against them.
        if windows.is_none() {
            drop_account_rate_limits(
                runtime,
                &AccountUsageKey::new(key.clone(), completion.identity.scope.clone()),
            );
        }
    }
    publish_account_usage_windows(runtime, key, resolved, completion.identity, windows);
    CreditsWrite::Saved(())
}

/// Publish one normalized realtime or redeem snapshot. Credits and optional
/// windows keep their owning locks and no provider call runs while either lock
/// is held. Realtime and redeem snapshots publish here, direct account-usage
/// reads join at `publish_account_usage_windows`, and live fusion writes
/// through `refresh_rate_limits`. When `resolved` carries the probed
/// `(ProviderLogin, env)`, accepted authoritative windows also append to the
/// shared quota ledger under that login's resolved credential identity without
/// rereading `LoginCatalog` or ambient process env. True when the credits merge
/// or the windows merge was saved; a busy credits lock or a failed write counts
/// as not saved. `read_at_ms` is when the read that produced the snapshot
/// started, the instant its plan is stamped with.
pub fn publish_account_usage_snapshot(
    runtime: &RuntimePaths,
    key: &LoginKey,
    resolved: Option<(&ProviderLogin, &BTreeMap<String, String>)>,
    identity: AccountUsageIdentity,
    mut snapshot: AccountUsageSnapshot,
    read_at_ms: u64,
) -> bool {
    let windows = snapshot.rate_limits.take();
    if let Some(plan) = snapshot.plan.as_deref() {
        merge_usage_plan(runtime, key, &identity, plan, read_at_ms);
    }
    let has_credits = snapshot.plan.is_some()
        || snapshot.extra_credits.is_some()
        || snapshot.reset_credits.is_some()
        || snapshot.balance.is_some();
    let credits_saved =
        has_credits && merge_provider_realtime_usage(runtime, key, identity.clone(), snapshot);
    let windows_saved = publish_account_usage_windows(runtime, key, resolved, identity, windows);
    credits_saved || windows_saved
}

fn publish_account_usage_windows(
    runtime: &RuntimePaths,
    key: &LoginKey,
    resolved: Option<(&ProviderLogin, &BTreeMap<String, String>)>,
    identity: AccountUsageIdentity,
    windows: Option<crate::agents::AgentRateLimits>,
) -> bool {
    let Some(windows) = windows else {
        return false;
    };
    let scope = identity.scope.clone();
    let Some(accepted) = merge_account_rate_limits(runtime, key, identity, windows) else {
        return false;
    };
    let Some((login, login_env)) = resolved else {
        tracing::warn!(
            login = %key,
            tags.operation = "quota_ledger.snapshot_identity",
            "quota ledger skipped snapshot: login could not be resolved",
        );
        return true;
    };
    let Some(quota_identity) = crate::agents::spending::quota::identity_for_login(
        login,
        &scope,
        login_env,
        &runtime.spending_history,
    ) else {
        tracing::warn!(
            login = %key,
            tags.operation = "quota_ledger.snapshot_identity",
            "quota ledger skipped snapshot: credential home could not be resolved",
        );
        return true;
    };
    let config = crate::config::MachineConfig::load_lenient();
    let (account_id, plan) = cached_quota_account_facts(runtime, key, &scope);
    let time_zone = config.time_zone();
    if let Err(err) = crate::agents::spending::quota::record_snapshot(
        &runtime.spending_history,
        crate::agents::spending::quota::SnapshotInput {
            identity: quota_identity,
            account_id,
            plan,
            windows: accepted.windows,
            overrides: &config.accounts.capacity,
            time_zone: &time_zone,
        },
    ) {
        tracing::warn!(
            login = %key,
            tags.operation = "quota_ledger.snapshot_write",
            error = &err as &dyn std::error::Error,
            "quota ledger snapshot write failed",
        );
    }
    true
}

fn cached_quota_account_facts(
    runtime: &RuntimePaths,
    key: &LoginKey,
    scope: &ProviderAccountScope,
) -> (Option<String>, Option<String>) {
    let accounts = super::accounts::read_provider_accounts(runtime);
    let Some(account) = accounts
        .logins
        .get(key)
        .and_then(|record| record.account.as_ref())
    else {
        return (None, None);
    };
    if scope.is_kind_wide() || account.scope == *scope {
        return (account.account_id.clone(), account.plan.clone());
    }
    account
        .credentials
        .values()
        .find(|credential| credential.scope == *scope)
        .map_or((None, None), |credential| {
            (credential.account_id.clone(), credential.plan.clone())
        })
}

fn spawn_usage_refresh(
    runtime: &RuntimePaths,
    key: &LoginKey,
    claim_id: Uuid,
    sub_provider: Option<&str>,
) -> bool {
    let request = AccountUsageRefreshRequest {
        workspace_id: runtime.workspace_id.clone(),
        login: key.clone(),
        sub_provider: sub_provider.map(ToOwned::to_owned),
        claim_id,
    };
    let argv = crate::child_process::agent_helper_argv("refresh-usage", &request);
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        workspace = %runtime.workspace_id,
        kind = key.kind.as_str(),
        "sidebar: spawning account usage refresh",
    );
    match crate::child_process::spawn_detached_reaped(
        crate::proc::rimz_exe(),
        |cmd| {
            crate::child_process::anchor_detached_command(cmd, runtime).args(&argv);
            Ok(())
        },
        "agents-refresh-usage",
    ) {
        Ok(_) => true,
        Err(err) => {
            tracing::debug!(
                workspace = %runtime.workspace_id,
                kind = key.kind.as_str(),
                tags.operation = "agents.usage_refresh.spawn",
                error = &err as &dyn std::error::Error,
                "sidebar: failed to spawn account usage refresh",
            );
            false
        }
    }
}

#[cfg(test)]
mod tests;
