//! Read-only inspection of the shared quota ledger (`rimz accounts history --json`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::Serialize;

use super::super::render;
use super::super::usage::UsageError;
use super::report;
use rimz::RuntimePaths;
use rimz::agents::spending::quota::{
    self, QuotaEvent, QuotaEventCause, QuotaEventKind, QuotaRecord, QuotaRecordBody,
};
use rimz::agents::{LoginCatalog, ProviderAccountScope, RoomLoginSet};
use rimz::config::MachineConfig;
use rimz::ids::{AgentKind, LoginKey};

const DEFAULT_WINDOW: Duration = Duration::from_secs(7 * 86_400);

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(super) enum HistoryRecordKind {
    Snapshot,
    Redeem,
}

impl HistoryRecordKind {
    fn of(record: &QuotaRecord) -> Self {
        match record.body {
            QuotaRecordBody::Snapshot(_) => Self::Snapshot,
            QuotaRecordBody::Redeem(_) => Self::Redeem,
        }
    }
}

/// JSON view of one derived reset or refill event, shared between
/// `rimz accounts history --json` and `AccountRow.quota_week`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct QuotaEventView {
    pub(super) kind: QuotaEventKind,
    pub(super) at: Timestamp,
    pub(super) after: Timestamp,
    pub(super) account: LoginKey,
    pub(super) duration_mins: u32,
    pub(super) cause: QuotaEventCause,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) request_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) early: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) percentage: Option<u8>,
}

impl QuotaEventView {
    pub(super) fn from_event(event: QuotaEvent, account: LoginKey) -> Self {
        Self {
            kind: event.kind,
            at: event.at,
            after: event.after,
            account,
            duration_mins: event.duration_mins,
            cause: event.cause,
            request_id: event.request_id,
            early: event.early,
            percentage: event.percentage,
        }
    }
}

#[derive(Serialize)]
struct HistoryRecordView {
    account: LoginKey,
    #[serde(flatten)]
    record: QuotaRecord,
}

#[derive(Serialize)]
struct HistoryEnvelope {
    as_of: Timestamp,
    since: Timestamp,
    until: Timestamp,
    records: Vec<HistoryRecordView>,
    events: Vec<QuotaEventView>,
}

pub(super) fn run(
    account: Option<&str>,
    json: bool,
    kinds: &[HistoryRecordKind],
    since: Option<&str>,
    until: Option<&str>,
) -> Result<()> {
    if !json {
        return Err(UsageError::new(
            "`rimz accounts history` prints JSON only; pass --json".to_owned(),
        )
        .into());
    }
    let as_of = Timestamp::now();
    let (since, until) = parse_window(as_of, since, until)?;
    let (filter, name) = match account {
        Some(target) => {
            let (kind, name) = report::parse_account_target(target)?;
            (Some(kind), name)
        }
        None => (None, None),
    };
    let runtime = RuntimePaths::shared();
    let config = MachineConfig::load_lenient();
    let (catalog, _errors) = LoginCatalog::room_view(&config.accounts);
    let logins = report::declared_logins(&catalog);
    if let (Some(kind), Some(name)) = (filter, name.as_ref()) {
        report::ensure_login_exists(&logins, kind, name)?;
    }
    let ambient = rimz::agents::ambient_env();
    let probe_logins = RoomLoginSet::new(None, Some(catalog), ambient);
    let mut accounts_by_home: BTreeMap<(AgentKind, PathBuf), LoginKey> = BTreeMap::new();
    for login in &logins {
        if filter.is_some_and(|kind| login.kind().as_str() != kind) {
            continue;
        }
        if name.as_ref().is_some_and(|name| login.name() != name) {
            continue;
        }
        let login_env = probe_logins.env(login);
        let Some(identity) = quota::identity_for_login(
            login,
            &ProviderAccountScope::KindWide,
            &login_env,
            &runtime.spending_history,
        ) else {
            continue;
        };
        accounts_by_home.insert((identity.provider, identity.home), login.key());
    }
    let matched: Vec<QuotaRecord> = quota::read_records(&runtime.spending_history, since, until)
        .context("reading quota ledger")?
        .into_iter()
        .filter(|record| {
            let id = record.identity();
            accounts_by_home.contains_key(&(id.provider, id.home))
        })
        .collect();
    let events = quota::derive_events(&matched)
        .into_iter()
        .filter_map(|event| {
            let account = accounts_by_home
                .get(&(event.identity.provider.clone(), event.identity.home.clone()))?
                .clone();
            Some(QuotaEventView::from_event(event, account))
        })
        .collect();
    let records = matched
        .into_iter()
        .filter(|record| kinds.is_empty() || kinds.contains(&HistoryRecordKind::of(record)))
        .filter_map(|record| {
            let id = record.identity();
            let account = accounts_by_home.get(&(id.provider, id.home))?.clone();
            Some(HistoryRecordView { account, record })
        })
        .collect();
    render::json_pretty(&HistoryEnvelope {
        as_of,
        since,
        until,
        records,
        events,
    })
}

fn parse_window(
    as_of: Timestamp,
    since: Option<&str>,
    until: Option<&str>,
) -> Result<(Timestamp, Timestamp)> {
    let until = match until {
        Some(raw) => raw.parse::<Timestamp>().map_err(|error| {
            UsageError::new(format!(
                "invalid --until `{raw}`: expected an RFC 3339 timestamp ({error})"
            ))
        })?,
        None => as_of,
    };
    let since = match since {
        Some(raw) => {
            if let Ok(timestamp) = raw.parse::<Timestamp>() {
                timestamp
            } else if let Ok(duration) = rimz::utils::time::parse_compact_duration(raw) {
                until.checked_sub(duration).map_err(|_| {
                    UsageError::new(format!(
                        "--since `{raw}` extends beyond the supported timestamp range"
                    ))
                })?
            } else {
                return Err(UsageError::new(format!(
                    "invalid --since `{raw}`: expected a compact duration (such as 7d or 24h) or an RFC 3339 timestamp"
                ))
                .into());
            }
        }
        None => until.checked_sub(DEFAULT_WINDOW).map_err(|_| {
            UsageError::new("--until extends beyond the supported timestamp range".to_owned())
        })?,
    };
    if since > until {
        return Err(UsageError::new("--since must not be later than --until".to_owned()).into());
    }
    Ok((since, until))
}
