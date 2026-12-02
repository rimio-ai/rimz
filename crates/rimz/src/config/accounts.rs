use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use unicode_width::UnicodeWidthStr;

use crate::agents::BudgetWindow;
use crate::harness::budget::BudgetSpec;
use crate::ids::{AgentKind, LoginKey, LoginName, RoomLogins};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountBudgetConfigError {
    #[error(
        "unknown agent kind in `accounts.budget.{kind}`; remove it because no adapter can publish authoritative account-level dollars"
    )]
    UnknownKind { kind: String },
    #[error(
        "unsupported `accounts.budget.{kind}`; remove it because {kind} has no durable account-spend source with authoritative account-level dollars"
    )]
    Unsupported { kind: String },
    #[error(
        "`accounts.{kind}.{name}.budget` needs `history = \"standalone\"`: a shared account's spend is counted with {kind}@default; use `[accounts.budget].{kind}` for a shared-pool cap"
    )]
    SharedHistory { kind: String, name: LoginName },
}

/// An account dollar cap, measured over a local day or a UTC calendar month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountCap {
    cents: u64,
    window: BudgetWindow,
}

impl AccountCap {
    pub(crate) fn as_usd(self) -> f64 {
        self.cents as f64 / 100.0
    }

    pub fn as_spec(self) -> BudgetSpec {
        BudgetSpec {
            cap_usd: self.as_usd(),
            window: self.window,
        }
    }
}

impl std::str::FromStr for AccountCap {
    type Err = AccountCapParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let raw = raw.trim();
        let (amount, window) = if let Some(amount) = raw.strip_suffix("/day") {
            (amount, BudgetWindow::Day)
        } else if let Some(amount) = raw.strip_suffix("/month") {
            (amount, BudgetWindow::Month)
        } else {
            return Err(AccountCapParseError::WindowRequired(raw.to_owned()));
        };
        let spec = amount
            .parse::<BudgetSpec>()
            .map_err(|_| AccountCapParseError::InvalidAmount(raw.to_owned()))?;
        if spec.window != BudgetWindow::Session {
            return Err(AccountCapParseError::WindowRequired(raw.to_owned()));
        }
        let cents = (spec.cap_usd * 100.0).round();
        if cents > u64::MAX as f64 {
            return Err(AccountCapParseError::TooLarge(raw.to_owned()));
        }
        Ok(Self {
            cents: cents as u64,
            window,
        })
    }
}

impl fmt::Display for AccountCap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dollars = self.cents / 100;
        let cents = self.cents % 100;
        if cents == 0 {
            write!(f, "{dollars}/{}", self.window.label())
        } else {
            write!(f, "{dollars}.{cents:02}/{}", self.window.label())
        }
    }
}

impl Serialize for AccountCap {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for AccountCap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountCapParseError {
    #[error(
        "invalid account budget `{0}`; use a non-negative dollar amount ending in `/day` or `/month`, such as `50/day` or `300/month`"
    )]
    InvalidAmount(String),
    #[error("account budget `{0}` must end in `/day` or `/month`; use `50/day` or `300/month`")]
    WindowRequired(String),
    #[error("account budget `{0}` is too large")]
    TooLarge(String),
}

/// Provider-account enrichment preferences.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct AccountsConfig {
    /// Machine account selections for new rooms, below explicit and project selections.
    #[serde(rename = "use", skip_serializing_if = "BTreeMap::is_empty")]
    pub use_accounts: RoomLogins,
    /// Day or month dollar caps by provider kind, shared across rooms and
    /// applied once per history pool of the kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub budget: BTreeMap<String, AccountCap>,
    /// Display-only monthly USD ceiling by provider kind. It scales the
    /// extra/API usage bar when no provider limit is available; it is not a
    /// provider-enforced spending limit.
    pub usage_limit_usd: BTreeMap<String, UsageLimitUsd>,
    /// Machine-local weekly plan capacity overrides keyed by provider kind then
    /// built-in `plan_key`. Invalid entries warn and are ignored.
    #[serde(default, skip_serializing_if = "AccountCapacityOverrides::is_empty")]
    pub capacity: AccountCapacityOverrides,
    /// Named Claude accounts: each one a standalone `CLAUDE_CONFIG_DIR`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claude: BTreeMap<LoginName, NamedAccount>,
    /// Named Codex accounts: each one a standalone `CODEX_HOME`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub codex: BTreeMap<LoginName, NamedAccount>,
    /// Named Pi accounts: each one a standalone `PI_CODING_AGENT_DIR`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pi: BTreeMap<LoginName, NamedAccount>,
    /// Named Antigravity accounts: each one a provider directory whose login
    /// files (shared) or whole directory (standalone) a launch mounts over agy's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub antigravity: BTreeMap<LoginName, NamedAccount>,
    /// Named Grok accounts: each one a standalone `GROK_HOME` that links
    /// user settings into `~/.grok`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grok: BTreeMap<LoginName, NamedAccount>,
}

