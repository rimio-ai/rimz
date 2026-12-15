//! Shared provider credits cache and pure nonce-gated usage completion.

use std::collections::BTreeMap;
use std::path::Path;

use uuid::Uuid;

use crate::RuntimePaths;
use crate::agents::RoomLoginSet;
use crate::agents::account::AccountUsageKey;
#[cfg(test)]
use crate::agents::credits::CREDITS_DISPLAY_MAX_AGE;
pub(super) use crate::agents::credits::{
    CreditsCache, DirectQueryClaim, ProviderCreditsEntry, entry_is_displayable, read_credits_cache,
};
use crate::agents::{
    AccountUsageIdentity, AccountUsageProbe, AccountUsageSnapshot, Entitlement, ExtraCredits,
    ProviderAccountScope, ResetCredits, WalletBalance,
};
use crate::config::AccountsConfig;
use crate::ids::LoginKey;
use crate::sidebar::timing::{
    ACCOUNT_USAGE_CLAIM_TTL, IDLE_OAUTH_USAGE_TTL, OAUTH_USAGE_FAILURE_MAX_TTL,
    OAUTH_USAGE_SETTLED_TTL, OAUTH_USAGE_TTL,
};
use crate::store::snapshot::{SidebarProviderPanel, SidebarSnapshot};
use crate::utils::time::unix_now_ms;

impl ProviderCreditsEntry {
    /// Clear freshness so the next direct read runs once any live claim
    /// finishes and the per-account floor allows it, retaining
    /// `direct_query_claim`, `oauth_floor_at_ms` (latched from
    /// `oauth_read_at_ms`), and `consecutive_failures`.
    pub(super) fn invalidate_oauth_read(&mut self) {
        self.oauth_floor_at_ms = self.oauth_floor_at_ms.max(self.oauth_read_at_ms);
        self.oauth_read_at_ms = 0;
        self.oauth_read_hint = None;
        self.auth_settled = false;
    }

    /// Clear freshness, claim, and floor for an explicit `rimz accounts --refresh`.
    pub(super) fn force_invalidate_oauth_read(&mut self) {
        self.invalidate_oauth_read();
        self.direct_query_claim = None;
        self.oauth_floor_at_ms = 0;
    }

    /// Complete one matching account-usage claim without I/O or clock reads.
    pub(super) fn complete_account_usage(
        self,
        nonce: Uuid,
        probe: AccountUsageProbe,
        now_ms: u64,
    ) -> Option<(Self, AccountUsageCompletion)> {
        let claim = self
            .direct_query_claim
            .as_ref()
            .filter(|claim| claim.nonce == nonce)?;
        let claim_identity = AccountUsageIdentity {
            scope: claim.requested_scope.clone(),
            account_key: claim.preflight_account_key.clone(),
            credentials_stamp: claim.credentials_stamp,
        };
        let not_entitled = matches!(&probe, AccountUsageProbe::NotEntitled(_));
        let no_credentials = matches!(&probe, AccountUsageProbe::NoCredentials(_));
        let NormalizedProbe {
            identity,
            snapshot,
            auth_settled,
            failed,
        } = normalize_probe(probe, claim_identity);
        let account_changed = account_identity_changed(&self, &identity, failed);
        let mut entitlement = if snapshot.is_some()
            || (account_changed && (self.account_key.is_some() || self.observed_at_ms != 0))
        {
            Entitlement::Ok
        } else {
            self.entitlement
        };
        if not_entitled && entitlement == Entitlement::Ok {
            entitlement = Entitlement::Lapsed { since_ms: now_ms };
        }
        let fields = account_usage_credit_fields(snapshot.as_ref());
        let consecutive_failures = if !failed {
            0
        } else if account_changed {
            1
        } else {
            self.consecutive_failures.saturating_add(1)
        };
        let mut next = Self {
            scope: identity.scope.clone(),
            entitlement,
            observed_at_ms: now_ms,
            oauth_read_at_ms: now_ms,
            oauth_floor_at_ms: now_ms,
            oauth_read_hint: claim.hint.clone(),
            auth_settled,
            consecutive_failures,
            credentials_stamp: identity.credentials_stamp,
            account_key: identity.account_key.clone(),
            ok: snapshot.is_some(),
            plan: fields.plan,
            extra_credits: fields.extra_credits,
            reset_credits: fields.reset_credits,
            balance: fields.balance,
            direct_query_claim: None,
        };
        if !account_changed {
            if snapshot.is_none() {
                next.observed_at_ms = self.observed_at_ms;
                next.ok = self.ok;
                next.plan = self.plan.clone();
                next.extra_credits = self.extra_credits.clone();
                next.reset_credits = self.reset_credits.clone();
                if !no_credentials {
                    next.balance = self.balance.clone();
                } else if self.balance.is_some()
                    && next.plan.is_none()
                    && next.extra_credits.is_none()
                    && next.reset_credits.is_none()
                {
                    next.ok = false;
                }
                if failed {
                    if next.scope == ProviderAccountScope::KindWide {
                        next.scope = self.scope.clone();
                    }
                    next.credentials_stamp = next.credentials_stamp.or(self.credentials_stamp);
                    next.account_key = next.account_key.or_else(|| self.account_key.clone());
                }
            } else {
                fill_missing_display_fields(&mut next, &self);
            }
        }
        Some((
            next,
            AccountUsageCompletion {
                identity,
                snapshot,
                account_changed,
            },
        ))
    }
}

