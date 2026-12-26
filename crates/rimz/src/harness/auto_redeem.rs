//! Producer-side reset-credit policy and its detached helper action, for every
//! provider `supports_kind` admits.
//!
//! The room host evaluates the shared spend ladder and spawns a hidden CLI
//! helper when a reset is next, or a credit needs expiry rescue. The verdict
//! branches on what a redemption does to the window's reset (the credit's
//! `RedeemEffect`), never on the provider. The helper serializes provider-account
//! attempts, refreshes capacity and credits, re-evaluates the ladder, and
//! performs the provider-specific consume request. A provider that claims its
//! selected grant (Claude) is judged on that grant alone, on every path:
//! `claimed_verdict` is the one decision the producer, the helper, the ladder,
//! and the marker share.
//! An idle account, one the machine declares and no agent of this room runs
//! on, gets the expiry rescue alone: the producer reads its cached credits
//! from its caller, the helper resolves its login from the machine catalog,
//! and the helper skips a window its fresh read shows unused.
//! The sidebar's reset-credit marker reads the same ladder for every login with
//! banked credits: RimZ's forecast where it redeems, and the user's own advice
//! everywhere else, lit only from cached facts the provider would accept.
//! Elected-producer and one-shot heavy refreshes may both advance the shared
//! burn-rate cache; atomic replacement plus observation stamps make duplicate
//! folds idempotent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::RuntimePaths;
use crate::agents::account::{
    ProviderCapacity, RedeemHold, RedemptionCode, ResetCreditOffer, ResetCreditResult, WindowSpan,
    prepare_reset_credit_redemption,
};
use crate::agents::{
    AccountUsageIdentity, AccountUsageSnapshot, ProviderLogin, RateLimitWindow, RedeemEffect,
    ResetCredits, ResetGrant, RoomLoginSet,
};
use crate::config::{AutoRedeemConfig, RedeemLevel, SpendOrder};
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::harness::assist_log::AssistWindowReset;
use crate::harness::auto_continue::limit_marker_active;
use crate::harness::spend_ladder::SpendFacts;
use crate::ids::{AgentKind, LoginKey, WorkspaceId};
use crate::store::snapshot::{RedeemForecast, SidebarProviderPanel, SidebarSnapshot};

const CODEX_KIND: &str = "codex";
const EXPIRY_RESCUE_LEAD: Duration = Duration::from_secs(30 * 60);
/// How long before a credit expires the marker tells the user to redeem it,
/// long enough for a person to act.
const MANUAL_EXPIRY_LEAD: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest window's share left below which the marker says redeem soon.
const SOON_LEFT_PCT: u8 = 10;
const MIN_HOLD: Duration = Duration::from_secs(24 * 60 * 60);
const ATTEMPT_COOLDOWN: Duration = Duration::from_secs(10 * 60);
const POST_SUCCESS_COOLDOWN: Duration = Duration::from_secs(30 * 60);
/// How long a helper may hold a reservation before the ladder stops reading it
/// as a redeem in flight.
const RESERVATION_GRACE: Duration = Duration::from_secs(2 * 60);
const RATE_HALF_LIFE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const RATE_FLOOR: f64 = 0.5;
const T_MIN: Duration = Duration::from_secs(6 * 60 * 60);
const SECONDS_PER_DAY: f64 = 24.0 * 60.0 * 60.0;

/// The rule a redemption fired under, persisted in assist records and stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedeemReason {
    /// A credit deliberately spent by the user.
    Manual,
    /// A credit within 30 minutes of expiry, with or without the opt-in. The
    /// one rule an idle account is evaluated for, and the helper drops it
    /// there when its fresh read shows the window unused.
    ExpiryRescue,
    /// A spent window resets at least `min_gain` away.
    BlockedGain,
    /// A credit that keeps the window's schedule would die within a day of the
    /// spent window's reset. Never fired for a credit that restarts the window.
    DoomedCredit,
    /// The paced chain deadline passed on a spent window.
    ScheduledRedeem,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRedeemRequest {
    pub workspace_id: WorkspaceId,
    pub login: LoginKey,
    pub reason: RedeemReason,
    pub request_id: uuid::Uuid,
}

/// Whether setup's away question has anything to act on here: the Codex CLI,
/// the one provider whose credits that question paces, is installed on this
/// machine.
pub fn provider_located() -> bool {
    crate::agents::spec_by_kind(CODEX_KIND)
        .is_some_and(|spec| crate::agents::locate_binary(spec).is_some())
}

/// A provider the automatic path redeems for.
struct Redeemer {
    kind: &'static str,
    /// Its credits restart the window, the only kind pacing can space out.
    paces: bool,
    /// A redemption claims the one grant the provider selects, not any credit.
    claims_selected_grant: bool,
}

/// The one list of providers automatic redemption serves, read by every redeem
/// path and by config judgment.
const REDEEMERS: [Redeemer; 2] = [
    Redeemer {
        kind: CODEX_KIND,
        paces: true,
        claims_selected_grant: false,
    },
    Redeemer {
        kind: "claude",
        paces: false,
        claims_selected_grant: true,
    },
];

fn redeemer(kind: &AgentKind) -> Option<&'static Redeemer> {
    REDEEMERS
        .iter()
        .find(|redeemer| redeemer.kind == kind.as_str())
}

/// Whether this provider is served by the automatic redemption path.
pub fn supports_kind(kind: &AgentKind) -> bool {
    redeemer(kind).is_some()
}

