//! Agent-turn, agent-session, room-fleet, and provider-account dollar caps.
//!
//! Launch identity carries agent [`BudgetSpec`]s; machine config supplies the
//! per-turn, local-day fleet, and day/month account caps. The sidebar producer
//! evaluates durable transcript spend plus live card costs, writes cache-class scope
//! ledgers, and spawns the hidden `agents budget-park` helper when a running
//! turn crosses a cap. The helper owns the pane interrupt and supervised-run
//! transition; this module stays safe in the sidebar's read-only store import
//! graph.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::RuntimePaths;
use crate::agents::{
    AgentState, AgentStatus, BudgetPark, BudgetScope, BudgetWindow, LoginCatalog, RoomLoginSet,
};
use crate::config::MachineConfig;
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::disk::parse_cache::KeyedParseCache;
use crate::ids::{AgentKind, AgentSessionId, LoginKey, PaneId, WorkspaceId};
use crate::store::Store;
use crate::store::message::{DeliveryGate, MessageRecord, MessageSender, MessageStatus};
use crate::store::snapshot::SidebarSnapshot;

pub use crate::harness::auto_continue::clear_budget_park;

const INTERRUPT_RETRY_SECS: i64 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BudgetSpec {
    pub cap_usd: f64,
    pub window: BudgetWindow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BudgetParkRequest {
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub at_cost: Option<f64>,
}

impl FromStr for BudgetSpec {
    type Err = BudgetParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(BudgetParseError::Empty);
        }
        if raw.starts_with('+') {
            return Err(BudgetParseError::InvalidAmount(raw.to_owned()));
        }
        let (amount, window) = if let Some(amount) = raw.strip_suffix("/day") {
            (amount.trim(), BudgetWindow::Day)
        } else {
            (raw, BudgetWindow::Session)
        };
        let amount = amount.strip_prefix('$').unwrap_or(amount).trim();
        let cap_usd = amount
            .parse::<f64>()
            .map_err(|_| BudgetParseError::InvalidAmount(raw.to_owned()))?;
        if !cap_usd.is_finite() || cap_usd < 0.0 {
            return Err(BudgetParseError::InvalidAmount(raw.to_owned()));
        }
        Ok(Self { cap_usd, window })
    }
}

impl fmt::Display for BudgetSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${:.2}", self.cap_usd)?;
        match self.window {
            BudgetWindow::Session => {}
            BudgetWindow::Turn => f.write_str("/turn")?,
            BudgetWindow::Day => f.write_str("/day")?,
            BudgetWindow::Month => f.write_str("/month")?,
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BudgetParseError {
    #[error("budget is empty; use an amount such as `5`, `$4.50`, or `20/day`")]
    Empty,
    #[error(
        "invalid budget `{0}`; use a non-negative dollar amount such as `5`, `$4.50`, or `20/day`"
    )]
    InvalidAmount(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DayBaseline {
    pub date: Date,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BudgetParkStamp {
    pub at_cost: f64,
    pub at: Timestamp,
}

/// One workspace-fleet or provider-account time-windowed budget scope. An account
/// scope is keyed by history pool: build it with [`DailyBudgetScope::account`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DailyBudgetScope {
    Fleet,
    Account(LoginKey),
}

/// Runtime override and park state shared by fleet and account budget scopes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DailyBudgetLedger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_spec: Option<BudgetSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<BudgetParkStamp>,
}

impl DailyBudgetScope {
    /// The account scope `login` spends against: one cap and one ledger for
    /// `default` and every shared account of a kind, its own for a standalone one.
    pub fn account(catalog: &LoginCatalog, login: &LoginKey) -> Self {
        Self::Account(catalog.pool(login))
    }

    pub fn effective_cap(
        &self,
        ledger: &DailyBudgetLedger,
        config: &MachineConfig,
        runtime: &RuntimePaths,
    ) -> Option<BudgetSpec> {
        let cap = self.standing_cap(ledger, config)?;
        self.subscription_member(cap.window, config, runtime)
            .is_none()
            .then_some(cap)
    }

    pub fn effective_cap_usd(
        &self,
        ledger: &DailyBudgetLedger,
        config: &MachineConfig,
        runtime: &RuntimePaths,
    ) -> Option<f64> {
        self.effective_cap(ledger, config, runtime)
            .map(|cap| cap.cap_usd)
    }

    /// Stored cap before the subscription exemption, so raises can adjust a
    /// monthly cap even while it does not count against a subscription.
    pub fn standing_cap(
        &self,
        ledger: &DailyBudgetLedger,
        config: &MachineConfig,
    ) -> Option<BudgetSpec> {
        if ledger.disabled {
            return None;
        }
        if let Self::Account(key) = self {
            crate::agents::spec_by_kind(key.kind.as_str())?
                .has_authoritative_account_spend()
                .then_some(())?;
        }
        let mut cap = ledger
            .override_spec
            .or_else(|| self.configured_cap(config))?;
        cap.cap_usd = ledger.raised_cap_usd.unwrap_or(cap.cap_usd);
        Some(cap)
    }

    pub fn cap_source(
        &self,
        ledger: &DailyBudgetLedger,
        config: &MachineConfig,
        runtime: &RuntimePaths,
    ) -> BudgetCapSource {
        if ledger.disabled {
            BudgetCapSource::Cleared
        } else if self.effective_cap(ledger, config, runtime).is_none() {
            BudgetCapSource::None
        } else if ledger.raised_cap_usd.is_some() {
            BudgetCapSource::Raised
        } else if ledger.override_spec.is_some() {
            BudgetCapSource::Override
        } else {
            BudgetCapSource::Config
        }
    }

    fn configured_cap(&self, config: &MachineConfig) -> Option<BudgetSpec> {
        match self {
            Self::Fleet => config.harness.budget.map(|cap| cap.as_spec()),
            Self::Account(key) => self.named_cap(config).or_else(|| {
                config
                    .accounts
                    .budget(key.kind.as_str())
                    .map(|cap| cap.as_spec())
            }),
        }
    }

    fn named_cap(&self, config: &MachineConfig) -> Option<BudgetSpec> {
        let key = self.account_login()?;
        if key.name.is_default() {
            return None;
        }
        config
            .accounts
            .named(&key.kind)?
            .get(&key.name)
            .filter(|account| {
                account.history.effective_for(&key.kind)
                    == crate::config::AccountHistory::Standalone
            })?
            .budget
            .map(|cap| cap.as_spec())
    }

    fn subscription_member(
        &self,
        window: BudgetWindow,
        config: &MachineConfig,
        runtime: &RuntimePaths,
    ) -> Option<LoginKey> {
        if window != BudgetWindow::Month {
            return None;
        }
        let pool = self.account_login()?;
        let catalog = account_catalog(config);
        let accounts = crate::agents::account::read_accounts_cache(&runtime.shared_accounts_path());
        catalog
            .all()
            .map(|login| login.key())
            .chain(std::iter::once(pool.clone()))
            .filter(|key| catalog.pool(key) == *pool)
            .find(|key| {
                accounts
                    .logins
                    .get(key)
                    .and_then(|record| record.account.as_ref())
                    .is_some_and(|account| account.metered == Some(true))
            })
    }

    pub fn subscription_warning(
        &self,
        ledger: &DailyBudgetLedger,
        config: &MachineConfig,
        runtime: &RuntimePaths,
    ) -> Option<(String, String)> {
        let cap = self.standing_cap(ledger, config)?;
        let member = self.subscription_member(cap.window, config, runtime)?;
        let pool = self.account_login()?;
        let setting = if ledger.override_spec.is_some() {
            format!("runtime override (`rimz budget --account {pool}`)")
        } else if self.named_cap(config).is_some() {
            format!("accounts.{}.{}.budget", pool.kind, pool.name)
        } else {
            format!("accounts.budget.{}", pool.kind)
        };
        let limit = match pool.kind.as_str() {
            "claude" => "the extra-usage limit in Claude's settings",
            "codex" => "Codex prepaid credits",
            _ => "the provider's own spending limit",
        };
        let message = format!(
            "{setting}: monthly budget for pool {pool} does not apply because {member} reads as a subscription; a monthly budget counts API-key billing only and will never park this account; use {limit} instead"
        );
        Some((setting, message))
    }