struct NormalizedProbe {
    identity: AccountUsageIdentity,
    snapshot: Option<AccountUsageSnapshot>,
    auth_settled: bool,
    failed: bool,
}

fn normalize_probe(
    probe: AccountUsageProbe,
    claim_identity: AccountUsageIdentity,
) -> NormalizedProbe {
    let (mut identity, snapshot, auth_settled, failed) = match probe {
        AccountUsageProbe::Found { identity, snapshot } => (identity, Some(snapshot), false, false),
        AccountUsageProbe::NoCredentials(identity) => (identity, None, true, false),
        AccountUsageProbe::NotEntitled(identity) => (identity, None, true, false),
        AccountUsageProbe::Failed(identity) => (identity, None, false, true),
        AccountUsageProbe::Unsupported => (claim_identity.clone(), None, false, true),
    };
    // A delegated probe can fail before selecting its sub-provider. Preserve
    // the claimed identity so display carryover and panel scope filtering
    // still describe the account the probe was asked to read.
    if failed || auth_settled {
        if identity.scope == ProviderAccountScope::KindWide
            && claim_identity.scope != ProviderAccountScope::KindWide
        {
            identity.scope = claim_identity.scope;
        }
        identity.account_key = identity.account_key.or(claim_identity.account_key);
        identity.credentials_stamp = identity
            .credentials_stamp
            .or(claim_identity.credentials_stamp);
    }
    NormalizedProbe {
        identity,
        snapshot,
        auth_settled,
        failed,
    }
}

fn account_identity_changed(
    prior: &ProviderCreditsEntry,
    identity: &AccountUsageIdentity,
    failed: bool,
) -> bool {
    if failed {
        (identity.scope != ProviderAccountScope::KindWide && prior.scope != identity.scope)
            || identity
                .account_key
                .as_deref()
                .is_some_and(|current| prior.account_key.as_deref() != Some(current))
    } else {
        prior.scope != identity.scope
            || prior.account_key.as_deref() != identity.account_key.as_deref()
    }
}

fn fill_missing_display_fields(entry: &mut ProviderCreditsEntry, prior: &ProviderCreditsEntry) {
    entry.plan = entry.plan.take().or_else(|| prior.plan.clone());
    entry.extra_credits = entry
        .extra_credits
        .take()
        .or_else(|| prior.extra_credits.clone());
    entry.reset_credits = entry
        .reset_credits
        .take()
        .or_else(|| prior.reset_credits.clone());
    entry.balance = entry.balance.take().or_else(|| prior.balance.clone());
}

#[derive(Debug)]
pub(super) struct AccountUsageCompletion {
    pub identity: AccountUsageIdentity,
    pub snapshot: Option<AccountUsageSnapshot>,
    pub account_changed: bool,
}

