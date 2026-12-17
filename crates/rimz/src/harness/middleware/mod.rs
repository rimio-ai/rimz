use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::harness::seat::SeatRequest;

mod engine;
mod loader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    memory: usize,
    wall_time: Duration,
    max_next_calls: usize,
}

impl Limits {
    const DEFAULT: Self = Self {
        memory: 32 << 20,
        wall_time: Duration::from_secs(5),
        max_next_calls: 16,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RequestField {
    Profile,
    Harness,
    Model,
    Effort,
    Account,
    Mode,
    Isolation,
    Budget,
    Timeout,
    MaxTurns,
    Fast,
}

impl RequestField {
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Harness => "harness",
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Account => "account",
            Self::Mode => "mode",
            Self::Isolation => "isolation",
            Self::Budget => "budget",
            Self::Timeout => "timeout",
            Self::MaxTurns => "maxTurns",
            Self::Fast => "fast",
        }
    }
}

impl fmt::Display for RequestField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.wire_name())
    }
}

pub fn changed_fields(before: &SeatRequest, after: &SeatRequest) -> Vec<RequestField> {
    let mut fields = Vec::new();
    if before.profile != after.profile {
        fields.push(RequestField::Profile);
    }
    if before.harness != after.harness {
        fields.push(RequestField::Harness);
    }
    if before.model != after.model {
        fields.push(RequestField::Model);
    }
    if before.effort != after.effort {
        fields.push(RequestField::Effort);
    }
    if before.account != after.account {
        fields.push(RequestField::Account);
    }
    if before.mode != after.mode {
        fields.push(RequestField::Mode);
    }
    if before.isolation != after.isolation {
        fields.push(RequestField::Isolation);
    }
    if before.budget != after.budget {
        fields.push(RequestField::Budget);
    }
    if before.timeout != after.timeout {
        fields.push(RequestField::Timeout);
    }
    if before.max_turns != after.max_turns {
        fields.push(RequestField::MaxTurns);
    }
    if before.fast != after.fast {
        fields.push(RequestField::Fast);
    }
    fields
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanUnavailableReason {
    LoggedOut,
    Exhausted,
    DailyCap,
}

impl PlanUnavailableReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LoggedOut => "logged_out",
            Self::Exhausted => "exhausted",
            Self::DailyCap => "daily_cap",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanUnknownReason {
    NoRecord,
    AmbiguousLogin,
    StaleProbe,
    FailedProbe,
    CacheMissing,
    CacheUnreadable,
    CacheCorrupt,
}

impl PlanUnknownReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoRecord => "no_record",
            Self::AmbiguousLogin => "ambiguous_login",
            Self::StaleProbe => "stale_probe",
            Self::FailedProbe => "failed_probe",
            Self::CacheMissing => "cache_missing",
            Self::CacheUnreadable => "cache_unreadable",
            Self::CacheCorrupt => "cache_corrupt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ready", content = "reason", rename_all = "snake_case")]