    pub fn apply_absolute(&self, ledger: &mut DailyBudgetLedger, cap: BudgetSpec) {
        ledger.override_spec = Some(cap);
        ledger.raised_cap_usd = None;
        ledger.disabled = false;
    }

    pub fn label(&self) -> String {
        match self {
            Self::Fleet => "fleet".to_owned(),
            Self::Account(key) => format!("{key} account"),
        }
    }

    pub fn account_login(&self) -> Option<&LoginKey> {
        match self {
            Self::Fleet => None,
            Self::Account(key) => Some(key),
        }
    }

    pub fn ledger_label(&self) -> &'static str {
        match self {
            Self::Fleet => "fleet budget ledger",
            Self::Account(_) => "account budget ledger",
        }
    }

    pub fn raise_unavailable_message(&self) -> String {
        match self {
            Self::Fleet => {
                "cannot raise a cleared or unset fleet budget; set an absolute `/day` cap first"
                    .to_owned()
            }
            Self::Account(key) => format!(
                "cannot raise a cleared or unset {} account budget; set an absolute `/day` or `/month` cap first",
                key.kind
            ),
        }
    }

    fn exhausted_reason(&self, spend_usd: f64, cap: BudgetSpec) -> String {
        let spend = cap.window.fmt_spend(spend_usd, cap.cap_usd);
        match self {
            Self::Fleet => {
                format!("fleet budget exhausted ({spend}); use `rimz budget` to raise or clear it")
            }
            Self::Account(key) => format!(
                "{key} account budget exhausted ({spend}); use `rimz budget --account {key}` to raise or clear it"
            ),
        }
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn ledger_path(&self, runtime: &RuntimePaths, state: &crate::StatePaths) -> PathBuf {
        self.file(runtime, &state.fleet_budget_record).path
    }

    pub fn day_spend_usd(
        &self,
        runtime: &RuntimePaths,
        config: &MachineConfig,
        now: Timestamp,
        provider: Option<&crate::agents::spending::ProviderSpendingCache>,
    ) -> f64 {
        self.spend_usd(runtime, config, now, provider, BudgetWindow::Day)
            .unwrap_or_default()
    }

    pub fn spend_usd(
        &self,
        runtime: &RuntimePaths,
        config: &MachineConfig,
        now: Timestamp,
        provider: Option<&crate::agents::spending::ProviderSpendingCache>,
        window: BudgetWindow,
    ) -> Option<f64> {
        let cutoff = window_cutoff_secs(window, now, &config.time_zone());
        match (self, window) {
            (Self::Fleet, BudgetWindow::Day) => current_workspace_day(runtime, cutoff),
            (Self::Account(key), BudgetWindow::Day) => login_day_usd(provider?, cutoff, key),
            (Self::Account(key), BudgetWindow::Month) => {
                let provider = provider?;
                (Some(provider.month_cutoff_secs) == cutoff).then(|| {
                    provider
                        .month_by_login
                        .get(key)
                        .map_or(0.0, |month| month.usd)
                })
            }
            _ => None,
        }
    }

    pub fn read_ledger(
        &self,
        runtime: &RuntimePaths,
        state: Option<&crate::StatePaths>,
    ) -> DailyBudgetLedger {
        let mut ledger: DailyBudgetLedger = match self {
            Self::Fleet => state
                .map(|state| crate::disk::atomic::read_json_cache(&state.fleet_budget_record))
                .unwrap_or_default(),
            Self::Account(key) => account_ledger_file(runtime, key).read(),
        };
        if matches!(self, Self::Fleet) {
            ledger.parked =
                crate::disk::atomic::read_json_cache(&runtime.lane_path("budget.fleet-park.json"));
        }
        ledger
    }

    fn cached_ledger(
        &self,
        runtime: &RuntimePaths,
        state: Option<&crate::StatePaths>,
    ) -> DailyBudgetLedger {
        let path = match self {
            Self::Fleet => state.map(|state| state.fleet_budget_record.clone()),
            Self::Account(key) => Some(account_ledger_file(runtime, key).path),
        };
        let mut ledger = path
            .and_then(|path| {
                PARSED_DAILY_LEDGERS
                    .with(|cache| cache.read_json(&path).ok().flatten().as_deref().cloned())
            })
            .unwrap_or_default();
        if matches!(self, Self::Fleet) {
            ledger.parked = PARSED_FLEET_PARK.with(|cache| {
                cache
                    .read_json(&runtime.lane_path("budget.fleet-park.json"))
                    .ok()
                    .flatten()
                    .and_then(|value| (*value).clone())
            });
        }
        ledger
    }

    /// CLI mutation: persist standing choices and clear the producer's fleet park.
    /// Enforcement writes only through `merge_park`.
    pub fn write_ledger(
        &self,
        runtime: &RuntimePaths,
        state: &crate::StatePaths,
        ledger: &DailyBudgetLedger,
    ) -> Result<(), ScopeLedgerWriteError> {
        let file = self.file(runtime, &state.fleet_budget_record);
        match self {
            Self::Fleet => {
                let mut choices = ledger.clone();
                choices.parked = None;
                let _guard = crate::disk::lock::WorkspaceLock::acquire(&file.lock_path)?;
                crate::disk::atomic::write_temp_then_rename(&file.path, &choices)?;
                self.merge_park(runtime, None)
            }
            Self::Account(_) => file.write(ledger),
        }
    }

    fn merge_park(
        &self,
        runtime: &RuntimePaths,
        parked: Option<BudgetParkStamp>,
    ) -> Result<(), ScopeLedgerWriteError> {
        match self {
            Self::Fleet => {
                write_temp_then_rename_cache(
                    &runtime.lane_path("budget.fleet-park.json"),
                    &parked,
                )?;
                Ok(())
            }
            Self::Account(key) => account_ledger_file(runtime, key).merge_park(parked),
        }
    }

    fn file(&self, runtime: &RuntimePaths, fleet_record: &Path) -> ScopeLedgerFile {
        match self {
            Self::Fleet => ScopeLedgerFile {
                path: fleet_record.to_owned(),
                lock_path: runtime.lock_path("budget.fleet.lock"),
            },
            Self::Account(key) => account_ledger_file(runtime, key),
        }
    }
}

fn account_ledger_file(runtime: &RuntimePaths, key: &LoginKey) -> ScopeLedgerFile {
    let component = account_ledger_component(key);
    ScopeLedgerFile {
        path: runtime.shared_account_budget_ledger(&component),
        lock_path: runtime.shared_account_budget_lock(&component),
    }
}

/// What [`sweep_orphan_account_ledgers`] removed, or would under a dry run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountLedgerSweep {
    pub ledgers: usize,
    pub bytes: u64,
}

/// Remove every account ledger no history pool addresses: a name without `@`,
/// the shape before named accounts, and the own-key ledger of a declared
/// account whose pool is another key. A ledger whose lock is held stays for
/// the next run, and a dry run removes, locks, and creates nothing.
pub fn sweep_orphan_account_ledgers(
    runtime: &RuntimePaths,
    config: &MachineConfig,
    dry_run: bool,
) -> AccountLedgerSweep {
    // Built forward from the catalog, so a hashed kind needs no decoder and an
    // accounts config that does not load names no pooled account.
    let pooled: BTreeSet<String> = LoginCatalog::from_config(&config.accounts)
        .map(|catalog| {
            catalog
                .all()
                .map(|login| login.key())
                .filter(|key| catalog.pool(key) != *key)
                .map(|key| account_ledger_component(&key))
                .collect()
        })
        .unwrap_or_default();
    let mut sweep = AccountLedgerSweep::default();
    let Ok(entries) = std::fs::read_dir(&runtime.persistent_shared_root) else {
        return sweep;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let Some(component) = RuntimePaths::account_budget_ledger_component(&path) else {
            continue;
        };
        if component.contains('@') && !pooled.contains(component) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !dry_run {
            let lock_path = runtime.shared_account_budget_lock(component);
            let _held = match crate::disk::lock::WorkspaceLock::try_acquire(&lock_path) {
                Ok(Some(held)) => held,
                Ok(None) => continue,
                Err(error) => {
                    tracing::debug!(path = %lock_path.display(), %error, "orphan account ledger lock unavailable");
                    continue;
                }
            };
            // Store durability contract: a lock file is unlinked only while
            // this process holds it, whatever became of the ledger.
            let ledger_removed = std::fs::remove_file(&path);
            if let Err(error) = std::fs::remove_file(&lock_path) {
                tracing::debug!(path = %lock_path.display(), %error, "orphan account ledger lock kept");
            }
            if let Err(error) = ledger_removed {
                tracing::debug!(path = %path.display(), %error, "orphan account ledger kept");
                continue;
            }
        }
        sweep.ledgers += 1;
        sweep.bytes = sweep.bytes.saturating_add(metadata.len());
    }
    sweep
}