#[cfg(test)]
thread_local! {
    static FAIL_CREDITS_WRITES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make this thread's credits writes fail, for a test that needs a readable
/// claim and a lost write.
#[cfg(test)]
pub(super) fn fail_credits_writes(fail: bool) {
    FAIL_CREDITS_WRITES.set(fail);
}

/// Publish `credits.json`. A failure is logged here and returned, and the
/// prior cache stays in place.
pub(super) fn write_credits_cache(
    path: &Path,
    cache: &CreditsCache,
) -> Result<(), crate::disk::atomic::AtomicErr> {
    #[cfg(test)]
    let written = if FAIL_CREDITS_WRITES.get() {
        Err(crate::disk::atomic::AtomicErr::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("test credits write failure"),
        })
    } else {
        crate::disk::atomic::write_temp_then_rename_cache(path, cache)
    };
    #[cfg(not(test))]
    let written = crate::disk::atomic::write_temp_then_rename_cache(path, cache);
    if let Err(err) = &written {
        tracing::warn!(
            path = %path.display(),
            tags.operation = "cache.credits_write",
            error = err as &dyn std::error::Error,
            "sidebar credits cache write failed",
        );
    }
    written
}

/// What one credits transaction did. Only `Saved` reached `credits.json`.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CreditsWrite<T> {
    /// The lock was busy or the edit declined, so nothing was written.
    Skipped,
    /// The edit was made but its write failed; the prior cache stands.
    Failed,
    Saved(T),
}

impl<T> CreditsWrite<T> {
    #[cfg(test)]
    pub(super) fn saved(self) -> Option<T> {
        match self {
            Self::Saved(value) => Some(value),
            Self::Skipped | Self::Failed => None,
        }
    }

    pub(super) fn is_saved(&self) -> bool {
        matches!(self, Self::Saved(_))
    }
}

/// Edits from this process's threads, held across one edit's read, change, and
/// write, which no provider call or lock wait enters.
static IN_PROCESS_CREDITS_EDITS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Edit `credits.json` under its lock. Edits within this process queue behind
/// one another, so parallel workers of one pass never skip each other's edit;
/// a lock another process holds skips the edit without waiting. `edit` declines
/// by returning `None`, and its value is returned only once the write is saved.
fn edit_credits_cache<T>(
    runtime: &RuntimePaths,
    edit: impl FnOnce(&mut CreditsCache) -> Option<T>,
) -> CreditsWrite<T> {
    let _queued = IN_PROCESS_CREDITS_EDITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = runtime.shared_credits_path();
    let Some(_guard) =
        crate::disk::lock::WorkspaceLock::try_acquire(&runtime.shared_credits_lock())
            .ok()
            .flatten()
    else {
        return CreditsWrite::Skipped;
    };
    let mut cache = read_credits_cache(&path);
    let Some(value) = edit(&mut cache) else {
        return CreditsWrite::Skipped;
    };
    match write_credits_cache(&path, &cache) {
        Ok(()) => CreditsWrite::Saved(value),
        Err(_) => CreditsWrite::Failed,
    }
}

/// Merge one realtime reading into `credits.json`, true once it is saved. A
/// busy lock skips the merge.
pub(super) fn merge_provider_realtime_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    identity: AccountUsageIdentity,
    snapshot: AccountUsageSnapshot,
) -> bool {
    let fields = account_usage_credit_fields(Some(&snapshot));
    let mut entry = ProviderCreditsEntry {
        scope: identity.scope,
        account_key: identity.account_key,
        credentials_stamp: identity.credentials_stamp,
        observed_at_ms: unix_now_ms(),
        ok: fields.plan.is_some()
            || fields.extra_credits.is_some()
            || fields.reset_credits.is_some()
            || fields.balance.is_some(),
        plan: fields.plan,
        extra_credits: fields.extra_credits,
        reset_credits: fields.reset_credits,
        balance: fields.balance,
        ..Default::default()
    };
    let key = AccountUsageKey::new(key.clone(), entry.scope.clone());
    edit_credits_cache(runtime, |cache| {
        if let Some(prior) = cache.get(&key).filter(|prior| prior.scope == entry.scope) {
            entry.direct_query_claim = prior.direct_query_claim.clone();
            let owner_switched = prior
                .account_key
                .as_deref()
                .zip(entry.account_key.as_deref())
                .is_some_and(|(a, b)| a != b);
            if !owner_switched {
                entry.oauth_floor_at_ms = prior.oauth_floor_at_ms.max(prior.oauth_read_at_ms);
                entry.consecutive_failures = prior.consecutive_failures;
            }
            if prior.account_key == entry.account_key {
                entry.entitlement = prior.entitlement;
                fill_missing_display_fields(&mut entry, prior);
                // The last direct read describes the credentials it saw; new ones
                // clear freshness so the next claim re-reads once the floor allows.
                if prior.credentials_stamp == entry.credentials_stamp {
                    entry.oauth_read_at_ms = prior.oauth_read_at_ms;
                    entry.oauth_read_hint = prior.oauth_read_hint.clone();
                    entry.auth_settled = prior.auth_settled;
                }
            }
        }
        cache.refreshed_at_ms = unix_now_ms();
        *cache.entry_mut(&key) = entry;
        Some(())
    })
    .is_saved()
}