/// One declared account of a provider kind. An empty table takes the default
/// home under the RimZ data root. Unknown fields are refused because a mistyped
/// `home` must not silently launch the account into a different home.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NamedAccount {
    /// Display text only; the name remains the account's identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The provider home this account launches into. `None` means the default
    /// location RimZ derives from the kind and the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<PathBuf>,
    /// Absent means shared; only `standalone` is written back.
    #[serde(default, skip_serializing_if = "AccountHistory::is_shared")]
    pub history: AccountHistory,
    /// Overrides the kind cap only when this account has standalone history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<AccountCap>,
}

/// A display label's broken rule, independent of account usability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountLabelError {
    #[error("must not be empty")]
    Empty,
    #[error("must be at most 32 columns wide")]
    TooLong,
    #[error("must not contain control characters")]
    Control,
    #[error("must not have leading or trailing whitespace")]
    Whitespace,
}

impl NamedAccount {
    /// Validate a label on write; readers ignore invalid labels instead.
    pub fn validate_label(label: &str) -> Result<(), AccountLabelError> {
        if label.chars().any(char::is_control) {
            return Err(AccountLabelError::Control);
        }
        let width = UnicodeWidthStr::width(label);
        if width == 0 {
            return Err(AccountLabelError::Empty);
        }
        if width > 32 {
            return Err(AccountLabelError::TooLong);
        }
        if label.trim() != label {
            return Err(AccountLabelError::Whitespace);
        }
        Ok(())
    }
}

/// Whether a named account keeps its provider history to itself.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AccountHistory {
    /// Everything but credentials is the default provider home's: the
    /// account home links there, sessions and transcripts included.
    #[default]
    Shared,
    /// The account home holds its own sessions and transcripts and links
    /// its settings alone.
    Standalone,
}

impl AccountHistory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Standalone => "standalone",
        }
    }

    /// The history mode in effect for a named account of `kind`. Kinds whose
    /// adapter has no shared-history mechanism stay standalone regardless of
    /// the config value.
    pub fn effective_for(self, kind: &AgentKind) -> Self {
        if crate::agents::find_definition(kind.as_str())
            .is_some_and(|adapter| adapter.supports_shared_history())
        {
            self
        } else {
            Self::Standalone
        }
    }

    fn is_shared(&self) -> bool {
        *self == Self::Shared
    }
}

impl std::str::FromStr for AccountHistory {
    type Err = de::value::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::deserialize(de::value::StrDeserializer::new(value))
    }
}

impl AccountsConfig {
    /// Borrow core account declarations, with the full lenient load's defaults and file guard.
    pub(crate) fn with_lenient<T>(read: impl FnOnce(&Self) -> T) -> T {
        Self::with_lenient_from(&super::MachineConfig::config_path(), read)
    }

    fn with_lenient_from<T>(path: &std::path::Path, read: impl FnOnce(&Self) -> T) -> T {
        read(&super::read_core_lenient(path).accounts)
    }

    /// The valid display label of a declared named account, never an identity.
    pub fn label(&self, key: &LoginKey) -> Option<&str> {
        if key.name.is_default() {
            return None;
        }
        let label = self.named(&key.kind)?.get(&key.name)?.label.as_deref()?;
        NamedAccount::validate_label(label).ok()?;
        Some(label)
    }

    /// Dashboard title using the theme-resolved product and the label or name.
    pub fn provider_title(&self, product: &str, key: &LoginKey) -> String {
        if key.name.is_default() {
            return product.to_owned();
        }
        format!(
            "{product} · {}",
            self.label(key).unwrap_or(key.name.as_str())
        )
    }

    /// Invalid `[accounts.capacity.<kind>]` entries for room-start and
    /// `rimz accounts` warnings.
    pub fn capacity_warnings(&self) -> Vec<(String, String)> {
        self.capacity
            .invalid()
            .iter()
            .map(|(setting, reason)| (setting.clone(), format!("{reason}; entry ignored")))
            .collect()
    }