pub enum PlanReadiness {
    Yes,
    No(PlanUnavailableReason),
    Unknown(PlanUnknownReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanPassReason {
    Unavailable(PlanUnavailableReason),
    Unbuildable { error: String },
}

#[derive(Serialize, Deserialize)]
struct PlanPassReasonWire {
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Serialize for PlanPassReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Unavailable(reason) => PlanPassReasonWire {
                reason: reason.as_str().to_owned(),
                error: None,
            },
            Self::Unbuildable { error } => PlanPassReasonWire {
                reason: "unbuildable".to_owned(),
                error: Some(error.clone()),
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PlanPassReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = PlanPassReasonWire::deserialize(deserializer)?;
        match wire.reason.as_str() {
            "logged_out" => Ok(Self::Unavailable(PlanUnavailableReason::LoggedOut)),
            "exhausted" => Ok(Self::Unavailable(PlanUnavailableReason::Exhausted)),
            "daily_cap" => Ok(Self::Unavailable(PlanUnavailableReason::DailyCap)),
            "unbuildable" => Ok(Self::Unbuildable {
                error: wire.error.unwrap_or_default(),
            }),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["logged_out", "exhausted", "daily_cap", "unbuildable"],
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPass {
    pub model: String,
    #[serde(flatten)]
    pub reason: PlanPassReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFields {
    pub kind: String,
    pub harness: String,
    pub model: Option<String>,
    pub tier: Option<String>,
    pub account: String,
    pub mode: Option<String>,
    pub isolation: String,
    pub budget: Option<String>,
    #[serde(flatten)]
    pub readiness: PlanReadiness,
    pub passes: Vec<PlanPass>,
    #[serde(rename = "readAt")]
    pub read_at: Option<String>,
}

#[derive(Debug)]
pub struct ResolvedPlan<H> {
    pub fields: PlanFields,
    pub handle: H,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactKey {
    Property(String),
    Reading {
        key: String,
        provider: Option<String>,
        account: Option<String>,
    },
    Count {
        key: String,
        per: Option<String>,
    },
    Data {
        name: String,
        error: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FactKeyWire {
    Property {
        name: String,
    },
    Reading {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    Count {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        per: Option<String>,
    },
    Data {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

impl Serialize for FactKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Property(name) => FactKeyWire::Property { name: name.clone() },
            Self::Reading {
                key,
                provider,
                account,
            } => FactKeyWire::Reading {
                key: key.clone(),
                provider: provider.clone(),
                account: account.clone(),
            },
            Self::Count { key, per } => FactKeyWire::Count {
                key: key.clone(),
                per: per.clone(),
            },
            Self::Data { name, error } => FactKeyWire::Data {
                name: name.clone(),
                error: error.clone(),
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FactKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match FactKeyWire::deserialize(deserializer)? {
            FactKeyWire::Property { name } => Self::Property(name),
            FactKeyWire::Reading {
                key,
                provider,
                account,
            } => Self::Reading {
                key,
                provider,
                account,
            },
            FactKeyWire::Count { key, per } => Self::Count { key, per },
            FactKeyWire::Data { name, error } => Self::Data { name, error },
        })
    }
}

impl FactKey {
    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::Property(name) => name.len(),
                Self::Reading {
                    key,
                    provider,
                    account,
                } => {
                    key.len()
                        + provider.as_ref().map_or(0, String::len)
                        + account.as_ref().map_or(0, String::len)
                }
                Self::Count { key, per } => key.len() + per.as_ref().map_or(0, String::len),
                Self::Data { name, error } => name.len() + error.as_ref().map_or(0, String::len),
            }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LabelCount {
    pub external: usize,
    pub earlier_seats: usize,
}

impl LabelCount {
    pub const fn total(self) -> usize {
        self.external.saturating_add(self.earlier_seats)
    }
}

pub trait FactReader {
    fn properties(&self) -> &'static [&'static str];

    fn data_sources(&self) -> Vec<String> {
        Vec::new()
    }

    fn read(&mut self, fact: &FactKey) -> Result<(FactKey, Value), String>;

    fn read_count(&mut self, key: &str, per: Option<LimitWindow>) -> Result<LabelCount, String> {
        let (_, value) = self.read(&FactKey::Count {
            key: key.to_owned(),
            per: per.map(LimitWindow::canonical),
        })?;
        let external = value
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| format!("invalid count value for `{key}`"))?;
        Ok(LabelCount {
            external,
            earlier_seats: 0,
        })
    }

    fn enforce_limits(&self) -> bool {
        true
    }
}

impl FactReader for () {
    fn properties(&self) -> &'static [&'static str] {
        &[]
    }

    fn read(&mut self, fact: &FactKey) -> Result<(FactKey, Value), String> {
        let value = match fact {
            FactKey::Count { .. } => Value::from(0u64),
            FactKey::Property(_) | FactKey::Reading { .. } | FactKey::Data { .. } => Value::Null,
        };
        Ok((fact.clone(), value))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub stem: String,
    pub file: PathBuf,
    pub message: String,
    #[serde(default)]
    pub next_call: Option<u64>,
    pub returned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceMiddleware {
    pub stem: String,
    pub file: PathBuf,
}

const MAX_LABEL_KEY_BYTES: usize = 128;

pub(crate) fn validate_label_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("label key must be non-empty".to_owned());
    }
    if key.chars().any(char::is_control) {
        return Err("label key cannot contain control characters".to_owned());
    }
    if key.len() > MAX_LABEL_KEY_BYTES {
        return Err(format!(
            "label key must be at most {MAX_LABEL_KEY_BYTES} UTF-8 bytes"
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LimitWindow(Duration);

impl LimitWindow {
    const MIN: Duration = Duration::from_secs(1);
    pub const MAX: Duration = Duration::from_secs(30 * 86_400);

    pub fn parse(raw: &str) -> Result<Self, String> {
        let range = format!(
            "{} to {}",
            crate::utils::time::format_duration_compact(Self::MIN),
            crate::utils::time::format_duration_compact(Self::MAX),
        );
        let duration = crate::utils::time::parse_compact_duration(raw).map_err(|err| {
            format!(
                "invalid `per` window `{raw}`: {err}; expected a compact duration from {range} (units s, m, h, d)"
            )
        })?;
        if duration < Self::MIN || duration > Self::MAX {
            return Err(format!(
                "`per` window `{raw}` is out of range; expected a compact duration from {range}"
            ));
        }
        Ok(Self(duration))
    }

    pub const fn as_duration(self) -> Duration {
        self.0
    }

    pub fn canonical(self) -> String {
        crate::utils::time::format_duration_compact(self.0)
    }
}

impl fmt::Display for LimitWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanLimit {
    pub key: String,
    pub max: u32,
    pub per: Option<LimitWindow>,
    pub file: PathBuf,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceLimit {
    pub key: String,
    pub max: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per: Option<String>,
}

fn trace_limits(limits: &[PlanLimit]) -> Vec<TraceLimit> {
    limits
        .iter()
        .map(|limit| TraceLimit {
            key: limit.key.clone(),
            max: limit.max,
            per: limit.per.map(LimitWindow::canonical),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TracePlan {
    pub request: SeatRequest,
    #[serde(flatten)]
    pub fields: PlanFields,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub labels: BTreeSet<String>,
    #[serde(default)]
    pub limits: Vec<TraceLimit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceOutcome {
    Plan {
        plan: Box<TracePlan>,
    },
    Reject {
        stem: String,
        file: PathBuf,
        reason: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fixes: Vec<String>,
    },
    Hold {
        stem: String,
        file: PathBuf,
        reason: String,
        key: String,
    },
    Refusal {
        message: String,
        request: SeatRequest,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changes: Vec<MiddlewareChange>,
    },
    Fault {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stem: Option<String>,
        file: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        location: Option<SourceLocation>,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NextCallTrace {
    pub id: u64,
    #[serde(default)]
    pub parent: Option<u64>,
    pub stem: String,
    pub file: PathBuf,
    pub request: SeatRequest,
    pub outcome: TraceOutcome,
    pub returned: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalTrace {
    pub chain: Vec<TraceMiddleware>,
    pub next_calls: Vec<NextCallTrace>,
    pub result: TraceOutcome,
    pub logs: Vec<LogEntry>,
    pub facts: Vec<FactKey>,
}

#[derive(Debug)]
pub struct Evaluation<H, E> {
    pub outcome: Result<EvalOutcome<H, E>, ChainError>,
    pub trace: EvalTrace,
}

#[derive(Debug)]
pub struct AcceptedPlan<H> {
    pub handle: H,
    pub request: SeatRequest,
    pub fields: PlanFields,
    pub notes: Vec<String>,
    pub labels: BTreeSet<String>,
    pub limits: Vec<PlanLimit>,
}

impl<H> AcceptedPlan<H> {
    pub fn plan_json(&self) -> Result<Value, String> {
        let limits = trace_limits(&self.limits);
        build_plan_json(
            &self.request,
            &self.fields,
            &self.notes,
            &self.labels,
            &limits,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectOutcome {
    pub stem: String,
    pub file: PathBuf,
    pub reason: String,
    pub fixes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldOutcome {
    pub stem: String,
    pub file: PathBuf,
    pub reason: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiddlewareChange {
    pub stem: String,
    pub file: PathBuf,
    pub fields: Vec<RequestField>,
}

#[derive(Debug)]
pub struct RefusalOutcome<E> {
    pub error: E,
    pub request: SeatRequest,
    pub changes: Vec<MiddlewareChange>,
}

#[derive(Debug)]
pub enum EvalOutcome<H, E> {
    Plan(Box<AcceptedPlan<H>>),
    Reject(RejectOutcome),
    Hold(HoldOutcome),
    Refusal(RefusalOutcome<E>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    pub file: String,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{}", format_chain_error(self))]
pub struct ChainError {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    pub file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadCheck {
    pub stem: String,
    pub file: PathBuf,
    pub error: Option<ChainError>,
}

impl LoadCheck {
    pub fn format_error(&self) -> Option<String> {
        self.error.as_ref().map(|err| match &err.location {
            Some(loc) if loc.file == err.file.to_string_lossy() => {
                format!("line {}: {}", loc.line, err.message)
            }
            Some(loc) => format!("{}:{}: {}", loc.file, loc.line, err.message),
            None => err.message.clone(),
        })
    }
}

#[derive(Clone, Debug)]
struct EntrySpec {
    stem: String,
    rel: String,
    file: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct Chain {
    entries: Vec<EntrySpec>,
    files: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    display: BTreeMap<String, String>,
}

impl Chain {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn load(dir: &Path, stems: &[String]) -> Result<Self, ChainError> {
        loader::load_chain(dir, stems, Limits::DEFAULT)
    }

    pub fn evaluate<H, E, F>(
        &self,
        base: &SeatRequest,
        ctx: &Value,
        facts: &mut dyn FactReader,
        next: F,
    ) -> Evaluation<H, E>
    where
        E: fmt::Display,
        F: FnMut(&SeatRequest) -> Result<ResolvedPlan<H>, E>,
    {
        engine::evaluate_chain(self, base, ctx, facts, Limits::DEFAULT, next)
    }

    fn trace_middlewares(&self) -> Vec<TraceMiddleware> {
        self.entries
            .iter()
            .map(|entry| TraceMiddleware {
                stem: entry.stem.clone(),
                file: entry.file.clone(),
            })
            .collect()
    }
}

pub fn check_chain(dir: &Path, stems: &[String]) -> Vec<LoadCheck> {
    loader::check_chain(dir, stems, Limits::DEFAULT)
}

fn format_chain_error(error: &ChainError) -> String {
    match &error.location {
        Some(loc) if loc.file == error.file.to_string_lossy() => {
            format!("middleware {}:{}: {}", loc.file, loc.line, error.message)
        }
        Some(loc) => format!(
            "middleware {} ({}:{}): {}",
            error.file.display(),
            loc.file,
            loc.line,
            error.message
        ),
        None => format!("middleware {}: {}", error.file.display(), error.message),
    }
}

fn build_plan_json(
    request: &SeatRequest,
    fields: &PlanFields,
    notes: &[String],
    labels: &BTreeSet<String>,
    limits: &[TraceLimit],
) -> Result<Value, String> {
    #[derive(Serialize)]
    struct PlanView<'a> {
        request: &'a SeatRequest,
        #[serde(flatten)]
        fields: &'a PlanFields,
        notes: &'a [String],
        labels: &'a BTreeSet<String>,
        limits: &'a [TraceLimit],
    }
    serde_json::to_value(PlanView {
        request,
        fields,
        notes,
        labels,
        limits,
    })
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests;