/// Claim one due direct account-usage read under the shared credits lock. Only
/// a saved claim is granted: a busy lock or a read not yet due skips, and a
/// failed write fails.
pub(super) fn claim_provider_account_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    cached_hint: Option<AccountUsageIdentity>,
) -> CreditsWrite<Uuid> {
    claim_provider_account_usage_with_hint_at(
        runtime,
        key,
        cached_hint,
        unix_now_ms(),
        Uuid::now_v7(),
    )
}

#[derive(Clone, Copy)]
enum ClaimLane {
    InUse,
    Idle,
}

fn claim_provider_account_usage_with_hint_at(
    runtime: &RuntimePaths,
    key: &LoginKey,
    cached_hint: Option<AccountUsageIdentity>,
    now_ms: u64,
    nonce: Uuid,
) -> CreditsWrite<Uuid> {
    claim_provider_account_usage_locked(runtime, key, now_ms, nonce, ClaimLane::InUse, cached_hint)
}

/// Claim one due direct read of an idle account: the ordinary claim, held to
/// `IDLE_OAUTH_USAGE_TTL` since the last attempt of any room and any outcome.
pub(super) fn claim_idle_account_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    cached_hint: Option<AccountUsageIdentity>,
) -> CreditsWrite<Uuid> {
    claim_idle_account_usage_at(runtime, key, cached_hint, unix_now_ms(), Uuid::now_v7())
}

fn claim_idle_account_usage_at(
    runtime: &RuntimePaths,
    key: &LoginKey,
    cached_hint: Option<AccountUsageIdentity>,
    now_ms: u64,
    nonce: Uuid,
) -> CreditsWrite<Uuid> {
    claim_provider_account_usage_locked(runtime, key, now_ms, nonce, ClaimLane::Idle, cached_hint)
}

#[cfg(test)]
fn claim_provider_account_usage_at(
    runtime: &RuntimePaths,
    key: &LoginKey,
    identity: AccountUsageIdentity,
    now_ms: u64,
    nonce: Uuid,
) -> CreditsWrite<Uuid> {
    claim_provider_account_usage_with_hint_at(runtime, key, Some(identity), now_ms, nonce)
}

fn claim_provider_account_usage_locked(
    runtime: &RuntimePaths,
    key: &LoginKey,
    now_ms: u64,
    nonce: Uuid,
    lane: ClaimLane,
    cached_hint: Option<AccountUsageIdentity>,
) -> CreditsWrite<Uuid> {
    edit_credits_cache(runtime, |cache| {
        claim_due_account_usage(cache, key, now_ms, nonce, lane, cached_hint)
    })
}