/// Whether `paced` means more than `gain` for this provider: its credits
/// restart the window.
fn can_pace(kind: &AgentKind) -> bool {
    redeemer(kind).is_some_and(|redeemer| redeemer.paces)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedeemPolicy {
    pub level: RedeemLevel,
    pub min_gain: Duration,
    pub spend_order: SpendOrder,
}

pub fn redeem_policy(config: &AutoRedeemConfig, kind: &AgentKind) -> RedeemPolicy {
    let provider = config
        .providers
        .get(kind.as_str())
        .filter(|_| supports_kind(kind));
    let level = provider
        .and_then(|provider| provider.level)
        .unwrap_or(config.level);
    RedeemPolicy {
        level: if level == RedeemLevel::Paced && !can_pace(kind) {
            RedeemLevel::Gain
        } else {
            level
        },
        min_gain: config.min_gain_for(provider),
        spend_order: provider
            .and_then(|provider| provider.spend_order)
            .unwrap_or(config.spend_order),
    }
}

pub(crate) fn provider_warnings(config: &AutoRedeemConfig) -> Vec<(String, String)> {
    config
        .providers
        .iter()
        .filter_map(|(kind, provider)| {
            let agent = AgentKind::new_unchecked(kind.as_str());
            if !supports_kind(&agent) {
                return Some((
                    format!("harness.auto_redeem.{kind}"),
                    format!(
                        "`[harness.auto_redeem.{kind}]` is ignored: {kind} has no automatic \
                         reset-credit redemption; remove the table"
                    ),
                ));
            }
            (provider.level == Some(RedeemLevel::Paced) && !can_pace(&agent)).then(|| {
                (
                    format!("harness.auto_redeem.{kind}.level"),
                    format!(
                        "`harness.auto_redeem.{kind}.level = \"paced\"` runs as `gain`: \
                             a {kind} reset credit keeps the window's schedule, so there is \
                             nothing to pace"
                    ),
                )
            })
        })
        .collect()
}

/// Whether a redemption claims the provider's selected grant. A provider
/// automatic redemption does not serve is read as one, so its cached grants
/// must show what a redemption would claim.
fn claims_selected_grant(kind: &AgentKind) -> bool {
    redeemer(kind).is_none_or(|redeemer| redeemer.claims_selected_grant)
}

impl RedeemReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::ExpiryRescue => "expiry_rescue",
            Self::BlockedGain => "blocked_gain",
            Self::DoomedCredit => "doomed_credit",
            Self::ScheduledRedeem => "scheduled_redeem",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct RateStamp {
    window_resets_at: Timestamp,
    last_used_pct: u8,
    last_observed_at: Timestamp,
    rate_pct_per_day: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RedeemStamp {
    attempted_at: Timestamp,
    request_id: String,
    reason: RedeemReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AutoRedeemErr {
    #[error("auto-redeem does not serve the `{0}` provider")]
    UnsupportedKind(String),
    #[error(
        "another redemption or auto-redeem attempt landed during the preview, or auto-redeem has a pending attempt; rerun `rimz accounts redeem`"
    )]
    RacingAttempt,
    #[error("locking the shared auto-redeem attempt: {0}")]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("writing the shared auto-redeem stamp: {0}")]
    Stamp(#[from] crate::disk::atomic::AtomicErr),
    #[error("reset-credit request failed: {0}")]
    Provider(String),
    #[error("reset-credit redemption held: {}", .0.reason)]
    Held(RedeemHold),
    #[error("{error}")]
    Attempted {
        report: Box<RedeemReport>,
        error: String,
    },
}

impl AutoRedeemErr {
    pub fn attempted_report(&self) -> Option<&RedeemReport> {
        match self {
            Self::Attempted { report, .. } => Some(report),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RedeemReport {
    /// Attempt instant taken before the consume call (the redeem stamp's time).
    pub attempted_at: Timestamp,
    pub reason: RedeemReason,
    pub credits: u32,
    pub soonest_expiry: Option<Timestamp>,
    pub natural_reset: Option<Timestamp>,
    pub outcome: Option<RedemptionCode>,
    pub windows_reset: bool,
    pub window_resets: Vec<AssistWindowReset>,
    /// Unscoped windows of the offer read before consume, unprojected.
    pub before: Option<Vec<RateLimitWindow>>,
}

/// A redemption result; the caller publishes `usage` before appending the report.
pub struct Redeemed {
    pub report: RedeemReport,
    pub usage: Option<(AccountUsageIdentity, AccountUsageSnapshot)>,
    /// A post-reset refresh failure: manual callers warn; auto-redeem returns an attempted error.
    pub refresh_error: Option<String>,
}

/// A manual redemption read from the provider, armed to consume.
pub struct ManualRedeem {
    pub credits: ResetCredits,
    /// The unscoped 5h and 7d windows projected to the read time.
    pub windows: Vec<RateLimitWindow>,
    pub natural_reset: Option<Timestamp>,
    pub forecast: Option<RedeemForecast>,
    pub min_gain: Duration,
    offer: ResetCreditOffer,
    stamp_at_read: Option<RedeemStamp>,
}

/// Read one manual preview without reserving or locking the account.
pub fn prepare_manual_redeem(
    runtime: &RuntimePaths,
    key: &LoginKey,
    login_env: &BTreeMap<String, String>,
    config: &AutoRedeemConfig,
) -> Result<ManualRedeem, AutoRedeemErr> {
    let stamp_at_read = read_stamp(&runtime.shared_auto_redeem_path(key));
    let read_at = Timestamp::now();
    let offer = prepare_reset_credit_redemption(key.kind.as_str(), login_env)
        .map_err(AutoRedeemErr::Provider)?;
    let capacity = offer.capacity.as_ref();
    let credits = offer.credits.clone();
    let min_gain = redeem_policy(config, &key.kind).min_gain;
    let rate = cached_rate(read_rate_stamp(&runtime.shared_auto_redeem_rate_path(key)).as_ref());
    let mut facts = SpendFacts::from_offer(key, &offer, rate);
    facts.last_attempt = stamp_at_read.clone();
    let windows = [WindowSpan::FiveHour, WindowSpan::SevenDay]
        .into_iter()
        .filter_map(|span| capacity?.window_of_span(span, read_at))
        .collect();
    Ok(ManualRedeem {
        natural_reset: capacity.and_then(|capacity| capacity.latest_spent_window_reset(read_at)),
        forecast: supports_kind(&key.kind)
            .then(|| redeem_forecast(&facts, config, read_at))
            .flatten(),
        credits,
        windows,
        min_gain,
        offer,
        stamp_at_read,
    })
}

impl ManualRedeem {
    pub fn hold(&self) -> Option<&RedeemHold> {
        self.offer.hold.as_ref()
    }

    /// Lock, apply the stamp race rule, reserve, consume one credit, stamp the outcome.
    pub fn consume(
        self,
        runtime: &RuntimePaths,
        key: &LoginKey,
        request_id: uuid::Uuid,
    ) -> Result<Redeemed, AutoRedeemErr> {
        if let Some(hold) = self.hold() {
            return Err(AutoRedeemErr::Held(hold.clone()));
        }
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&redeem_lock_path(runtime, key))?;
        let now = Timestamp::now();
        let before = self
            .offer
            .capacity
            .as_ref()
            .map(ProviderCapacity::unscoped_windows);
        let report = redemption_report(
            now,
            RedeemReason::Manual,
            &key.kind,
            &self.credits,
            self.natural_reset,
            before,
        );
        let request_id = request_id.to_string();
        consume_manual_redemption(
            runtime,
            key,
            report,
            self.stamp_at_read.as_ref(),
            now,
            &request_id,
            || self.offer.consume(&request_id),
        )
    }
}

fn consume_manual_redemption(
    runtime: &RuntimePaths,
    key: &LoginKey,
    report: RedeemReport,
    stamp_at_read: Option<&RedeemStamp>,
    now: Timestamp,
    request_id: &str,
    consume: impl FnOnce() -> Result<ResetCreditResult, String>,
) -> Result<Redeemed, AutoRedeemErr> {
    let stamp_path = runtime.shared_auto_redeem_path(key);
    let stamp = read_stamp(&stamp_path);
    let live_reservation = stamp.as_ref().is_some_and(|stamp| {
        stamp.outcome.is_none()
            && now.as_second() - stamp.attempted_at.as_second() < duration_seconds(ATTEMPT_COOLDOWN)
    });
    if stamp.as_ref() != stamp_at_read || live_reservation {
        return Err(AutoRedeemErr::RacingAttempt);
    }
    finish_redemption(
        key,
        &stamp_path,
        RedeemStamp {
            attempted_at: now,
            request_id: request_id.to_owned(),
            reason: RedeemReason::Manual,
            outcome: None,
        },
        report,
        RedeemReason::Manual,
        consume,
    )
}

/// Decide whether current provider-neutral capacity and reset credits warrant
/// one consume attempt. Expiry rescue, within `expiry_lead` of the soonest
/// expiry, holds at every level; every other reason needs `gain` or above and
/// a spent window with a future reset. What follows depends on what a
/// redemption does to the window's reset, and only `paced` schedules.
fn redeem_verdict(
    capacity: Option<&ProviderCapacity>,
    credits: &ResetCredits,
    rate_pct_per_day: Option<f64>,
    min_gain: Duration,
    level: RedeemLevel,
    expiry_lead: Duration,
    now: Timestamp,
) -> Option<RedeemReason> {
    if credits.count == 0 {
        return None;
    }

    if credits.soonest_expiry.is_some_and(|expiry| {
        expiry > now && expiry.as_second() - now.as_second() <= duration_seconds(expiry_lead)
    }) {
        return Some(RedeemReason::ExpiryRescue);
    }
    if level == RedeemLevel::Rescue {
        return None;
    }
    let natural_reset = capacity?.latest_spent_window_reset(now)?;
    let blocked_gain = natural_reset.as_second() - now.as_second() >= duration_seconds(min_gain);

    match credits.effect {
        RedeemEffect::RestartsWindow if blocked_gain => Some(RedeemReason::BlockedGain),
        RedeemEffect::RestartsWindow if level == RedeemLevel::Paced => {
            scheduled_redeem(capacity, credits, rate_pct_per_day, min_gain, now)
        }
        RedeemEffect::RestartsWindow => None,
        RedeemEffect::KeepsSchedule
            if credits.soonest_expiry.is_some_and(|expiry| {
                expiry.as_second() - natural_reset.as_second() < duration_seconds(MIN_HOLD)
            }) =>
        {
            Some(RedeemReason::DoomedCredit)
        }
        RedeemEffect::KeepsSchedule => blocked_gain.then_some(RedeemReason::BlockedGain),
    }
}

/// The verdict on the credit a redemption claims, the one decision the
/// producer, the helper, the ladder, and the marker share. A provider that
/// claims its selected grant is judged on that grant alone: its own expiry
/// rescues and dooms, and the verdict holds only where the provider would
/// accept the grant, against the spent window a limit reason is about, or for
/// a rescue against any window it clears.
pub(super) fn claimed_verdict(
    facts: &SpendFacts,
    min_gain: Duration,
    level: RedeemLevel,
    expiry_lead: Duration,
    now: Timestamp,
) -> Option<RedeemReason> {
    let verdict = |facts: &SpendFacts| {
        redeem_verdict(
            facts.capacity.as_ref(),
            facts.reset_credits.as_ref()?,
            facts.rate_pct_per_day,
            min_gain,
            level,
            expiry_lead,
            now,
        )
    };
    if !claims_selected_grant(&facts.kind) {
        return verdict(facts);
    }
    let reason = verdict(&claimed_facts(facts)?)?;
    let dry = facts
        .capacity
        .as_ref()
        .and_then(|capacity| capacity.latest_spent_window(now));
    let accepted = if reason == RedeemReason::ExpiryRescue {
        rescue_accepted(facts, dry.is_some(), now)
    } else {
        provider_accepts(facts, dry.as_ref(), true, now)
    };
    accepted.then_some(reason)
}

/// The automatic path's verdict at the login's own policy. A selected grant
/// that does not clear the seven-day window (a Fable grant) is spent by the
/// expiry rescue alone, at every level and every `min_gain`.
pub(super) fn automatic_verdict(
    facts: &SpendFacts,
    config: &AutoRedeemConfig,
    now: Timestamp,
) -> Option<RedeemReason> {
    let policy = redeem_policy(config, &facts.kind);
    let rescue_only = claims_selected_grant(&facts.kind)
        && !facts
            .reset_credits
            .as_ref()
            .and_then(ResetCredits::selected_grant)
            .is_some_and(|grant| grant.clears_window(WindowSpan::SevenDay.minutes()));
    let level = if rescue_only {
        RedeemLevel::Rescue
    } else {
        policy.level
    };
    claimed_verdict(facts, policy.min_gain, level, EXPIRY_RESCUE_LEAD, now)
}

/// Whether a redemption now refills every spent window: always for a pooled
/// credit, and for a selected grant only when it is claimable and clears each
/// one. Only then does the ladder step to a reset.
pub(super) fn reset_refills_spent_windows(facts: &SpendFacts, now: Timestamp) -> bool {
    if !claims_selected_grant(&facts.kind) {
        return true;
    }
    let Some(capacity) = facts.capacity.as_ref() else {
        return false;
    };
    claimable_grant(facts, true, now).is_some()
        && capacity
            .projected_windows(now)
            .filter(|window| window.scope.is_none() && window.is_spent())
            .all(|window| provider_accepts(facts, Some(&window), true, now))
}

/// The verdict for an idle account, one no agent of this room runs on: the
/// expiry rescue alone.
fn idle_rescue(facts: &SpendFacts, now: Timestamp) -> Option<RedeemReason> {
    claimed_verdict(
        facts,
        Duration::ZERO,
        RedeemLevel::Rescue,
        EXPIRY_RESCUE_LEAD,
        now,
    )
}

/// The helper's verdict on its fresh provider read. An idle account is judged
/// as one whatever evidence the request carried, and is not rescued when its
/// window is known to be unused, where a redemption would only start a clock
/// nobody is spending. Only this fresh read may skip: the producer's cached
/// windows can predate usage from another machine. Unknown capacity is not
/// evidence, so the rescue fires.
fn fresh_verdict(
    idle: bool,
    facts: &SpendFacts,
    config: &AutoRedeemConfig,
    now: Timestamp,
) -> Option<RedeemReason> {
    if idle {
        if facts
            .capacity
            .as_ref()
            .is_some_and(|capacity| capacity.known_unused(now))
        {
            return None;
        }
        return idle_rescue(facts, now);
    }
    facts.redemption(config, now)
}

/// The paced chain for a credit whose redemption restarts the window: spend
/// the next credit once its deadline has passed, unless the free reset is near
/// and the credit comfortably outlives it.
fn scheduled_redeem(
    capacity: Option<&ProviderCapacity>,
    credits: &ResetCredits,
    rate_pct_per_day: Option<f64>,
    min_gain: Duration,
    now: Timestamp,
) -> Option<RedeemReason> {
    let expiry_count = usize::try_from(credits.count).unwrap_or(usize::MAX);
    let expiries = credits
        .expiries
        .iter()
        .copied()
        .filter(|expiry| *expiry > now)
        .take(expiry_count)
        .collect::<Vec<_>>();
    let first_expiry = *expiries.first()?;
    if now < paced_chain_deadline(capacity, &expiries, rate_pct_per_day, now)? {
        return None;
    }
    if free_reset_defers(capacity, first_expiry, min_gain, now) {
        return None;
    }
    Some(RedeemReason::ScheduledRedeem)
}

/// Forecast the shared ladder on a dry longest-duration window. Without known
/// timing, auto mode remains armed unless paid credit demonstrably comes first.
/// A provider that claims its selected grant holds while no grant is claimable
/// at the limit, or while the grant would leave a spent window spent.
fn redeem_forecast(
    facts: &SpendFacts,
    config: &AutoRedeemConfig,
    now: Timestamp,
) -> Option<RedeemForecast> {
    if facts.reset_credits.as_ref()?.count == 0 {
        return None;
    }
    if redeem_policy(config, &facts.kind).level == RedeemLevel::Rescue {
        return Some(RedeemForecast::Manual);
    }
    if claims_selected_grant(&facts.kind) && claimable_grant(facts, true, now).is_none() {
        return Some(RedeemForecast::Holding);
    }
    let Some((capacity, longest)) = facts
        .capacity
        .as_ref()
        .and_then(|capacity| Some((capacity, capacity.longest_window_observation(now)?)))
    else {
        return Some(RedeemForecast::Armed);
    };
    let dry = with_longest_spent(facts, capacity, &longest, now);
    let refills = reset_refills_spent_windows(&dry, now);
    Some(if refills && dry.redemption(config, now).is_some() {
        RedeemForecast::Armed
    } else if !refills
        || dry.step(config, None, now) == crate::harness::spend_ladder::SpendStep::PaidCredit
        || longest.resets_at.is_some()
    {
        RedeemForecast::Holding
    } else {
        RedeemForecast::Armed
    })
}

/// `facts` with the longest unscoped window, `longest`, read as spent now.
fn with_longest_spent(
    facts: &SpendFacts,
    capacity: &ProviderCapacity,
    longest: &RateLimitWindow,
    now: Timestamp,
) -> SpendFacts {
    let mut dry = facts.clone();
    if let Some(dry_capacity) = dry.capacity.as_mut() {
        dry_capacity.windows = capacity
            .projected_windows(now)
            .map(|mut window| {
                if window.scope.is_none() && window.duration_mins == longest.duration_mins {
                    window.used_percentage = Some(100);
                }
                window
            })
            .collect();
    }
    dry
}

/// The marker's answer for one login with banked credits: RimZ's forecast
/// where it redeems at the limit (a provider served by auto-redeem at `gain`
/// or `paced`), and the user's own advice everywhere else. `limit_stopped`
/// says an agent on the login is stopped on a provider limit.
fn marker_forecast(
    facts: &SpendFacts,
    config: &AutoRedeemConfig,
    limit_stopped: bool,
    now: Timestamp,
) -> Option<RedeemForecast> {
    if facts.supports_reset() && redeem_policy(config, &facts.kind).level != RedeemLevel::Rescue {
        return redeem_forecast(facts, config, now);
    }
    if facts.reset_credits.as_ref()?.count == 0 {
        return None;
    }
    let capacity = facts.capacity.as_ref();
    let longest = capacity.and_then(|capacity| capacity.longest_window_observation(now));
    let dry = capacity.and_then(|capacity| capacity.latest_spent_window(now));
    let lit = if limit_stopped {
        RedeemForecast::NowWaiting
    } else {
        RedeemForecast::Now
    };
    let advised = facts
        .advice(config, MANUAL_EXPIRY_LEAD, now)
        .is_some_and(|reason| {
            if reason != RedeemReason::ExpiryRescue {
                true
            } else if claims_selected_grant(&facts.kind) {
                accepted_on_a_window_in_use(facts, capacity, dry.is_some(), now)
            } else {
                !capacity.is_some_and(|capacity| capacity.known_unused(now))
            }
        });
    if advised {
        return Some(lit);
    }
    let soon = dry.is_none()
        && capacity
            .zip(longest.as_ref())
            .is_some_and(|(capacity, longest)| {
                longest
                    .used_percentage
                    .is_some_and(|used| used > 100 - SOON_LEFT_PCT)
                    && provider_accepts(facts, Some(longest), false, now)
                    && with_longest_spent(facts, capacity, longest, now)
                        .advice(config, MANUAL_EXPIRY_LEAD, now)
                        .is_some()
            });
    Some(if soon {
        RedeemForecast::Soon
    } else {
        RedeemForecast::Manual
    })
}

/// `facts` with its credit expiry narrowed to the grant the provider's next
/// redemption claims, the only one a redemption by hand reaches, so another
/// grant's expiry neither rescues nor dooms. `None` when no grant is selected.
fn claimed_facts(facts: &SpendFacts) -> Option<SpendFacts> {
    let mut claimed = facts.clone();
    let credits = claimed.reset_credits.as_mut()?;
    let expiry = credits.selected_grant()?.expiry;
    credits.soonest_expiry = expiry;
    credits.expiries = expiry.into_iter().collect();
    Some(claimed)
}

/// Whether the provider would accept the selected grant now against an
/// unscoped window in use, so redeeming it before it expires saves it.
fn accepted_on_a_window_in_use(
    facts: &SpendFacts,
    capacity: Option<&ProviderCapacity>,
    dry: bool,
    now: Timestamp,
) -> bool {
    capacity.is_some_and(|capacity| {
        capacity
            .projected_windows(now)
            .filter(|window| window.scope.is_none() && !window.lifted)
            .filter(|window| {
                window
                    .used_percentage
                    .is_some_and(|used| used > 0 && !window.not_started(now))
            })
            .any(|window| provider_accepts(facts, Some(&window), dry, now))
    })
}

/// Whether the provider would accept a rescue of the selected grant now: on
/// an unscoped, enforced window it clears, or, where the windows are unknown,
/// as claimable at all. Unknown capacity is not evidence against a rescue.
fn rescue_accepted(facts: &SpendFacts, dry: bool, now: Timestamp) -> bool {
    let Some(capacity) = facts.capacity.as_ref() else {
        return claimable_grant(facts, dry, now).is_some();
    };
    capacity
        .projected_windows(now)
        .filter(|window| window.scope.is_none() && !window.lifted)
        .any(|window| provider_accepts(facts, Some(&window), dry, now))
}

/// Whether the provider would accept a redemption against `window` now, by
/// the cached credit; `dry` says a window is spent now. A provider whose
/// redemption claims no particular grant (Codex) caches no claim facts and is
/// judged at its consume. Every other provider's selected grant must be
/// claimable and clear `window`: a fact the cache lacks refuses.
fn provider_accepts(
    facts: &SpendFacts,
    window: Option<&RateLimitWindow>,
    dry: bool,
    now: Timestamp,
) -> bool {
    if !claims_selected_grant(&facts.kind) {
        return true;
    }
    claimable_grant(facts, dry, now).is_some_and(|grant| {
        window
            .and_then(|window| window.duration_mins)
            .is_some_and(|mins| grant.clears_window(mins))
    })
}

/// The selected grant when the provider would accept it now: no refusal, and,
/// when it is usable only at the limit, a dry window.
fn claimable_grant(facts: &SpendFacts, dry: bool, now: Timestamp) -> Option<&ResetGrant> {
    let credits = facts.reset_credits.as_ref()?;
    let grant = credits.selected_grant()?;
    (credits.refusal(dry, now).is_none() && (dry || !grant.use_requires_limit)).then_some(grant)
}

fn paced_chain_deadline(
    capacity: Option<&ProviderCapacity>,
    expiries: &[Timestamp],
    rate_pct_per_day: Option<f64>,
    now: Timestamp,
) -> Option<Timestamp> {
    let refill = refill_interval(rate_pct_per_day)?;
    let chain_deadline = chain_deadline(expiries, rate_pct_per_day)?;
    let window = capacity?.longest_window_observation(now)?;
    let resets_at = window.resets_at?;
    let duration_mins = window.duration_mins.filter(|mins| *mins > 0)?;
    let window_start = resets_at
        .checked_sub(SignedDuration::from_secs(i64::from(duration_mins) * 60))
        .ok()?;
    let paced_deadline = window_start.checked_add(refill).ok()?;
    Some(chain_deadline.max(paced_deadline))
}

fn chain_deadline(expiries: &[Timestamp], rate_pct_per_day: Option<f64>) -> Option<Timestamp> {
    let lead = SignedDuration::from_secs(duration_seconds(EXPIRY_RESCUE_LEAD));
    let mut deadline = expiries.last()?.checked_sub(lead).ok()?;
    let Some(refill) = refill_interval(rate_pct_per_day) else {
        return expiries.first()?.checked_sub(lead).ok();
    };
    for expiry in expiries[..expiries.len() - 1].iter().rev() {
        let rescue_deadline = expiry.checked_sub(lead).ok()?;
        let chain_deadline = deadline.checked_sub(refill).ok()?;
        deadline = rescue_deadline.min(chain_deadline);
    }
    Some(deadline)
}

fn refill_interval(rate_pct_per_day: Option<f64>) -> Option<SignedDuration> {
    let rate = rate_pct_per_day.filter(|rate| rate.is_finite() && *rate >= RATE_FLOOR)?;
    let seconds = (100.0 / rate * SECONDS_PER_DAY)
        .max(T_MIN.as_secs_f64())
        .ceil() as i64;
    Some(SignedDuration::from_secs(seconds))
}

fn free_reset_defers(
    capacity: Option<&ProviderCapacity>,
    first_expiry: Timestamp,
    min_gain: Duration,
    now: Timestamp,
) -> bool {
    let Some(reset) = capacity
        .and_then(|value| value.longest_window_observation(now))
        .and_then(|window| window.resets_at)
        .filter(|reset| *reset > now)
    else {
        return false;
    };
    reset.as_second() - now.as_second() < duration_seconds(min_gain)
        && first_expiry.as_second() - reset.as_second() >= duration_seconds(MIN_HOLD)
}

fn duration_seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

fn stamp_allows_attempt(stamp: Option<&RedeemStamp>, now: Timestamp) -> bool {
    let Some(stamp) = stamp else {
        return true;
    };
    let cooldown = if stamp.outcome.as_deref() == Some("reset") {
        POST_SUCCESS_COOLDOWN
    } else {
        ATTEMPT_COOLDOWN
    };
    now.as_second() - stamp.attempted_at.as_second() >= duration_seconds(cooldown)
}

/// Whether the last attempt failed inside the attempt cooldown. A reservation
/// still without an outcome past `RESERVATION_GRACE` counts as failed: its
/// helper declined, errored, or died, and none of those settles the stamp.
pub(super) fn failed_attempt_cooling_down(stamp: Option<&RedeemStamp>, now: Timestamp) -> bool {
    stamp.is_some_and(|stamp| {
        let age = now.as_second() - stamp.attempted_at.as_second();
        let failed = match stamp.outcome.as_deref() {
            Some(outcome) => outcome != "reset",
            None => age >= duration_seconds(RESERVATION_GRACE),
        };
        failed && age < duration_seconds(ATTEMPT_COOLDOWN)
    })
}

pub(super) fn read_stamp(path: &Path) -> Option<RedeemStamp> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(super) fn read_rate_stamp(path: &Path) -> Option<RateStamp> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn update_rate_stamp(prior: Option<&RateStamp>, window: &RateLimitWindow) -> Option<RateStamp> {
    let (window_resets_at, last_used_pct, last_observed_at) = (
        window.resets_at?,
        window.used_percentage?,
        window.observed_at?,
    );
    let Some(prior) = prior else {
        return Some(RateStamp {
            window_resets_at,
            last_used_pct,
            last_observed_at,
            rate_pct_per_day: 0.0,
        });
    };
    if last_observed_at <= prior.last_observed_at {
        return Some(prior.clone());
    }

    let mut rate_pct_per_day = prior.rate_pct_per_day.max(0.0);
    if window_resets_at == prior.window_resets_at && last_used_pct >= prior.last_used_pct {
        let elapsed_secs = last_observed_at
            .duration_since(prior.last_observed_at)
            .as_secs_f64();
        let sample_rate =
            f64::from(last_used_pct - prior.last_used_pct) * SECONDS_PER_DAY / elapsed_secs;
        if rate_pct_per_day == 0.0 && elapsed_secs < T_MIN.as_secs_f64() {
            return Some(prior.clone());
        }
        let alpha = 1.0 - 0.5_f64.powf(elapsed_secs / RATE_HALF_LIFE.as_secs_f64());
        rate_pct_per_day = if rate_pct_per_day > 0.0 {
            rate_pct_per_day + alpha * (sample_rate - rate_pct_per_day)
        } else {
            sample_rate
        };
    }
    Some(RateStamp {
        window_resets_at,
        last_used_pct,
        last_observed_at,
        rate_pct_per_day,
    })
}

pub(super) fn cached_rate(stamp: Option<&RateStamp>) -> Option<f64> {
    stamp
        .map(|stamp| stamp.rate_pct_per_day)
        .filter(|rate| rate.is_finite() && *rate >= RATE_FLOOR)
}

fn update_rate_cache(
    runtime: &RuntimePaths,
    key: &LoginKey,
    capacity: Option<&ProviderCapacity>,
    now: Timestamp,
) -> Option<f64> {
    let path = runtime.shared_auto_redeem_rate_path(key);
    let prior = read_rate_stamp(&path);
    let Some(next) = capacity
        .and_then(|value| value.longest_window_observation(now))
        .as_ref()
        .and_then(|window| update_rate_stamp(prior.as_ref(), window))
    else {
        return cached_rate(prior.as_ref());
    };
    if prior.as_ref() != Some(&next)
        && let Err(error) = write_temp_then_rename_cache(&path, &next)
    {
        tracing::debug!(
            tags.operation = "auto_redeem.rate_cache",
            error = &error as &dyn std::error::Error,
            "auto-redeem: failed to publish burn-rate cache",
        );
        return cached_rate(prior.as_ref());
    }
    cached_rate(Some(&next))
}

fn write_stamp(path: &Path, stamp: &RedeemStamp) -> Result<(), AutoRedeemErr> {
    write_temp_then_rename_cache(path, stamp)?;
    Ok(())
}

fn reserve_attempt(
    runtime: &RuntimePaths,
    key: &LoginKey,
    reason: RedeemReason,
    now: Timestamp,
    request_id: &str,
) -> bool {
    let Some(_guard) =
        crate::disk::lock::WorkspaceLock::try_acquire(&redeem_lock_path(runtime, key))
            .ok()
            .flatten()
    else {
        return false;
    };
    let stamp_path = runtime.shared_auto_redeem_path(key);
    if !stamp_allows_attempt(read_stamp(&stamp_path).as_ref(), now) {
        return false;
    }
    write_stamp(
        &stamp_path,
        &RedeemStamp {
            attempted_at: now,
            request_id: request_id.to_owned(),
            reason,
            outcome: None,
        },
    )
    .is_ok()
}

fn cancel_attempt_reservation(runtime: &RuntimePaths, key: &LoginKey, request_id: &str) {
    let Some(_guard) =
        crate::disk::lock::WorkspaceLock::try_acquire(&redeem_lock_path(runtime, key))
            .ok()
            .flatten()
    else {
        return;
    };
    let stamp_path = runtime.shared_auto_redeem_path(key);
    let owns_reservation = read_stamp(&stamp_path)
        .is_some_and(|stamp| stamp.request_id == request_id && stamp.outcome.is_none());
    if owns_reservation {
        let _ = std::fs::remove_file(stamp_path);
    }
}

/// The idle accounts: every login of a redeeming provider the machine
/// declares, `default` included, that no default or live agent of this room
/// uses. An account config that did not load declares none.
pub(crate) fn idle_logins(logins: &RoomLoginSet) -> Vec<ProviderLogin> {
    REDEEMERS
        .iter()
        .flat_map(|redeemer| {
            let in_use = logins.in_use(redeemer.kind);
            logins
                .declared(redeemer.kind)
                .into_iter()
                .filter(move |login| in_use.iter().all(|used| used.key() != login.key()))
        })
        .collect()
}

/// Evaluate the panel of each in-use login of a redeeming provider, then the
/// cached credits of each idle account, and spawn the account-wide helper when
/// due. `REDEEMERS` holds the provider choice; the verdict stays
/// provider-neutral.
pub(crate) fn redeem_credits(
    panels: &[SidebarProviderPanel],
    idle_credits: &BTreeMap<LoginKey, ResetCredits>,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
    config: &AutoRedeemConfig,
    now: Timestamp,
) {
    redeem_credits_with(
        panels,
        idle_credits,
        runtime,
        logins,
        config,
        now,
        spawn_auto_redeem,
    );
}

fn redeem_credits_with(
    panels: &[SidebarProviderPanel],
    idle_credits: &BTreeMap<LoginKey, ResetCredits>,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
    config: &AutoRedeemConfig,
    now: Timestamp,
    mut spawn: impl FnMut(&RuntimePaths, &LoginKey, RedeemReason, uuid::Uuid) -> bool,
) {
    let in_use = REDEEMERS
        .iter()
        .flat_map(|redeemer| logins.in_use(redeemer.kind));
    for login in in_use {
        let key = login.key();
        if !panels.iter().any(|panel| panel.login_key() == key) {
            continue;
        }
        let mut facts = SpendFacts::read(runtime, &key, now);
        if can_pace(&key.kind) {
            facts.rate_pct_per_day = update_rate_cache(runtime, &key, facts.capacity.as_ref(), now);
        }
        let Some(reason) = facts.redemption(config, now) else {
            continue;
        };
        reserve_and_spawn(runtime, &key, reason, now, &mut spawn);
    }
    for (key, credits) in idle_credits {
        let facts = SpendFacts {
            capacity: None,
            extra_credits: None,
            reset_credits: Some(credits.clone()),
            rate_pct_per_day: None,
            last_attempt: None,
            kind: key.kind.clone(),
        };
        if let Some(reason) = idle_rescue(&facts, now) {
            reserve_and_spawn(runtime, key, reason, now, &mut spawn);
        }
    }
}

fn reserve_and_spawn(
    runtime: &RuntimePaths,
    key: &LoginKey,
    reason: RedeemReason,
    now: Timestamp,
    spawn: &mut impl FnMut(&RuntimePaths, &LoginKey, RedeemReason, uuid::Uuid) -> bool,
) {
    let request_id = uuid::Uuid::now_v7();
    // A pending reservation deliberately uses the 10-minute attempt cooldown
    // as its dead-helper lease. Redemption is rare and account-scoped, so the
    // conservative backstop is preferable to a second freshness clock.
    if !reserve_attempt(runtime, key, reason, now, &request_id.to_string()) {
        return;
    }
    if !spawn(runtime, key, reason, request_id) {
        cancel_attempt_reservation(runtime, key, &request_id.to_string());
    }
}

/// Project the reset-credit marker's answer onto each kind-wide panel that
/// carries credits, reading the same capacity and burn-rate caches
/// `redeem_credits` evaluates without writing either. Alternates and scoped
/// credentials get none. A login reads as waiting while one of the room's live
/// agents on it is stopped on a provider limit.
pub(crate) fn project_redeem_forecasts(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    config: &AutoRedeemConfig,
    logins: &RoomLoginSet,
) {
    let now = snapshot.now;
    let in_use = logins.keys_in_use();
    let limit_stopped = snapshot
        .agents
        .iter()
        .filter(|agent| agent.ended_at.is_none() && limit_marker_active(agent, now))
        .map(|agent| agent.login_key())
        .collect::<BTreeSet<_>>();
    for panel in &mut snapshot.providers {
        panel.redeem_forecast = None;
        let key = panel.login_key();
        if panel.reset_credits.is_none()
            || !panel.account_scope.is_kind_wide()
            || !in_use.contains(&key)
        {
            continue;
        }
        panel.redeem_forecast = marker_forecast(
            &SpendFacts::read(runtime, &key, now),
            config,
            limit_stopped.contains(&key),
            now,
        );
    }
}

/// Run the provider-specific action behind the hidden helper. Silent no-ops
/// return `None`; once the consume request starts, its evidence and outcome are
/// retained in a report, including on an attempted error.
pub fn execute_auto_redeem(
    runtime: &RuntimePaths,
    key: &LoginKey,
    requested_reason: RedeemReason,
    request_id: uuid::Uuid,
    config: &AutoRedeemConfig,
) -> Result<Option<Redeemed>, AutoRedeemErr> {
    if !supports_kind(&key.kind) {
        return Err(AutoRedeemErr::UnsupportedKind(key.kind.to_string()));
    }
    let logins = crate::store::room_logins_in_use(runtime);
    let Some((login, idle)) = redeem_login(runtime, key, &request_id.to_string(), &logins) else {
        return Ok(None);
    };
    if crate::agents::credits::oauth_usage_offline() {
        return Ok(None);
    }
    let request_id = request_id.to_string();

    let _guard = crate::disk::lock::WorkspaceLock::acquire(&redeem_lock_path(runtime, key))?;
    let stamp_path = runtime.shared_auto_redeem_path(key);
    let now = Timestamp::now();
    let prior_stamp = read_stamp(&stamp_path);
    let owns_reservation = prior_stamp
        .as_ref()
        .is_some_and(|stamp| stamp.request_id == request_id && stamp.outcome.is_none());
    if !owns_reservation && !stamp_allows_attempt(prior_stamp.as_ref(), now) {
        return Ok(None);
    }

    let rate_pct_per_day =
        cached_rate(read_rate_stamp(&runtime.shared_auto_redeem_rate_path(key)).as_ref());
    let offer = prepare_reset_credit_redemption(key.kind.as_str(), &logins.env(&login))
        .map_err(AutoRedeemErr::Provider)?;
    // A held offer binds no grant to claim: decline as a declining fresh
    // verdict does, leaving the producer's reservation to throttle respawns.
    if let Some(hold) = &offer.hold {
        tracing::debug!(
            kind = key.kind.as_str(),
            outcome = "held",
            reason = %hold.reason,
            "auto-redeem: provider holds the redemption"
        );
        return Ok(None);
    }
    let facts = SpendFacts::from_offer(key, &offer, rate_pct_per_day);
    let Some(reason) = fresh_verdict(idle, &facts, config, Timestamp::now()) else {
        return Ok(None);
    };
    let now = Timestamp::now();
    let natural_reset = offer
        .capacity
        .as_ref()
        .and_then(|capacity| capacity.latest_spent_window_reset(now));
    let before = offer
        .capacity
        .as_ref()
        .map(ProviderCapacity::unscoped_windows);
    let report = redemption_report(
        now,
        reason,
        &key.kind,
        &offer.credits,
        natural_reset,
        before,
    );
    let redeemed = finish_redemption(
        key,
        &stamp_path,
        RedeemStamp {
            attempted_at: now,
            request_id: request_id.to_owned(),
            reason,
            outcome: None,
        },
        report,
        requested_reason,
        || offer.consume(&request_id),
    )?;
    if let Some(error) = &redeemed.refresh_error {
        return Err(attempted_error(
            &redeemed.report,
            AutoRedeemErr::Provider(error.clone()),
        ));
    }
    Ok(Some(redeemed))
}

/// The report of one redemption, carrying the expiry its verdict judged: the
/// selected grant's own where the provider claims one.
fn redemption_report(
    attempted_at: Timestamp,
    reason: RedeemReason,
    kind: &AgentKind,
    credits: &ResetCredits,
    natural_reset: Option<Timestamp>,
    before: Option<Vec<RateLimitWindow>>,
) -> RedeemReport {
    let soonest_expiry = if claims_selected_grant(kind) {
        credits.selected_grant().and_then(|grant| grant.expiry)
    } else {
        credits.soonest_expiry
    };
    RedeemReport {
        attempted_at,
        reason,
        credits: credits.count,
        soonest_expiry,
        natural_reset,
        outcome: None,
        windows_reset: false,
        window_resets: Vec::new(),
        before,
    }
}

fn finish_redemption(
    key: &LoginKey,
    stamp_path: &Path,
    mut stamp: RedeemStamp,
    mut report: RedeemReport,
    requested_reason: RedeemReason,
    consume: impl FnOnce() -> Result<ResetCreditResult, String>,
) -> Result<Redeemed, AutoRedeemErr> {
    let action =
        consume_reserved_reset_credit(key, stamp_path, &stamp, &report, requested_reason, consume)?;
    report.outcome = Some(action.outcome);
    report.windows_reset = action.windows_reset > 0;
    stamp.outcome = Some(action.outcome.as_str().to_owned());
    write_stamp(stamp_path, &stamp).map_err(|err| attempted_error(&report, err))?;

    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        kind = key.kind.as_str(),
        reason = report.reason.as_str(),
        outcome = action.outcome.as_str(),
        windows_reset = action.windows_reset,
        "auto-redeem: reset-credit outcome",
    );
    if action.outcome != RedemptionCode::Reset {
        return Ok(Redeemed {
            report,
            usage: None,
            refresh_error: None,
        });
    }

    let Some((usage_identity, refreshed)) = action.refreshed else {
        let error = action
            .refresh_error
            .unwrap_or_else(|| "usage refresh returned no snapshot".to_owned());
        return Ok(Redeemed {
            report,
            usage: None,
            refresh_error: Some(error),
        });
    };
    report.window_resets = refreshed
        .rate_limits
        .as_ref()
        .map(|limits| {
            limits
                .windows
                .iter()
                .filter(|window| window.scope.is_none())
                .map(|window| AssistWindowReset {
                    duration_mins: window.duration_mins.map(u64::from),
                    resets_at: window.resets_at,
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Redeemed {
        report,
        usage: Some((usage_identity, refreshed)),
        refresh_error: None,
    })
}

/// The login the helper redeems under, and whether it is idle. A login this
/// room uses is read from the room; one it does not, from the machine catalog.
/// A key neither holds cancels the reservation.
fn redeem_login(
    runtime: &RuntimePaths,
    key: &LoginKey,
    request_id: &str,
    logins: &RoomLoginSet,
) -> Option<(ProviderLogin, bool)> {
    let is_key = |login: &ProviderLogin| login.key() == *key;
    let login = logins
        .in_use(key.kind.as_str())
        .into_iter()
        .find(is_key)
        .map(|login| (login, false))
        .or_else(|| {
            let idle = idle_logins(logins).into_iter().find(is_key)?;
            Some((idle, true))
        });
    if login.is_none() {
        cancel_attempt_reservation(runtime, key, request_id);
        tracing::debug!(
            kind = key.kind.as_str(),
            outcome = "login_undeclared",
            "auto-redeem: login neither in use nor declared"
        );
    }
    login
}

fn consume_reserved_reset_credit(
    key: &LoginKey,
    stamp_path: &Path,
    stamp: &RedeemStamp,
    report: &RedeemReport,
    requested_reason: RedeemReason,
    consume: impl FnOnce() -> Result<ResetCreditResult, String>,
) -> Result<ResetCreditResult, AutoRedeemErr> {
    write_stamp(stamp_path, stamp).map_err(|error| attempted_error(report, error))?;
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        kind = key.kind.as_str(),
        requested_reason = requested_reason.as_str(),
        reason = report.reason.as_str(),
        "auto-redeem: consuming reset credit",
    );
    consume().map_err(|message| attempted_error(report, AutoRedeemErr::Provider(message)))
}

fn attempted_error(report: &RedeemReport, error: AutoRedeemErr) -> AutoRedeemErr {
    AutoRedeemErr::Attempted {
        report: Box::new(report.clone()),
        error: error.to_string(),
    }
}

fn spawn_auto_redeem(
    runtime: &RuntimePaths,
    key: &LoginKey,
    reason: RedeemReason,
    request_id: uuid::Uuid,
) -> bool {
    let request = AutoRedeemRequest {
        workspace_id: runtime.workspace_id.clone(),
        login: key.clone(),
        reason,
        request_id,
    };
    let args = crate::child_process::agent_helper_argv("auto-redeem", &request);
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        workspace = %runtime.workspace_id,
        kind = key.kind.as_str(),
        reason = reason.as_str(),
        "sidebar: auto-redeeming reset credit",
    );
    if let Err(err) = crate::child_process::spawn_detached_rimz(runtime, args, "agent-auto-redeem")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            tags.operation = "auto_redeem.spawn",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn agent auto-redeem",
        );
        return false;
    }
    true
}

/// The lock every redeem path for `key` takes: one per cached provider
/// account, so logins sharing an account serialize; the login key otherwise.
fn redeem_lock_path(runtime: &RuntimePaths, key: &LoginKey) -> std::path::PathBuf {
    let cache = crate::agents::credits::read_credits_cache(&runtime.shared_credits_path());
    let account = cache
        .logins
        .get(key)
        .filter(|entry| entry.scope.is_kind_wide())
        .and_then(|entry| entry.account_key.as_deref());
    runtime.shared_auto_redeem_lock(key, account)
}

#[cfg(test)]
mod tests;
