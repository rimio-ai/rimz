use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanPass {
    pub model: String,
    pub reason: PlanPassReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanFields {
    pub kind: String,
    pub harness: String,
    pub model: Option<String>,
    pub tier: Option<String>,
    pub account: String,
    pub mode: Option<String>,
    pub isolation: String,
    pub budget: Option<String>,
    pub readiness: PlanReadiness,
    pub passes: Vec<PlanPass>,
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
}

impl FactKey {
    pub(super) fn heap_bytes(&self) -> usize {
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
            }
    }
}

pub trait FactReader {
    fn properties(&self) -> &'static [&'static str];

    fn read(&mut self, fact: &FactKey) -> Result<(FactKey, Value), String>;
}

impl FactReader for () {
    fn properties(&self) -> &'static [&'static str] {
        &[]
    }

    fn read(&mut self, fact: &FactKey) -> Result<(FactKey, Value), String> {
        Ok((fact.clone(), Value::Null))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub stem: String,
    pub file: PathBuf,
    pub message: String,
}

#[derive(Debug)]
pub struct AcceptedPlan<H> {
    pub handle: H,
    pub request: SeatRequest,
    pub fields: PlanFields,
    pub notes: Vec<String>,
    pub logs: Vec<LogEntry>,
    pub facts: Vec<FactKey>,
}

impl<H> AcceptedPlan<H> {
    pub fn plan_json(&self) -> Result<Value, String> {
        build_plan_json(&self.request, &self.fields, &self.notes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectOutcome {
    pub stem: String,
    pub file: PathBuf,
    pub reason: String,
    pub fixes: Vec<String>,
    pub logs: Vec<LogEntry>,
    pub facts: Vec<FactKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldOutcome {
    pub stem: String,
    pub file: PathBuf,
    pub reason: String,
    pub key: String,
    pub logs: Vec<LogEntry>,
    pub facts: Vec<FactKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub logs: Vec<LogEntry>,
    pub facts: Vec<FactKey>,
}

#[derive(Debug)]
pub enum EvalOutcome<H, E> {
    Plan(Box<AcceptedPlan<H>>),
    Reject(RejectOutcome),
    Hold(HoldOutcome),
    Refusal(RefusalOutcome<E>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub file: String,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", format_chain_error(self))]
pub struct ChainError {
    pub stem: Option<String>,
    pub file: PathBuf,
    pub location: Option<SourceLocation>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadCheck {
    pub stem: String,
    pub file: PathBuf,
    pub error: Option<ChainError>,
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
    ) -> Result<EvalOutcome<H, E>, ChainError>
    where
        E: fmt::Display,
        F: FnMut(&SeatRequest) -> Result<ResolvedPlan<H>, E>,
    {
        engine::evaluate_chain(self, base, ctx, facts, Limits::DEFAULT, next)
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

pub(super) fn build_plan_json(
    request: &SeatRequest,
    fields: &PlanFields,
    notes: &[String],
) -> Result<Value, String> {
    let req_value = serde_json::to_value(request).map_err(|err| err.to_string())?;
    let (ready, reason) = match fields.readiness {
        PlanReadiness::Yes => ("yes", None),
        PlanReadiness::No(reason) => ("no", Some(reason.as_str())),
        PlanReadiness::Unknown(reason) => ("unknown", Some(reason.as_str())),
    };
    let passes: Vec<Value> = fields
        .passes
        .iter()
        .map(|pass| match &pass.reason {
            PlanPassReason::Unavailable(reason) => json!({
                "model": pass.model,
                "reason": reason.as_str(),
            }),
            PlanPassReason::Unbuildable { error } => json!({
                "model": pass.model,
                "reason": "unbuildable",
                "error": error,
            }),
        })
        .collect();
    let mut plan = json!({
        "request": req_value,
        "kind": fields.kind,
        "harness": fields.harness,
        "model": fields.model,
        "tier": fields.tier,
        "account": fields.account,
        "mode": fields.mode,
        "isolation": fields.isolation,
        "budget": fields.budget,
        "ready": ready,
        "passes": passes,
        "readAt": fields.read_at,
        "notes": notes,
    });
    if let Some(reason) = reason
        && let Some(obj) = plan.as_object_mut()
    {
        obj.insert("reason".to_owned(), json!(reason));
    }
    Ok(plan)
}

#[cfg(test)]
mod tests;