fn claim_due_account_usage(
    cache: &mut CreditsCache,
    key: &LoginKey,
    now_ms: u64,
    nonce: Uuid,
    lane: ClaimLane,
    cached_hint: Option<AccountUsageIdentity>,
) -> Option<Uuid> {
    let mut usage_key = AccountUsageKey::new(
        key.clone(),
        cached_hint
            .as_ref()
            .map(|hint| hint.scope.clone())
            .unwrap_or_default(),
    );
    let entry = cache
        .get(&usage_key)
        .filter(|entry| {
            cached_hint
                .as_ref()
                .is_none_or(|hint| entry.scope == hint.scope)
        })
        .cloned()
        .unwrap_or_else(|| ProviderCreditsEntry {
            scope: usage_key.scope.clone(),
            ..Default::default()
        });
    let floor_at_ms = entry.oauth_floor_at_ms.max(entry.oauth_read_at_ms);
    let (floor, owner_switched) = match lane {
        ClaimLane::InUse => (
            OAUTH_USAGE_TTL,
            hint_proves_different_owner(&entry, cached_hint.as_ref()),
        ),
        ClaimLane::Idle => (IDLE_OAUTH_USAGE_TTL, false),
    };
    let inside_floor = floor_at_ms != 0
        && !owner_switched
        && now_ms.saturating_sub(floor_at_ms) < floor.as_millis() as u64;
    if entry.direct_query_claim.as_ref().is_some_and(|claim| {
        now_ms.saturating_sub(claim.claimed_at_ms) <= ACCOUNT_USAGE_CLAIM_TTL.as_millis() as u64
    }) || inside_floor
        || oauth_read_is_fresh(&entry, now_ms, cached_hint.as_ref())
    {
        return None;
    }
    let identity = cache_derived_claim_identity(&entry, cached_hint.clone());
    usage_key.scope = identity.scope.clone();
    let entry = cache.entry_mut(&usage_key);
    entry.direct_query_claim = Some(DirectQueryClaim {
        nonce,
        claimed_at_ms: now_ms,
        hint: cached_hint,
        requested_scope: identity.scope,
        credentials_stamp: identity.credentials_stamp,
        preflight_account_key: identity.account_key,
    });
    cache.refreshed_at_ms = now_ms;
    Some(nonce)
}

fn hint_proves_different_owner(
    entry: &ProviderCreditsEntry,
    cached_hint: Option<&AccountUsageIdentity>,
) -> bool {
    let Some(hint_owner) = cached_hint.and_then(|hint| hint.account_key.as_deref()) else {
        return false;
    };
    let recorded_hint_owner = entry
        .oauth_read_hint
        .as_ref()
        .and_then(|hint| hint.account_key.as_deref());
    let entry_owner = entry.account_key.as_deref();
    match (recorded_hint_owner, entry_owner) {
        (Some(recorded), Some(current)) => recorded != hint_owner && current != hint_owner,
        (Some(recorded), None) => recorded != hint_owner,
        (None, Some(current)) => current != hint_owner,
        (None, None) => false,
    }
}

fn cache_derived_claim_identity(
    entry: &ProviderCreditsEntry,
    cached_hint: Option<AccountUsageIdentity>,
) -> AccountUsageIdentity {
    let prior = AccountUsageIdentity {
        scope: entry.scope.clone(),
        account_key: entry.account_key.clone(),
        credentials_stamp: entry.credentials_stamp,
    };
    let Some(mut hint) = cached_hint else {
        return prior;
    };
    if hint.scope == entry.scope {
        if !hint_proves_different_owner(entry, Some(&hint)) {
            hint.account_key = prior.account_key.or(hint.account_key);
        }
        hint.credentials_stamp = hint.credentials_stamp.or(prior.credentials_stamp);
    }
    hint
}

pub(super) fn account_usage_claim_matches(
    runtime: &RuntimePaths,
    key: &LoginKey,
    nonce: Uuid,
) -> bool {
    claimed_usage_key(
        &read_credits_cache(&runtime.shared_credits_path()),
        key,
        nonce,
    )
    .is_some()
}

fn claimed_usage_key(
    cache: &CreditsCache,
    login: &LoginKey,
    nonce: Uuid,
) -> Option<AccountUsageKey> {
    let matches = |entry: &ProviderCreditsEntry| {
        entry
            .direct_query_claim
            .as_ref()
            .is_some_and(|claim| claim.nonce == nonce)
    };
    cache
        .scoped
        .iter()
        .find(|(key, entry)| key.login == *login && matches(entry))
        .map(|(key, _)| key.clone())
        .or_else(|| {
            cache
                .logins
                .get(login)
                .filter(|entry| matches(entry))
                .map(|entry| AccountUsageKey::new(login.clone(), entry.scope.clone()))
        })
}