#[derive(Debug, thiserror::Error)]
pub enum ScopeLedgerWriteError {
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error(transparent)]
    Write(#[from] crate::disk::atomic::AtomicErr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetCapSource {
    Config,
    Override,
    Raised,
    Cleared,
    None,
}

impl fmt::Display for BudgetCapSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Config => "config",
            Self::Override => "override",
            Self::Raised => "raised",
            Self::Cleared => "cleared",
            Self::None => "none",
        })
    }
}

/// One agent turn's spend baseline and park effects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TurnScopeEntry {
    pub turn_started_at: Timestamp,
    pub baseline_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<BudgetParkStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interrupt_at: Option<Timestamp>,
}

/// Per-agent turn state plus waiver and interrupt state shared by fleet and
/// account parks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetScopeState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub turn: BTreeMap<String, TurnScopeEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waivers: BTreeMap<String, Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parked_at: BTreeMap<String, Timestamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_interrupt_at: BTreeMap<String, Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BudgetLedger {
    pub spec: BudgetSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_cap_usd: Option<f64>,
    /// `clear` disables a launch-carried cap without erasing its audit shape.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_baseline: Option<DayBaseline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<BudgetParkStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_interrupt_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waived_delivery_at: Option<Timestamp>,
}

impl BudgetLedger {
    pub fn new(spec: BudgetSpec) -> Self {
        Self {
            spec,
            raised_cap_usd: None,
            disabled: false,
            day_baseline: None,
            parked: None,
            last_interrupt_at: None,
            waived_delivery_at: None,
        }
    }

    pub fn effective_cap_usd(&self) -> Option<f64> {
        (!self.disabled).then_some(self.raised_cap_usd.unwrap_or(self.spec.cap_usd))
    }