    /// Invalid labels and their fixes for room-start and account-list warnings.
    pub fn label_warnings(&self) -> Vec<(String, String)> {
        let mut warnings = Vec::new();
        for kind in crate::agents::known_kinds() {
            let Some(accounts) = self.named(&AgentKind::new_unchecked(kind)) else {
                continue;
            };
            for (name, account) in accounts {
                let Some(error) = account
                    .label
                    .as_deref()
                    .and_then(|label| NamedAccount::validate_label(label).err())
                else {
                    continue;
                };
                let key = format!("accounts.{kind}.{name}.label");
                warnings.push((key.clone(), format!("{key} {error}; the dashboard shows the account name instead; set it with `rimz accounts add {kind} {name} --label <TEXT>`, or clear it with `--label ''`")));
            }
        }
        warnings
    }

    pub fn budget(&self, kind: &str) -> Option<AccountCap> {
        self.budget.get(kind).copied()
    }

    /// The declared accounts of a kind, or `None` for a kind that cannot carry
    /// named accounts. This and [`Self::named_mut`] are the only places the
    /// supported kinds are listed.
    pub fn named(&self, kind: &AgentKind) -> Option<&BTreeMap<LoginName, NamedAccount>> {
        match kind.as_str() {
            "claude" => Some(&self.claude),
            "codex" => Some(&self.codex),
            "pi" => Some(&self.pi),
            "antigravity" => Some(&self.antigravity),
            "grok" => Some(&self.grok),
            _ => None,
        }
    }

    pub fn named_mut(
        &mut self,
        kind: &AgentKind,
    ) -> Option<&mut BTreeMap<LoginName, NamedAccount>> {
        match kind.as_str() {
            "claude" => Some(&mut self.claude),
            "codex" => Some(&mut self.codex),
            "pi" => Some(&mut self.pi),
            "antigravity" => Some(&mut self.antigravity),
            "grok" => Some(&mut self.grok),
            _ => None,
        }
    }

    pub(crate) fn usage_limit(&self, kind: &str) -> Option<f64> {
        self.usage_limit_usd.get(kind).map(|limit| limit.as_usd())
    }

    pub fn validate_budgets(&self) -> Result<(), AccountBudgetConfigError> {
        self.budget_errors()
            .into_iter()
            .next()
            .map_or(Ok(()), |(_, error)| Err(error))
    }

    pub fn budget_errors(&self) -> Vec<(String, AccountBudgetConfigError)> {
        let mut errors = Vec::new();
        for kind in self.budget.keys() {
            if let Err(error) = Self::validate_budget_kind(kind) {
                errors.push((format!("accounts.budget.{kind}"), error));
            }
        }
        for kind in crate::agents::known_kinds() {
            let Some(accounts) = self.named(&AgentKind::new_unchecked(kind)) else {
                continue;
            };
            for (name, account) in accounts {
                if account.budget.is_some()
                    && let Err(error) = self.validate_budget_for_login(&LoginKey {
                        kind: AgentKind::new_unchecked(kind),
                        name: name.clone(),
                    })
                {
                    errors.push((format!("accounts.{kind}.{name}.budget"), error));
                }
            }
        }
        errors
    }