/// Renew the matching live direct-query lease immediately before direct
/// provider work. A replaced claim, a contended credits lock, or a failed write
/// renews nothing, and the lease keeps its old expiry.
pub(super) fn renew_provider_account_usage_claim(
    runtime: &RuntimePaths,
    key: &LoginKey,
    nonce: Uuid,
) -> bool {
    renew_provider_account_usage_claim_at(runtime, key, nonce, unix_now_ms())
}

fn renew_provider_account_usage_claim_at(
    runtime: &RuntimePaths,
    key: &LoginKey,
    nonce: Uuid,
    now_ms: u64,
) -> bool {
    edit_credits_cache(runtime, |cache| {
        let key = claimed_usage_key(cache, key, nonce)?;
        let claim = cache
            .entry_mut(&key)
            .direct_query_claim
            .as_mut()
            .filter(|claim| claim.nonce == nonce)?;
        claim.claimed_at_ms = now_ms;
        cache.refreshed_at_ms = now_ms;
        Some(())
    })
    .is_saved()
}

/// Drop the matching claim, true once saved. An unsaved cancel leaves the
/// claim to expire on its lease.
pub(super) fn cancel_provider_account_usage_claim(
    runtime: &RuntimePaths,
    key: &LoginKey,
    nonce: Uuid,
) -> bool {
    edit_credits_cache(runtime, |cache| {
        let key = claimed_usage_key(cache, key, nonce)?;
        let entry = cache.entry_mut(&key);
        if entry.direct_query_claim.as_ref().map(|claim| claim.nonce) != Some(nonce) {
            return None;
        }
        entry.direct_query_claim = None;
        cache.refreshed_at_ms = unix_now_ms();
        Some(())
    })
    .is_saved()
}

/// Complete the matching claim with its probe. The completion is returned only
/// once saved; a failed write keeps the claim and the prior reading.
pub(super) fn complete_provider_account_usage(
    runtime: &RuntimePaths,
    key: &LoginKey,
    nonce: Uuid,
    probe: AccountUsageProbe,
) -> CreditsWrite<AccountUsageCompletion> {
    let now_ms = unix_now_ms();
    edit_credits_cache(runtime, |cache| {
        complete_claimed_account_usage(cache, key, nonce, probe, now_ms)
    })
}

fn complete_claimed_account_usage(
    cache: &mut CreditsCache,
    key: &LoginKey,
    nonce: Uuid,
    probe: AccountUsageProbe,
    now_ms: u64,
) -> Option<AccountUsageCompletion> {
    let key = claimed_usage_key(cache, key, nonce)?;
    let prior = cache.get(&key).cloned()?;
    let (mut entry, mut completion) =
        prior
            .clone()
            .complete_account_usage(nonce, probe.clone(), now_ms)?;
    cache.refreshed_at_ms = now_ms;
    let reading_key = AccountUsageKey::new(key.login.clone(), entry.scope.clone());
    if reading_key != key {
        // A scope switch during the read publishes under the returned identity, but
        // the claimed scope still needs its attempt floor while its hint lags.
        let mut reading_prior =
            cache
                .get(&reading_key)
                .cloned()
                .unwrap_or_else(|| ProviderCreditsEntry {
                    scope: reading_key.scope.clone(),
                    ..Default::default()
                });
        let reading_claim = reading_prior.direct_query_claim.take();
        reading_prior.direct_query_claim =
            prior
                .direct_query_claim
                .clone()
                .map(|claim| DirectQueryClaim {
                    requested_scope: reading_key.scope.clone(),
                    credentials_stamp: reading_prior.credentials_stamp,
                    preflight_account_key: reading_prior.account_key.clone(),
                    ..claim
                });
        (entry, completion) = reading_prior.complete_account_usage(nonce, probe, now_ms)?;
        entry.direct_query_claim = reading_claim;
        let mut attempted = prior;
        attempted.oauth_read_at_ms = entry.oauth_read_at_ms;
        attempted.oauth_floor_at_ms = entry.oauth_floor_at_ms;
        attempted.oauth_read_hint = entry.oauth_read_hint.clone();
        attempted.auth_settled = entry.auth_settled;
        attempted.consecutive_failures = entry.consecutive_failures;
        attempted.direct_query_claim = None;
        *cache.entry_mut(&key) = attempted;
    }
    *cache.entry_mut(&reading_key) = entry;
    Some(completion)
}