    pub fn spend_usd(&self, total_cost_usd: f64) -> f64 {
        match self.spec.window {
            // Agent grammar never yields a turn or month cap.
            BudgetWindow::Session | BudgetWindow::Turn | BudgetWindow::Month => total_cost_usd,
            BudgetWindow::Day => (total_cost_usd
                - self
                    .day_baseline
                    .as_ref()
                    .map_or(total_cost_usd, |baseline| baseline.cost_usd))
            .max(0.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum BudgetVerdict {
    Under { spend_usd: f64, cap_usd: f64 },
    Park { spend_usd: f64, cap_usd: f64 },
    Waived { spend_usd: f64, cap_usd: f64 },
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaiverOutcome {
    /// A running turn started after the waiver — honor it.
    Waived,
    /// The waived turn finished — the caller consumes the waiver and re-parks at `now`.
    Consumed,
    /// No waiver applies — the park stands.
    Parked,
}

/// Record a fresh human delivery after a park, then classify the current turn.
fn waiver_step(
    agent: &AgentState,
    parked_at: Option<Timestamp>,
    waived: &mut Option<Timestamp>,
    latest_delivery: Option<Timestamp>,
) -> WaiverOutcome {
    if let (Some(parked), Some(delivered)) = (parked_at, latest_delivery)
        && delivered > parked
        && waived.is_none_or(|prior| delivered > prior)
    {
        *waived = Some(delivered);
    }
    if let Some(waived_at) = *waived
        && agent
            .turn_started_at
            .is_some_and(|started| started >= waived_at)
    {
        if agent.status == AgentStatus::Running {
            return WaiverOutcome::Waived;
        }
        *waived = None;
        return WaiverOutcome::Consumed;
    }
    WaiverOutcome::Parked
}

pub fn total_cost_usd(agent: &AgentState) -> Option<f64> {
    let cost = agent.context.as_ref()?.cost.as_ref()?;
    if !cost.coverage.contributes_to_live_spend() {
        return None;
    }
    cost.total_cost_usd
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

/// Structured current spend and effective cap for one agent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AgentBudgetSpend {
    pub cap: Option<BudgetSpec>,
    pub spent_usd: Option<f64>,
}

pub fn agent_budget_spend(
    runtime: &RuntimePaths,
    agent: &AgentState,
    session_cost: Option<f64>,
) -> AgentBudgetSpend {
    if let Some(park) = agent.budget_park.as_ref() {
        return AgentBudgetSpend {
            cap: Some(BudgetSpec {
                cap_usd: park.cap_usd,
                window: park.window,
            }),
            spent_usd: Some(park.spend_usd),
        };
    }
    let ledger = read_ledger(runtime, &agent.kind, &agent.agent_id);
    let launched = agent
        .budget
        .as_deref()
        .and_then(|raw| raw.parse::<BudgetSpec>().ok());
    let Some(spec) = ledger.as_ref().map(|ledger| ledger.spec).or(launched) else {
        return AgentBudgetSpend::default();
    };
    let Some(cap_usd) = ledger
        .as_ref()
        .map_or(Some(spec.cap_usd), BudgetLedger::effective_cap_usd)
    else {
        return AgentBudgetSpend::default();
    };
    let spent_usd = total_cost_usd(agent).or(session_cost).map(|total| {
        ledger.as_ref().map_or_else(
            || BudgetLedger::new(spec).spend_usd(total),
            |ledger| ledger.spend_usd(total),
        )
    });
    AgentBudgetSpend {
        cap: Some(BudgetSpec {
            cap_usd,
            window: spec.window,
        }),
        spent_usd,
    }
}

/// Pure budget decision plus day/waiver bookkeeping. The caller owns IO.
fn evaluate(
    agent: &AgentState,
    ledger: &mut BudgetLedger,
    now: Timestamp,
    zone: &TimeZone,
    latest_human_delivery: Option<Timestamp>,
) -> BudgetVerdict {
    let Some(cap_usd) = ledger.effective_cap_usd() else {
        ledger.parked = None;
        return BudgetVerdict::Disabled;
    };
    let total = total_cost_usd(agent).unwrap_or(0.0);
    let spend_usd = match ledger.spec.window {
        // Agent grammar never yields a turn or month cap.
        BudgetWindow::Session | BudgetWindow::Turn | BudgetWindow::Month => total,
        BudgetWindow::Day => {
            let date = now.to_zoned_datetime(zone.clone()).date();
            match ledger.day_baseline.as_mut() {
                Some(baseline) if baseline.date != date => {
                    baseline.date = date;
                    baseline.cost_usd = total;
                    ledger.parked = None;
                    ledger.last_interrupt_at = None;
                    ledger.waived_delivery_at = None;
                }
                None => {
                    ledger.day_baseline = Some(DayBaseline {
                        date,
                        cost_usd: total,
                    });
                }
                Some(_) => {}
            }
            ledger.spend_usd(total)
        }
    };
    if spend_usd < cap_usd {
        ledger.parked = None;
        ledger.last_interrupt_at = None;
        return BudgetVerdict::Under { spend_usd, cap_usd };
    }

    match waiver_step(
        agent,
        ledger.parked.as_ref().map(|park| park.at),
        &mut ledger.waived_delivery_at,
        latest_human_delivery,
    ) {
        WaiverOutcome::Waived => return BudgetVerdict::Waived { spend_usd, cap_usd },
        WaiverOutcome::Consumed => {
            // Move the park past the consumed delivery so that message cannot
            // waive a second turn.
            ledger.parked = Some(BudgetParkStamp {
                at_cost: total,
                at: now,
            });
        }
        WaiverOutcome::Parked => {}
    }

    ledger.parked.get_or_insert(BudgetParkStamp {
        at_cost: total,
        at: now,
    });
    BudgetVerdict::Park { spend_usd, cap_usd }
}

/// Stamp ledger park projections onto every agent in `snapshot` for producer and consumer folds.
/// This reads runtime caches and standing fleet choices without writing either; single-row
/// delivery reads use `project_park` to share the per-row rule without touching
/// `PROJECTED_LEDGERS`.
pub fn project_parks(
    mut deferred: impl FnMut(&AgentState) -> bool,
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    state: Option<&crate::StatePaths>,
    config: &MachineConfig,
) {
    let needed: BTreeSet<_> = snapshot
        .agents
        .iter()
        .map(|agent| budget_ledger_path(runtime, &agent.kind, &agent.agent_id))
        .collect();
    PROJECTED_LEDGERS.with_borrow_mut(|memo| memo.retain(|path, _| needed.contains(path)));
    let now = snapshot.now;
    let zone = config.time_zone();
    let fleet_scope = DailyBudgetScope::Fleet;
    let fleet = fleet_scope.cached_ledger(runtime, state);
    let scope_state = cached_scope_state(runtime);
    let provider =
        crate::agents::spending::cached_provider_spending(&runtime.shared_provider_spending_path());
    let catalog = account_catalog(config);
    let mut accounts = BTreeMap::new();
    for agent in std::sync::Arc::make_mut(&mut snapshot.agents) {
        agent.budget_park = project_row_park(
            agent,
            projected_ledger(runtime, agent, deferred(agent)),
            &scope_state,
            &catalog,
            config,
            now,
            &zone,
            |account_scope| {
                let fleet_park =
                    daily_scope_park(&fleet_scope, &fleet, runtime, config, &provider, now);
                let account = accounts
                    .entry(account_scope.clone())
                    .or_insert_with(|| account_scope.cached_ledger(runtime, state));
                let account_park =
                    daily_scope_park(account_scope, account, runtime, config, &provider, now);
                [fleet_park, account_park]
            },
        );
    }
}

/// Project one agent row's displayed budget park straight from disk by the same per-row rule
/// [`project_parks`] applies, without consulting or pruning `PROJECTED_LEDGERS` or the sidebar's
/// thread-local parse caches. Missing or unparked ledgers return `None`.
pub(crate) fn project_park(
    agent: &AgentState,
    runtime: &RuntimePaths,
    state: Option<&crate::StatePaths>,
    config: &MachineConfig,
    now: Timestamp,
) -> Option<BudgetPark> {
    let zone = config.time_zone();
    let scope_state = read_scope_state(runtime);
    let catalog = account_catalog(config);
    project_row_park(
        agent,
        read_ledger(runtime, &agent.kind, &agent.agent_id),
        &scope_state,
        &catalog,
        config,
        now,
        &zone,
        |account_scope| {
            let fleet_scope = DailyBudgetScope::Fleet;
            let fleet = fleet_scope.read_ledger(runtime, state);
            let account = account_scope.read_ledger(runtime, state);
            let provider = if fleet.parked.is_some() || account.parked.is_some() {
                crate::agents::spending::read_provider_spending_cache(
                    &runtime.shared_provider_spending_path(),
                )
            } else {
                Default::default()
            };
            [
                daily_scope_park(&fleet_scope, &fleet, runtime, config, &provider, now),
                daily_scope_park(account_scope, &account, runtime, config, &provider, now),
            ]
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "one shared per-row projection rule for snapshot and single-row callers"
)]
fn project_row_park(
    agent: &AgentState,
    raw_agent_ledger: Option<BudgetLedger>,
    scope_state: &BudgetScopeState,
    catalog: &LoginCatalog,
    config: &MachineConfig,
    now: Timestamp,
    zone: &TimeZone,
    daily_parks: impl FnOnce(&DailyBudgetScope) -> [Option<BudgetPark>; 2],
) -> Option<BudgetPark> {
    let agent_park = ledger_for_projection(agent, raw_agent_ledger)
        .and_then(|ledger| agent_scope_park(agent, &ledger, now, zone));
    let turn_park = config.harness.turn_budget.and_then(|cap| {
        turn_scope_park(
            agent,
            scope_state.turn.get(&scope_agent_key(agent))?,
            cap.as_usd(),
        )
    });
    let mut parks = [agent_park, turn_park, None, None];
    if !active_scope_waiver(agent, scope_state)
        && pause_applies(agent, scope_interrupted(scope_state, agent))
    {
        let account_scope = DailyBudgetScope::account(catalog, &agent.login_key());
        let [fleet_park, account_park] = daily_parks(&account_scope);
        parks[2] = fleet_park;
        parks[3] = account_park;
    }
    let reset = parks
        .iter()
        .flatten()
        .filter_map(|park| Some((park.resets_at?, park.window)))
        .max_by_key(|(at, _)| *at);
    let mut park = parks.into_iter().flatten().next()?;
    if park.resets_at.is_some()
        && let Some((at, window)) = reset
    {
        park.resets_at = Some(at);
        park.reset_window = (window != park.window).then_some(window);
    }
    Some(park)
}

fn turn_scope_park(agent: &AgentState, entry: &TurnScopeEntry, cap_usd: f64) -> Option<BudgetPark> {
    let parked = entry.parked.as_ref()?;
    if Some(entry.turn_started_at) != agent.turn_started_at
        || !pause_applies(agent, entry.last_interrupt_at.is_some())
    {
        return None;
    }
    let total = total_cost_usd(agent).unwrap_or(parked.at_cost);
    Some(BudgetPark {
        cap_usd,
        spend_usd: (total - entry.baseline_cost_usd).max(0.0),
        window: BudgetWindow::Turn,
        at: parked.at,
        scope: BudgetScope::Turn,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    })
}

fn agent_scope_park(
    agent: &AgentState,
    ledger: &BudgetLedger,
    now: Timestamp,
    zone: &TimeZone,
) -> Option<BudgetPark> {
    let parked = ledger.parked.as_ref()?;
    let cap_usd = ledger.effective_cap_usd()?;
    if active_waiver(agent, ledger.waived_delivery_at)
        || !pause_applies(agent, ledger.last_interrupt_at.is_some())
    {
        return None;
    }
    let total = total_cost_usd(agent).unwrap_or(parked.at_cost);
    Some(BudgetPark {
        cap_usd,
        spend_usd: ledger.spend_usd(total),
        window: ledger.spec.window,
        at: parked.at,
        scope: BudgetScope::Agent,
        account_kind: None,
        // Agent grammar never yields Turn or Month; only Day has a reset.
        resets_at: (ledger.spec.window == BudgetWindow::Day)
            .then(|| ledger_day_reset(ledger, now, zone))
            .flatten(),
        reset_window: None,
    })
}

fn daily_scope_park(
    scope: &DailyBudgetScope,
    ledger: &DailyBudgetLedger,
    runtime: &RuntimePaths,
    config: &MachineConfig,
    provider: &crate::agents::spending::ProviderSpendingCache,
    now: Timestamp,
) -> Option<BudgetPark> {
    let parked = ledger.parked.as_ref()?;
    let cap = scope.effective_cap(ledger, config, runtime)?;
    let spend = scope.spend_usd(runtime, config, now, Some(provider), cap.window);
    let resets_at = park_reset_at(cap.window, parked.at, &config.time_zone());
    if matches!(scope, DailyBudgetScope::Account(_))
        && resets_at.is_some_and(|reset| now < reset)
        && spend.is_some_and(|spend| spend < cap.cap_usd)
    {
        return None;
    }
    let spend_usd = spend.map_or(parked.at_cost, |spend| spend.max(parked.at_cost));
    let (park_scope, account_kind) = match scope {
        DailyBudgetScope::Fleet => (BudgetScope::Fleet, None),
        DailyBudgetScope::Account(key) => (BudgetScope::Account, Some(key.kind.clone())),
    };
    Some(BudgetPark {
        cap_usd: cap.cap_usd,
        spend_usd,
        window: cap.window,
        at: parked.at,
        scope: park_scope,
        account_kind,
        resets_at,
        reset_window: None,
    })
}

/// Producer-side enforcement. Ledger files are cache-class durability; pane
/// interruption and run-store writes stay in the hidden CLI helper.
/// The account ledger is machine-shared, so the first room to evaluate rewrites
/// the park every room projects: a change to when a park fires or clears is
/// tested with two rooms on one ledger, one room's enforce running between the
/// other room's passes.
pub(crate) fn enforce(
    mut deferred: impl FnMut(&AgentState) -> bool,
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    store: Option<&Store>,
    config: &MachineConfig,
    fleet_day_spend: Option<(f64, u64)>,
) {
    let now = snapshot.now;
    let zone = config.time_zone();
    let human_deliveries = delivered_human_messages(store);
    let day_cutoff = local_day_cutoff_secs(now, &zone);
    let scopes = evaluate_scopes(
        snapshot,
        runtime,
        store.map(Store::paths),
        config,
        now,
        day_cutoff,
        fleet_day_spend,
    );
    let mut scope_state = (*cached_scope_state(runtime)).clone();
    let scope_before = scope_state.clone();
    if config.harness.turn_budget.is_none() {
        scope_state.turn.clear();
    }
    {
        let mut ctx = EnforceCtx {
            config,
            runtime,
            snapshot,
            now,
            zone: &zone,
            human_deliveries: &human_deliveries,
            scopes: &scopes,
            scope_state: &mut scope_state,
        };
        for agent in snapshot
            .agents
            .iter()
            .filter(|agent| !agent.is_provider_subagent())
        {
            if deferred(agent) {
                continue;
            }
            enforce_agent(agent, &mut ctx);
        }
    }

    for daily in scopes.daily {
        if daily.ledger.parked != daily.parked_before
            && let Err(err) = daily.scope.merge_park(runtime, daily.ledger.parked.clone())
        {
            warn_write(&format!("{} budget ledger", daily.scope.label()), err);
        }
    }
    if scope_state != scope_before
        && let Err(err) = write_scope_state(runtime, &scope_state)
    {
        warn_write("budget scope state", err);
    }
}

struct DailyScopeVerdict {
    scope: DailyBudgetScope,
    window: BudgetWindow,
    ledger: DailyBudgetLedger,
    parked_before: Option<BudgetParkStamp>,
    verdict: BudgetVerdict,
}

struct ScopeVerdicts {
    daily: Vec<DailyScopeVerdict>,
    catalog: LoginCatalog,
}

fn evaluate_scopes(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    state: Option<&crate::StatePaths>,
    config: &MachineConfig,
    now: Timestamp,
    day_cutoff: Option<u64>,
    fleet_day_spend: Option<(f64, u64)>,
) -> ScopeVerdicts {
    let in_current_window = |parked: &BudgetParkStamp, window| {
        window_cutoff_secs(window, now, &config.time_zone())
            .is_none_or(|cutoff| parked.at.as_second() >= cutoff as i64)
    };
    let fleet_spend = match fleet_day_spend {
        Some((usd, epoch)) if Some(epoch) == day_cutoff => usd,
        _ => current_workspace_day(runtime, day_cutoff).unwrap_or_default(),
    };
    let fleet_scope = DailyBudgetScope::Fleet;
    let mut fleet = fleet_scope.cached_ledger(runtime, state);
    let fleet_parked_before = fleet.parked.clone();
    fleet.parked = fleet
        .parked
        .filter(|park| in_current_window(park, BudgetWindow::Day));
    let fleet_cap = fleet_scope.effective_cap(&fleet, config, runtime);
    let fleet_verdict = evaluate_daily_scope(
        &mut fleet.parked,
        fleet_cap.map(|cap| cap.cap_usd),
        fleet_spend,
        now,
    );

    let provider =
        crate::agents::spending::cached_provider_spending(&runtime.shared_provider_spending_path());
    let catalog = account_catalog(config);
    let account_scopes = snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .map(|agent| DailyBudgetScope::account(&catalog, &agent.login_key()))
        .collect::<BTreeSet<_>>();
    let mut daily = vec![DailyScopeVerdict {
        scope: fleet_scope,
        window: BudgetWindow::Day,
        ledger: fleet,
        parked_before: fleet_parked_before,
        verdict: fleet_verdict,
    }];
    for scope in account_scopes {
        let mut ledger = scope.cached_ledger(runtime, state);
        let parked_before = ledger.parked.clone();
        let cap = scope.effective_cap(&ledger, config, runtime);
        let window = cap.map_or(BudgetWindow::Day, |cap| cap.window);
        ledger.parked = ledger.parked.filter(|park| in_current_window(park, window));
        let spend = scope
            .spend_usd(runtime, config, now, Some(&provider), window)
            .unwrap_or_default();
        let verdict =
            evaluate_daily_scope(&mut ledger.parked, cap.map(|cap| cap.cap_usd), spend, now);
        daily.push(DailyScopeVerdict {
            scope,
            window,
            ledger,
            parked_before,
            verdict,
        });
    }

    ScopeVerdicts { daily, catalog }
}

struct EnforceCtx<'a> {
    config: &'a MachineConfig,
    runtime: &'a RuntimePaths,
    snapshot: &'a SidebarSnapshot,
    now: Timestamp,
    zone: &'a TimeZone,
    human_deliveries: &'a [Arc<MessageRecord>],
    scopes: &'a ScopeVerdicts,
    scope_state: &'a mut BudgetScopeState,
}

fn enforce_agent(agent: &AgentState, ctx: &mut EnforceCtx<'_>) {
    if agent.agent_id.is_empty() || agent.agent_id.is_provisional() {
        return;
    }
    let mut ledger = ledger_for_projection(
        agent,
        cached_ledger(ctx.runtime, &agent.kind, &agent.agent_id),
    );
    let mut before = ledger.clone();
    let latest_delivery = ctx
        .human_deliveries
        .iter()
        .filter(|message| message.same_agent_card(agent))
        .filter_map(|message| message.delivered_at)
        .max();
    let mut verdict = ledger.as_mut().map_or(BudgetVerdict::Disabled, |ledger| {
        evaluate(agent, ledger, ctx.now, ctx.zone, latest_delivery)
    });
    let key = scope_agent_key(agent);
    let mut turn_entry = ctx.scope_state.turn.remove(&key);
    let turn_verdict = ctx
        .config
        .harness
        .turn_budget
        .map_or(BudgetVerdict::Disabled, |cap| {
            evaluate_turn_scope(agent, &mut turn_entry, cap.as_usd(), ctx.now)
        });
    if let Some(turn_entry) = turn_entry {
        ctx.scope_state.turn.insert(key, turn_entry);
    }
    let scope_verdict = evaluate_scope_waiver(
        agent,
        binding_scope_park(ctx.scopes, &agent.login_key()),
        latest_delivery,
        ctx.scope_state,
        ctx.now,
    );
    let mut classification = classify_parks(&verdict, &turn_verdict, scope_verdict);
    if ledger != before || park_interrupt_due(agent, &ledger, classification, ctx) {
        // A no-op can reuse the parse; a write or interrupt must use fresh bytes.
        ledger = ledger_for_agent(ctx.runtime, agent);
        before = ledger.clone();
        verdict = ledger.as_mut().map_or(BudgetVerdict::Disabled, |ledger| {
            evaluate(agent, ledger, ctx.now, ctx.zone, latest_delivery)
        });
        classification = classify_parks(&verdict, &turn_verdict, scope_verdict);
    }
    apply_enforcement_effects(agent, &mut ledger, classification, ctx);
    if ledger != before
        && let Some(ledger) = ledger.as_ref()
        && let Err(err) = write_ledger(ctx.runtime, &agent.kind, &agent.agent_id, ledger)
    {
        warn_write("agent budget ledger", err);
    }
}

#[derive(Clone, Copy)]
struct ParkClassification {
    agent_parked: bool,
    turn_parked: bool,
    scope_parked: bool,
    all_under: bool,
}

fn classify_parks(
    verdict: &BudgetVerdict,
    turn_verdict: &BudgetVerdict,
    scope_verdict: ScopeAgentVerdict,
) -> ParkClassification {
    ParkClassification {
        agent_parked: matches!(verdict, BudgetVerdict::Park { .. }),
        turn_parked: matches!(turn_verdict, BudgetVerdict::Park { .. }),
        scope_parked: scope_verdict == ScopeAgentVerdict::Park,
        all_under: matches!(
            verdict,
            BudgetVerdict::Under { .. } | BudgetVerdict::Disabled
        ) && matches!(
            turn_verdict,
            BudgetVerdict::Under { .. } | BudgetVerdict::Disabled
        ) && scope_verdict == ScopeAgentVerdict::Under,
    }
}

fn apply_enforcement_effects(
    agent: &AgentState,
    ledger: &mut Option<BudgetLedger>,
    classification: ParkClassification,
    ctx: &mut EnforceCtx<'_>,
) {
    if classification.all_under {
        crate::harness::auto_continue::clear_budget_park(ctx.runtime, &agent.kind, &agent.agent_id);
        return;
    }
    if !classification.agent_parked && !classification.turn_parked && !classification.scope_parked {
        return;
    }
    update_auto_continue(agent, ledger.as_ref(), classification, ctx);
    interrupt_parked_agent(agent, ledger, classification, ctx);
}

fn update_auto_continue(
    agent: &AgentState,
    ledger: Option<&BudgetLedger>,
    classification: ParkClassification,
    ctx: &EnforceCtx<'_>,
) {
    let daily_park = classification.scope_parked
        || (classification.agent_parked
            && ledger.is_some_and(|ledger| ledger.spec.window == BudgetWindow::Day));
    let interrupted = (classification.agent_parked
        && ledger.is_some_and(|ledger| ledger.last_interrupt_at.is_some()))
        || (classification.scope_parked && scope_interrupted(ctx.scope_state, agent));
    if daily_park && pause_applies(agent, interrupted) {
        let account = DailyBudgetScope::account(&ctx.scopes.catalog, &agent.login_key());
        let scope_resets = ctx
            .scopes
            .daily
            .iter()
            .filter(|daily| {
                classification.scope_parked
                    && (daily.scope == DailyBudgetScope::Fleet || daily.scope == account)
                    && matches!(daily.verdict, BudgetVerdict::Park { .. })
            })
            .filter_map(|daily| {
                let stamp = daily.ledger.parked.as_ref()?.at;
                let deadline = park_reset_at(daily.window, stamp, ctx.zone)?;
                Some((deadline, daily.window))
            });
        let agent_reset = ledger
            .filter(|ledger| classification.agent_parked && ledger.spec.window == BudgetWindow::Day)
            .and_then(|ledger| ledger_day_reset(ledger, ctx.now, ctx.zone))
            .map(|at| (at, BudgetWindow::Day));
        if let Some((deadline, window)) = agent_reset
            .into_iter()
            .chain(scope_resets)
            .max_by_key(|(at, _)| *at)
        {
            crate::harness::auto_continue::arm_budget_park(
                ctx.runtime,
                &agent.kind,
                &agent.agent_id,
                deadline,
                agent.last_activity,
                window,
            );
        }
    } else {
        crate::harness::auto_continue::clear_budget_park(ctx.runtime, &agent.kind, &agent.agent_id);
    }
}

fn interrupt_parked_agent(
    agent: &AgentState,
    ledger: &mut Option<BudgetLedger>,
    classification: ParkClassification,
    ctx: &mut EnforceCtx<'_>,
) {
    if !park_interrupt_due(agent, ledger, classification, ctx) {
        return;
    }
    let Some(pane_id) = ctx.snapshot.live_agent_pane(&agent.kind, &agent.agent_id) else {
        return;
    };

    // A supervised run records this agent's own cost. The broader
    // fleet/account figure only decides why the pane is stopped.
    let at_cost = total_cost_usd(agent);
    if let Some(ledger) = ledger.as_ref()
        && let Err(err) = write_ledger(ctx.runtime, &agent.kind, &agent.agent_id, ledger)
    {
        warn_write("agent budget ledger", err);
    }
    let key = scope_agent_key(agent);
    if spawn_budget_park(ctx.runtime, agent, &pane_id, at_cost) {
        if classification.agent_parked
            && let Some(ledger) = ledger.as_mut()
        {
            ledger.last_interrupt_at = Some(ctx.now);
        }
        if classification.turn_parked
            && let Some(entry) = ctx.scope_state.turn.get_mut(&key)
        {
            entry.last_interrupt_at = Some(ctx.now);
        }
        if classification.scope_parked {
            ctx.scope_state.last_interrupt_at.insert(key, ctx.now);
        }
    }
}

fn park_interrupt_due(
    agent: &AgentState,
    ledger: &Option<BudgetLedger>,
    classification: ParkClassification,
    ctx: &EnforceCtx<'_>,
) -> bool {
    if !classification.agent_parked && !classification.turn_parked && !classification.scope_parked {
        return false;
    }
    let key = scope_agent_key(agent);
    let agent_interrupt = classification
        .agent_parked
        .then(|| ledger.as_ref().and_then(|ledger| ledger.last_interrupt_at))
        .flatten();
    let scope_interrupt = classification
        .scope_parked
        .then(|| ctx.scope_state.last_interrupt_at.get(&key).copied())
        .flatten();
    let turn_interrupt = classification
        .turn_parked
        .then(|| {
            ctx.scope_state
                .turn
                .get(&key)
                .and_then(|entry| entry.last_interrupt_at)
        })
        .flatten();
    let last_interrupt = [agent_interrupt, turn_interrupt, scope_interrupt]
        .into_iter()
        .flatten()
        .max();
    agent.status == AgentStatus::Running
        && !agent.is_hibernating()
        && interrupt_due(last_interrupt, ctx.now)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeAgentVerdict {
    Under,
    Park,
    Waived,
}

fn evaluate_turn_scope(
    agent: &AgentState,
    entry: &mut Option<TurnScopeEntry>,
    cap_usd: f64,
    now: Timestamp,
) -> BudgetVerdict {
    let Some(turn_started_at) = agent.turn_started_at else {
        *entry = None;
        return BudgetVerdict::Under {
            spend_usd: 0.0,
            cap_usd,
        };
    };
    let total = total_cost_usd(agent).unwrap_or(0.0);
    let entry = match entry {
        Some(entry) if entry.turn_started_at == turn_started_at => entry,
        entry => entry.insert(TurnScopeEntry {
            turn_started_at,
            baseline_cost_usd: total,
            parked: None,
            last_interrupt_at: None,
        }),
    };
    let spend_usd = (total - entry.baseline_cost_usd).max(0.0);
    if spend_usd < cap_usd {
        entry.parked = None;
        entry.last_interrupt_at = None;
        return BudgetVerdict::Under { spend_usd, cap_usd };
    }
    entry.parked.get_or_insert(BudgetParkStamp {
        at_cost: total,
        at: now,
    });
    BudgetVerdict::Park { spend_usd, cap_usd }
}

fn evaluate_daily_scope(
    parked: &mut Option<BudgetParkStamp>,
    cap_usd: Option<f64>,
    spend_usd: f64,
    now: Timestamp,
) -> BudgetVerdict {
    let Some(cap_usd) = cap_usd else {
        *parked = None;
        return BudgetVerdict::Disabled;
    };
    if spend_usd < cap_usd {
        *parked = None;
        return BudgetVerdict::Under { spend_usd, cap_usd };
    }
    parked.get_or_insert(BudgetParkStamp {
        at_cost: spend_usd,
        at: now,
    });
    BudgetVerdict::Park { spend_usd, cap_usd }
}

fn evaluate_scope_waiver(
    agent: &AgentState,
    parked_at: Option<Timestamp>,
    latest_delivery: Option<Timestamp>,
    state: &mut BudgetScopeState,
    now: Timestamp,
) -> ScopeAgentVerdict {
    let key = scope_agent_key(agent);
    let Some(parked_at) = parked_at else {
        state.waivers.remove(&key);
        state.parked_at.remove(&key);
        state.last_interrupt_at.remove(&key);
        return ScopeAgentVerdict::Under;
    };
    let threshold = *state
        .parked_at
        .entry(key.clone())
        .and_modify(|threshold| *threshold = (*threshold).max(parked_at))
        .or_insert(parked_at);
    let mut waived = state.waivers.get(&key).copied();
    let outcome = waiver_step(agent, Some(threshold), &mut waived, latest_delivery);
    match waived {
        Some(waived) => {
            state.waivers.insert(key.clone(), waived);
        }
        None => {
            state.waivers.remove(&key);
        }
    }
    match outcome {
        WaiverOutcome::Waived => ScopeAgentVerdict::Waived,
        WaiverOutcome::Consumed => {
            state.parked_at.insert(key, now);
            ScopeAgentVerdict::Park
        }
        WaiverOutcome::Parked => ScopeAgentVerdict::Park,
    }
}

fn binding_scope_park(scopes: &ScopeVerdicts, key: &LoginKey) -> Option<Timestamp> {
    let account = DailyBudgetScope::account(&scopes.catalog, key);
    scopes.daily.iter().find_map(|daily| {
        let applies = matches!(daily.scope, DailyBudgetScope::Fleet) || daily.scope == account;
        (applies && matches!(daily.verdict, BudgetVerdict::Park { .. }))
            .then(|| daily.ledger.parked.as_ref().map(|park| park.at))
            .flatten()
    })
}

fn active_waiver(agent: &AgentState, waived: Option<Timestamp>) -> bool {
    waived.is_some_and(|waived| {
        agent.status == AgentStatus::Running
            && agent
                .turn_started_at
                .is_some_and(|started| started >= waived)
    })
}

/// A binding budget park affects a live turn or one this park interrupted.
/// Waiting agents keep their ask visible until its answered turn runs again.
fn pause_applies(agent: &AgentState, interrupted: bool) -> bool {
    agent.status == AgentStatus::Running || (interrupted && agent.status != AgentStatus::Waiting)
}

/// Whether this room interrupted the agent for the binding fleet/account park.
pub fn scope_interrupted(state: &BudgetScopeState, agent: &AgentState) -> bool {
    state
        .last_interrupt_at
        .contains_key(&scope_agent_key(agent))
}

fn active_scope_waiver(agent: &AgentState, state: &BudgetScopeState) -> bool {
    active_waiver(agent, state.waivers.get(&scope_agent_key(agent)).copied())
}

fn scope_agent_key(agent: &AgentState) -> String {
    format!("{}:{}", agent.kind, agent.agent_id)
}

fn warn_write(label: &str, err: impl std::error::Error + 'static) {
    tracing::warn!(
        tags.operation = "budget.write_ledger",
        error = &err as &dyn std::error::Error,
        "failed to write {label}",
    );
}

fn ledger_for_agent(runtime: &RuntimePaths, agent: &AgentState) -> Option<BudgetLedger> {
    ledger_for_projection(agent, read_ledger(runtime, &agent.kind, &agent.agent_id))
}

fn ledger_for_projection(agent: &AgentState, raw: Option<BudgetLedger>) -> Option<BudgetLedger> {
    if let Some(mut ledger) = raw {
        if let Some(spec) = agent.budget.as_deref().and_then(|raw| raw.parse().ok())
            && ledger.spec != spec
            && ledger.raised_cap_usd.is_none()
            && !ledger.disabled
        {
            ledger.spec = spec;
        }
        return Some(ledger);
    }
    let spec = agent.budget.as_deref()?.parse().ok()?;
    Some(BudgetLedger::new(spec))
}

thread_local! {
    static PROJECTED_LEDGERS: RefCell<BTreeMap<PathBuf, Option<BudgetLedger>>> = RefCell::default();
    static PARSED_LEDGERS: KeyedParseCache<BudgetLedger> = KeyedParseCache::default();
    static PARSED_DAILY_LEDGERS: KeyedParseCache<DailyBudgetLedger> = KeyedParseCache::default();
    static PARSED_FLEET_PARK: KeyedParseCache<Option<BudgetParkStamp>> = KeyedParseCache::default();
    static PARSED_SCOPE_STATE: KeyedParseCache<BudgetScopeState> = KeyedParseCache::default();
}

fn cached_ledger(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Option<BudgetLedger> {
    PARSED_LEDGERS.with(|cache| {
        cache
            .read_json(&budget_ledger_path(runtime, kind, agent_id))
            .ok()
            .flatten()
            .as_deref()
            .cloned()
    })
}

fn cached_scope_state(runtime: &RuntimePaths) -> Arc<BudgetScopeState> {
    PARSED_SCOPE_STATE.with(|cache| {
        cache
            .read_json(&scope_state_path(runtime))
            .ok()
            .flatten()
            .unwrap_or_default()
    })
}

fn projected_ledger(
    runtime: &RuntimePaths,
    agent: &AgentState,
    deferred: bool,
) -> Option<BudgetLedger> {
    let path = budget_ledger_path(runtime, &agent.kind, &agent.agent_id);
    PROJECTED_LEDGERS.with_borrow_mut(|memo| {
        if deferred {
            return memo.get(&path).cloned().flatten();
        }
        let raw = cached_ledger(runtime, &agent.kind, &agent.agent_id);
        memo.insert(path, raw.clone());
        raw
    })
}

fn delivered_human_messages(store: Option<&Store>) -> Vec<Arc<MessageRecord>> {
    let Some(store) = store else {
        return Vec::new();
    };
    crate::store::message::cached_messages(store.paths(), true)
        .into_iter()
        .filter(|message| is_budget_waiving_delivery(message))
        .collect()
}

fn is_budget_waiving_delivery(message: &MessageRecord) -> bool {
    // Only attributed interactive human input waives a cap. System nudges and
    // deliberately unattributed `--no-from` sends never do, regardless of gate.
    message.status == MessageStatus::Delivered
        && matches!(message.sender, MessageSender::Human)
        && !message.automated
        && message.gate != DeliveryGate::Resume
}

fn interrupt_due(last: Option<Timestamp>, now: Timestamp) -> bool {
    last.is_none_or(|last| now.as_second() - last.as_second() >= INTERRUPT_RETRY_SECS)
}

fn park_reset_at(window: BudgetWindow, parked_at: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    match window {
        BudgetWindow::Day => parked_at
            .to_zoned_datetime(zone.clone())
            .tomorrow()
            .ok()?
            .start_of_day()
            .ok()
            .map(|zoned| zoned.timestamp()),
        BudgetWindow::Month => {
            let start = crate::agents::spending::utc_month_start_secs(
                parked_at.as_second().try_into().ok()?,
            )?;
            Timestamp::from_second(start as i64)
                .ok()?
                .to_zoned_datetime(TimeZone::UTC)
                .checked_add(jiff::Span::new().months(1))
                .ok()
                .map(|zoned| zoned.timestamp())
        }
        BudgetWindow::Session | BudgetWindow::Turn => None,
    }
}

fn local_day_start(now: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    now.to_zoned_datetime(zone.clone())
        .start_of_day()
        .ok()
        .map(|zoned| zoned.timestamp())
}

fn local_day_cutoff_secs(now: Timestamp, zone: &TimeZone) -> Option<u64> {
    local_day_start(now, zone).map(|stamp| stamp.as_second().max(0) as u64)
}

fn window_cutoff_secs(window: BudgetWindow, now: Timestamp, zone: &TimeZone) -> Option<u64> {
    match window {
        BudgetWindow::Day => local_day_cutoff_secs(now, zone),
        BudgetWindow::Month => {
            crate::agents::spending::utc_month_start_secs(now.as_second().try_into().ok()?)
        }
        BudgetWindow::Session | BudgetWindow::Turn => None,
    }
}

/// The catalog account scopes are pooled by; an account config that does not
/// load leaves every login its own pool.
fn account_catalog(config: &MachineConfig) -> LoginCatalog {
    LoginCatalog::from_config(&config.accounts).unwrap_or_default()
}

fn login_day_usd(
    provider: &crate::agents::spending::ProviderSpendingCache,
    cutoff_secs: Option<u64>,
    key: &LoginKey,
) -> Option<f64> {
    (Some(provider.day_cutoff_secs) == cutoff_secs)
        .then(|| provider.day_by_login.get(key).map(|day| day.usd))
        .flatten()
}

fn current_workspace_day(runtime: &RuntimePaths, cutoff: Option<u64>) -> Option<f64> {
    let cutoff = cutoff?;
    current_workspace_day_cache(runtime, cutoff).map(|cache| cache.day.usd)
}

fn current_workspace_day_cache(
    runtime: &RuntimePaths,
    cutoff: u64,
) -> Option<crate::agents::spending::WorkspaceSpendingCache> {
    runtime
        .workspace_spending_files()
        .into_iter()
        .map(|path| crate::agents::spending::read_workspace_spending_cache(&path))
        .filter(|cache| cache.is_current_version() && cache.day_cutoff_secs == cutoff)
        .max_by_key(|cache| cache.refreshed_at_ms)
}

pub fn workspace_day_cache(
    runtime: &RuntimePaths,
    config: &MachineConfig,
    now: Timestamp,
) -> crate::agents::spending::WorkspaceSpendingCache {
    let cutoff = local_day_cutoff_secs(now, &config.time_zone()).unwrap_or_default();
    current_workspace_day_cache(runtime, cutoff).unwrap_or_default()
}

/// Attach daily-cap summaries after the spending overlay has stamped the
/// room's live local-day figure.
pub(crate) fn project_budget_views(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    state: Option<&crate::StatePaths>,
    config: &MachineConfig,
    provider: &crate::agents::spending::ProviderSpendingCache,
    logins: &RoomLoginSet,
) {
    let now = snapshot.now;
    let fleet_scope = DailyBudgetScope::Fleet;
    let fleet = fleet_scope.cached_ledger(runtime, state);
    snapshot.fleet_budget = fleet_scope
        .effective_cap_usd(&fleet, config, runtime)
        .map(|cap_usd| {
            let spend_usd = snapshot.fleet_day_spend_usd.unwrap_or_default();
            crate::store::snapshot::DailyBudgetView {
                cap_usd,
                spend_usd,
                parked: fleet.parked.is_some() && spend_usd >= cap_usd,
            }
        });
    let in_use = logins.keys_in_use();
    let catalog = account_catalog(config);
    for panel in &mut snapshot.providers {
        panel.for_each_credential_mut(|panel| {
            panel.day_budget = None;
            panel.month_budget = None;
        });
        let key = panel.login_key();
        if !in_use.contains(&key) {
            continue;
        }
        let scope = DailyBudgetScope::account(&catalog, &key);
        let ledger = scope.cached_ledger(runtime, state);
        let Some(cap) = scope.effective_cap(&ledger, config, runtime) else {
            continue;
        };
        let spend = scope.spend_usd(runtime, config, now, Some(provider), cap.window);
        let spend_usd = spend.unwrap_or_default();
        let view = crate::store::snapshot::DailyBudgetView {
            cap_usd: cap.cap_usd,
            spend_usd,
            parked: ledger.parked.is_some() && spend_usd >= cap.cap_usd,
        };
        panel.for_each_credential_mut(|panel| match cap.window {
            BudgetWindow::Day => panel.day_budget = Some(view),
            BudgetWindow::Month => {
                panel.month_budget = Some(view);
                if panel.is_api_key() {
                    panel.extra_credits = Some(crate::agents::ExtraCredits::known(
                        spend,
                        None,
                        Some(cap.cap_usd),
                    ));
                }
            }
            BudgetWindow::Session | BudgetWindow::Turn => {}
        });
    }
}

/// Fail-fast guard for programmatic work. Interactive launches remain allowed;
/// a delivered human message can waive their next parked turn.
pub fn scope_gate(
    runtime: &RuntimePaths,
    state: &crate::StatePaths,
    login: Option<&LoginKey>,
    config: &MachineConfig,
    now: Timestamp,
) -> Option<String> {
    let provider = crate::agents::spending::read_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
    );
    let catalog = account_catalog(config);
    std::iter::once(DailyBudgetScope::Fleet)
        .chain(login.map(|login| DailyBudgetScope::account(&catalog, login)))
        .find_map(|scope| {
            scope
                .exhausted(runtime, state, config, now, &provider)
                .map(|(spend, cap)| scope.exhausted_reason(spend, cap))
        })
}

impl DailyBudgetScope {
    pub(crate) fn exhausted(
        &self,
        runtime: &RuntimePaths,
        state: &crate::StatePaths,
        config: &MachineConfig,
        now: Timestamp,
        provider: &crate::agents::spending::ProviderSpendingCache,
    ) -> Option<(f64, BudgetSpec)> {
        let zone = config.time_zone();
        let ledger = self.read_ledger(runtime, Some(state));
        let cap = self.effective_cap(&ledger, config, runtime)?;
        let cutoff = window_cutoff_secs(cap.window, now, &zone)?;
        let mut spend = self
            .spend_usd(runtime, config, now, Some(provider), cap.window)
            .unwrap_or_default();
        if let Some(parked) = ledger
            .parked
            .as_ref()
            .filter(|parked| parked.at.as_second() >= cutoff as i64)
        {
            spend = spend.max(parked.at_cost);
        }
        (spend >= cap.cap_usd).then_some((spend, cap))
    }
}

fn ledger_day_reset(ledger: &BudgetLedger, now: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    let date = ledger
        .day_baseline
        .as_ref()
        .map(|baseline| baseline.date)
        .unwrap_or_else(|| now.to_zoned_datetime(zone.clone()).date());
    date.tomorrow()
        .ok()?
        .at(0, 0, 0, 0)
        .to_zoned_datetime(zone.clone())
        .ok()
        .map(|zoned| zoned.timestamp())
}

fn spawn_budget_park(
    runtime: &RuntimePaths,
    agent: &AgentState,
    pane_id: &PaneId,
    at_cost: Option<f64>,
) -> bool {
    let request = BudgetParkRequest {
        workspace_id: runtime.workspace_id.clone(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane_id.clone(),
        at_cost,
    };
    let args = crate::child_process::agent_helper_argv("budget-park", &request);
    if let Err(err) = crate::child_process::spawn_detached_rimz(runtime, args, "agent-budget-park")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            kind = %agent.kind,
            agent_id = %agent.agent_id,
            tags.operation = "budget.spawn_park",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn agent budget park",
        );
        return false;
    }
    true
}

fn budget_ledger_path(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> PathBuf {
    runtime.lane_path(format!(
        "budget.{}.json",
        crate::store::sidecar::digest(kind.as_str(), agent_id.as_str())
    ))
}

pub fn read_ledger(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> Option<BudgetLedger> {
    let bytes = std::fs::read(budget_ledger_path(runtime, kind, agent_id)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_ledger(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    ledger: &BudgetLedger,
) -> crate::disk::atomic::Result<()> {
    let path = budget_ledger_path(runtime, kind, agent_id);
    write_temp_then_rename_cache(&path, ledger)
}

/// Drop a runtime agent cap that has no launch specification to restore.
pub fn remove_ledger(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> std::io::Result<()> {
    match std::fs::remove_file(budget_ledger_path(runtime, kind, agent_id)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn account_ledger_component(key: &LoginKey) -> String {
    if key
        .kind
        .as_str()
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        key.to_string()
    } else {
        let mut hasher = Sha256::new();
        hasher.update(key.kind.as_str().as_bytes());
        format!(
            "kind-{}@{}",
            &hex::encode(hasher.finalize())[..16],
            key.name
        )
    }
}

struct ScopeLedgerFile {
    path: PathBuf,
    lock_path: PathBuf,
}

impl ScopeLedgerFile {
    fn read<T: DeserializeOwned + Default>(&self) -> T {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write<T: Serialize>(&self, value: &T) -> Result<(), ScopeLedgerWriteError> {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&self.lock_path)?;
        self.write_unlocked(value)?;
        Ok(())
    }

    fn merge_park(&self, parked: Option<BudgetParkStamp>) -> Result<(), ScopeLedgerWriteError> {
        let _guard = crate::disk::lock::WorkspaceLock::acquire(&self.lock_path)?;
        let mut current: DailyBudgetLedger = self.read();
        current.parked = parked;
        self.write_unlocked(&current)?;
        Ok(())
    }

    fn write_unlocked<T: Serialize>(&self, value: &T) -> crate::disk::atomic::Result<()> {
        write_temp_then_rename_cache(&self.path, value)
    }
}

fn scope_state_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("budget.scopes.json")
}

pub fn read_scope_state(runtime: &RuntimePaths) -> BudgetScopeState {
    std::fs::read(scope_state_path(runtime))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_scope_state(
    runtime: &RuntimePaths,
    state: &BudgetScopeState,
) -> crate::disk::atomic::Result<()> {
    write_temp_then_rename_cache(&scope_state_path(runtime), state)
}

#[cfg(test)]
mod tests;