    pub fn validate_budget_for_login(
        &self,
        login: &LoginKey,
    ) -> Result<(), AccountBudgetConfigError> {
        let kind = login.kind.as_str();
        if self.budget.contains_key(kind) {
            Self::validate_budget_kind(kind)?;
        }
        if let Some(account) = self
            .named(&login.kind)
            .and_then(|accounts| accounts.get(&login.name))
            && account.budget.is_some()
        {
            Self::validate_budget_kind(kind)?;
            if account.history.effective_for(&login.kind) != AccountHistory::Standalone {
                return Err(AccountBudgetConfigError::SharedHistory {
                    kind: kind.to_owned(),
                    name: login.name.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn validate_budget_kind(kind: &str) -> Result<(), AccountBudgetConfigError> {
        validate_budget_descriptor(kind, crate::agents::spec_by_kind(kind))
    }
}

fn validate_budget_descriptor(
    kind: &str,
    definition: Option<&crate::agents::AgentSpec>,
) -> Result<(), AccountBudgetConfigError> {
    let definition = definition.ok_or_else(|| AccountBudgetConfigError::UnknownKind {
        kind: kind.to_owned(),
    })?;
    if !definition.has_authoritative_account_spend() {
        return Err(AccountBudgetConfigError::Unsupported {
            kind: kind.to_owned(),
        });
    }
    Ok(())
}

/// One valid machine-config override for a plan's weekly capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AccountCapacityOverride {
    /// Positive weekly capacity in the provider's unit, replacing the built-in while active.
    pub units: u32,
    /// Optional inclusive end date in the configured machine timezone (`YYYY-MM-DD`).
    pub until: Option<jiff::civil::Date>,
}

/// Machine-config weekly capacity overrides (`[accounts.capacity.<kind>]`).
/// Invalid entries are kept as warnings and ignored during deserialization so a
/// broken override never fails `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountCapacityOverrides {
    entries: BTreeMap<String, BTreeMap<String, AccountCapacityOverride>>,
    invalid: Vec<(String, String)>,
}

impl AccountCapacityOverrides {
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Each invalid entry's setting path and what is wrong with it.
    pub(super) fn invalid(&self) -> &[(String, String)] {
        &self.invalid
    }

    /// The active override for `(kind, plan_key)` at `now` in `time_zone`.
    /// An override with an `until` date stays active through the end of that
    /// calendar day in `time_zone`.
    pub(crate) fn active_for(
        &self,
        kind: &str,
        plan_key: &str,
        now: jiff::Timestamp,
        time_zone: &jiff::tz::TimeZone,
    ) -> Option<AccountCapacityOverride> {
        let entry = *self.entries.get(kind)?.get(plan_key)?;
        if let Some(until) = entry.until
            && now.to_zoned_datetime(time_zone.clone()).date() > until
        {
            return None;
        }
        Some(entry)
    }

    /// Parse a strict `YYYY-MM-DD` calendar date string.
    fn parse_calendar_date(raw: &str) -> Option<jiff::civil::Date> {
        let bytes = raw.as_bytes();
        if bytes.len() != 10
            || bytes[4] != b'-'
            || bytes[7] != b'-'
            || !bytes[0..4].iter().all(u8::is_ascii_digit)
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        raw.parse::<jiff::civil::Date>().ok()
    }

    fn plan_keys_list(capacities: &crate::agents::definition::PlanCapacities) -> String {
        capacities
            .plans
            .iter()
            .map(|plan| plan.key)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Validate that `kind` names a provider with a built-in capacity table and
    /// that `plan_key` is declared in that table.
    pub(crate) fn validate_entry_path(kind: &str, plan_key: &str) -> Result<(), String> {
        let capacities = Self::capacities_for_kind(kind)?;
        if !capacities.contains_key(plan_key) {
            let valid = Self::plan_keys_list(capacities);
            return Err(format!(
                "`accounts.capacity.{kind}.{plan_key}` names unknown plan key `{plan_key}` for `{kind}` (expected one of {valid})"
            ));
        }
        Ok(())
    }

    pub(crate) fn capacities_for_kind(
        kind: &str,
    ) -> Result<&'static crate::agents::definition::PlanCapacities, String> {
        let Some(spec) = crate::agents::spec_by_kind(kind) else {
            return Err(format!(
                "`accounts.capacity.{kind}` names unknown provider kind `{kind}`"
            ));
        };
        if spec.kind != kind {
            return Err(format!(
                "`accounts.capacity.{kind}` uses alias `{kind}`; use canonical provider kind `{}` (`accounts.capacity.{}`)",
                spec.kind, spec.kind
            ));
        }
        spec.plan_capacities.as_ref().ok_or_else(|| {
            format!("`accounts.capacity.{kind}`: `{kind}` has no built-in plan capacity table")
        })
    }

    fn parse_units(value: i64) -> Option<u32> {
        if value <= 0 {
            return None;
        }
        u32::try_from(value).ok()
    }

    fn parse_toml_calendar_date(value: &toml::Value) -> Option<jiff::civil::Date> {
        match value {
            toml::Value::String(raw) => Self::parse_calendar_date(raw),
            toml::Value::Datetime(dt) => {
                if dt.time.is_some() || dt.offset.is_some() {
                    return None;
                }
                let date = dt.date?;
                let year = i16::try_from(date.year).ok()?;
                let month = i8::try_from(date.month).ok()?;
                let day = i8::try_from(date.day).ok()?;
                jiff::civil::Date::new(year, month, day).ok()
            }
            _ => None,
        }
    }

    fn from_toml_value(raw: toml::Value) -> Self {
        let mut out = Self::default();
        let toml::Value::Table(kinds) = raw else {
            out.invalid.push((
                "accounts.capacity".to_owned(),
                "`accounts.capacity` must be a table of `[accounts.capacity.<kind>]` overrides"
                    .to_owned(),
            ));
            return out;
        };
        for (kind, kind_value) in kinds {
            let capacities = match Self::capacities_for_kind(&kind) {
                Ok(capacities) => capacities,
                Err(reason) => {
                    out.invalid
                        .push((format!("accounts.capacity.{kind}"), reason));
                    continue;
                }
            };
            let toml::Value::Table(plans) = kind_value else {
                let valid = Self::plan_keys_list(capacities);
                out.invalid.push((
                    format!("accounts.capacity.{kind}"),
                    format!(
                        "`accounts.capacity.{kind}` must be a table keyed by plan key ({valid})"
                    ),
                ));
                continue;
            };
            for (plan_key, entry_value) in plans {
                let path = format!("accounts.capacity.{kind}.{plan_key}");
                if let Err(reason) = Self::validate_entry_path(&kind, &plan_key) {
                    out.invalid.push((path, reason));
                    continue;
                }
                let toml::Value::Table(fields) = entry_value else {
                    out.invalid.push((
                        path.clone(),
                        format!(
                            "`{path}` must be a table `{{ units = N }}` with optional `until = \"YYYY-MM-DD\"`"
                        ),
                    ));
                    continue;
                };
                let mut valid = true;
                for key in fields.keys() {
                    if !matches!(key.as_str(), "units" | "until") {
                        out.invalid.push((
                            path.clone(),
                            format!(
                                "`{path}` has unknown key `{key}` (only `units` and optional `until` are allowed)"
                            ),
                        ));
                        valid = false;
                    }
                }
                let units = match fields.get("units") {
                    None => {
                        out.invalid.push((
                            path.clone(),
                            format!("`{path}` is missing required positive integer `units`"),
                        ));
                        valid = false;
                        None
                    }
                    Some(value) => match value.as_integer().and_then(Self::parse_units) {
                        Some(units) => Some(units),
                        None => {
                            out.invalid.push((
                                format!("{path}.units"),
                                format!(
                                    "`{path}.units` must be a positive integer (1..={})",
                                    u32::MAX
                                ),
                            ));
                            valid = false;
                            None
                        }
                    },
                };
                let until = match fields.get("until") {
                    None => None,
                    Some(value) => match Self::parse_toml_calendar_date(value) {
                        Some(date) => Some(date),
                        None => {
                            out.invalid.push((
                                format!("{path}.until"),
                                format!(
                                    "`{path}.until` must be a calendar date `YYYY-MM-DD` (quoted string or bare TOML date)"
                                ),
                            ));
                            valid = false;
                            None
                        }
                    },
                };
                if valid && let Some(units) = units {
                    out.entries
                        .entry(kind.clone())
                        .or_default()
                        .insert(plan_key, AccountCapacityOverride { units, until });
                }
            }
        }
        out
    }
}

#[derive(Serialize)]
struct SerializedCapacityEntry {
    units: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<String>,
}

impl Serialize for AccountCapacityOverrides {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let non_empty: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, plans)| !plans.is_empty())
            .collect();
        let mut map = serializer.serialize_map(Some(non_empty.len()))?;
        for (kind, plans) in non_empty {
            let serialized: BTreeMap<&str, SerializedCapacityEntry> = plans
                .iter()
                .map(|(plan_key, entry)| {
                    (
                        plan_key.as_str(),
                        SerializedCapacityEntry {
                            units: entry.units,
                            until: entry.until.map(|date| date.to_string()),
                        },
                    )
                })
                .collect();
            map.serialize_entry(kind, &serialized)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for AccountCapacityOverrides {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        Ok(Self::from_toml_value(value))
    }
}

/// A USD amount stored as integer cents so config structs keep `Eq`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct UsageLimitUsd {
    cents: u64,
}

impl UsageLimitUsd {
    fn as_usd(&self) -> f64 {
        self.cents as f64 / 100.0
    }

    #[cfg(test)]
    pub(crate) fn from_usd(value: f64) -> Self {
        Self {
            cents: ((value.max(0.0) * 100.0).round()) as u64,
        }
    }
}

impl Serialize for UsageLimitUsd {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(self.as_usd())
    }
}

impl<'de> Deserialize<'de> for UsageLimitUsd {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(UsageLimitVisitor)
    }
}

struct UsageLimitVisitor;

impl Visitor<'_> for UsageLimitVisitor {
    type Value = UsageLimitUsd;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a non-negative USD number")
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(UsageLimitUsd {
            cents: value.saturating_mul(100),
        })
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value < 0 {
            return Err(E::custom("usage limit must be non-negative"));
        }
        self.visit_u64(value as u64)
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if !value.is_finite() || value < 0.0 {
            return Err(E::custom(
                "usage limit must be a finite non-negative number",
            ));
        }
        Ok(UsageLimitUsd {
            cents: (value * 100.0).round() as u64,
        })
    }
}

#[cfg(test)]
mod tests;