struct CreditFields {
    plan: Option<String>,
    extra_credits: Option<ExtraCredits>,
    reset_credits: Option<ResetCredits>,
    balance: Option<Vec<WalletBalance>>,
}

fn account_usage_credit_fields(snapshot: Option<&AccountUsageSnapshot>) -> CreditFields {
    CreditFields {
        plan: snapshot
            .and_then(|usage| usage.plan.as_deref())
            .and_then(crate::agents::non_empty_trimmed),
        extra_credits: snapshot.and_then(|usage| usage.extra_credits.clone()),
        reset_credits: snapshot.and_then(|usage| usage.reset_credits.clone()),
        balance: snapshot.and_then(|usage| usage.balance.clone()),
    }
}

/// Make the entry's next direct read due once its per-account floor allows it.
/// Best-effort: an unsaved write leaves the old read's cadence in place.
pub(super) fn invalidate_oauth_read(runtime: &RuntimePaths, key: &AccountUsageKey) {
    let _ = edit_credits_cache(runtime, |cache| {
        cache.get(key)?;
        cache.entry_mut(key).invalidate_oauth_read();
        cache.refreshed_at_ms = unix_now_ms();
        Some(())
    });
}

/// Clear the entry's cadence, claim, and per-account floor for an explicit
/// `rimz accounts --refresh`. Best-effort: an unsaved write leaves the old
/// read's cadence in place.
pub(super) fn force_invalidate_oauth_read(runtime: &RuntimePaths, key: &AccountUsageKey) {
    let _ = edit_credits_cache(runtime, |cache| {
        cache.get(key)?;
        cache.entry_mut(key).force_invalidate_oauth_read();
        cache.refreshed_at_ms = unix_now_ms();
        Some(())
    });
}

fn oauth_read_is_fresh(
    entry: &ProviderCreditsEntry,
    now_ms: u64,
    cached_hint: Option<&AccountUsageIdentity>,
) -> bool {
    if entry.oauth_read_at_ms == 0 {
        return false;
    }
    let hint_changed = match entry.oauth_read_hint.as_ref() {
        Some(hint) => cached_hint.is_none_or(|cached| {
            cached.scope != hint.scope
                || cached.credentials_stamp != hint.credentials_stamp
                || (cached.account_key != hint.account_key
                    && cached.account_key != entry.account_key)
        }),
        None => {
            let identity = cache_derived_claim_identity(entry, cached_hint.cloned());
            identity.scope != entry.scope
                || identity.account_key != entry.account_key
                || identity.credentials_stamp != entry.credentials_stamp
        }
    };
    if hint_changed {
        return false;
    }
    let ttl = if entry.auth_settled {
        OAUTH_USAGE_SETTLED_TTL
    } else if entry.consecutive_failures > 0 {
        OAUTH_USAGE_TTL
            .saturating_mul(entry.consecutive_failures)
            .min(OAUTH_USAGE_FAILURE_MAX_TTL)
    } else {
        OAUTH_USAGE_TTL
    };
    now_ms.saturating_sub(entry.oauth_read_at_ms) <= ttl.as_millis() as u64
}

/// The cached reset credits of each idle account, for auto-redeem's expiry
/// rescue. An idle account gets no panel, so its credits reach the harness
/// here, under the staleness line a panel's credits are held to.
pub(super) fn idle_reset_credits(
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) -> BTreeMap<LoginKey, ResetCredits> {
    let cache = read_credits_cache(&runtime.shared_credits_path());
    idle_reset_credits_with(&cache, logins, unix_now_ms())
}

fn idle_reset_credits_with(
    cache: &CreditsCache,
    logins: &RoomLoginSet,
    now_ms: u64,
) -> BTreeMap<LoginKey, ResetCredits> {
    crate::harness::auto_redeem::idle_logins(logins)
        .into_iter()
        .filter_map(|login| {
            let key = login.key();
            let entry = cache
                .get(&key.clone().into())
                .filter(|entry| entry.scope.is_kind_wide())?;
            let credits = entry.reset_credits.clone()?;
            entry_is_displayable(entry, now_ms).then_some((key, credits))
        })
        .collect()
}

pub(in crate::sidebar) fn apply_credits_cache(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    accounts: &AccountsConfig,
    logins: &RoomLoginSet,
) {
    apply_credits_cache_panels(&mut snapshot.providers, runtime, accounts, logins);
}

pub(in crate::sidebar) fn apply_credits_cache_at(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    accounts: &AccountsConfig,
    logins: &RoomLoginSet,
    now_ms: u64,
) {
    if snapshot.providers.is_empty() {
        return;
    }
    let cache = read_credits_cache(&runtime.shared_credits_path());
    apply_credits_cache_panels_with(&mut snapshot.providers, &cache, accounts, logins, now_ms);
}

pub(super) fn apply_credits_cache_panels(
    providers: &mut [SidebarProviderPanel],
    runtime: &RuntimePaths,
    accounts: &AccountsConfig,
    logins: &RoomLoginSet,
) {
    if providers.is_empty() {
        return;
    }
    let cache = read_credits_cache(&runtime.shared_credits_path());
    apply_credits_cache_panels_with(providers, &cache, accounts, logins, unix_now_ms());
}

#[cfg(test)]
fn apply_credits_cache_with(
    snapshot: &mut SidebarSnapshot,
    cache: &CreditsCache,
    accounts: &AccountsConfig,
    logins: &RoomLoginSet,
    now_ms: u64,
) {
    apply_credits_cache_panels_with(&mut snapshot.providers, cache, accounts, logins, now_ms);
}

fn apply_credits_cache_panels_with(
    providers: &mut [SidebarProviderPanel],
    cache: &CreditsCache,
    accounts: &AccountsConfig,
    logins: &RoomLoginSet,
    now_ms: u64,
) {
    let in_use = logins.keys_in_use();
    for panel in providers {
        panel.for_each_credential_mut(|panel| {
            let scoped_entry = in_use
                .contains(&panel.login_key())
                .then(|| panel.login_key())
                .and_then(|key| cache.get(&AccountUsageKey::new(key, panel.account_scope.clone())))
                .filter(|entry| entry.scope == panel.account_scope);
            let metered_entry = scoped_entry.filter(|_| panel.metered);
            panel.entitlement = metered_entry.map_or(Entitlement::Ok, |entry| entry.entitlement);
            if matches!(panel.entitlement, Entitlement::Lapsed { .. }) {
                panel.plan = None;
                panel.windows.clear();
                panel.extra_credits = None;
                panel.reset_credits = None;
                panel.balance = None;
                return;
            }
            let ceiling = accounts.usage_limit(&panel.kind);
            let displayable_entry =
                scoped_entry.filter(|entry| entry_is_displayable(entry, now_ms));
            if panel.metered {
                // The plan comes from the login's account record, which the
                // usage read writes; only credits age out here.
                panel.extra_credits = displayable_entry
                    .and_then(|entry| entry.extra_credits.clone())
                    .map(|credits| credits.with_limit_if_missing(ceiling))
                    .or_else(|| ceiling.map(|limit| ExtraCredits::known(None, None, Some(limit))));
                panel.reset_credits =
                    displayable_entry.and_then(|entry| entry.reset_credits.clone());
                panel.balance = displayable_entry.and_then(|entry| entry.balance.clone());
                return;
            }

            let used = panel.spending.as_ref().map(|spending| spending.month.usd);
            panel.extra_credits = panel
                .is_api_key()
                .then(|| ExtraCredits::known(used, None, ceiling));
            panel.reset_credits = None;
            panel.balance = panel
                .reads_unmetered_usage()
                .then(|| displayable_entry.and_then(|entry| entry.balance.clone()))
                .flatten();
        });
    }
}

#[cfg(test)]
mod tests;
