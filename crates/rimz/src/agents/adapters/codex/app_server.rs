use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::context::{AgentAccount, AgentContext};

pub(super) mod daemon;
#[cfg(test)]
mod tests;
mod transport;
mod wire;

use super::CodexAdapter;
use crate::agents::capabilities::LaunchCapability;
use transport::WsTransport;
pub(in crate::agents) use transport::installed_codex_bin;
pub(super) use transport::{
    AppServerErr, FramedTransport, JsonRpcTransport, MAX_FRAME_BYTES, ServedBy, codex_bin,
    initialize, write_frame,
};
use wire::{
    MatchedModel, ModelListResponse, RateLimitsResponse, ThreadListResponse, ThreadReadResponse,
    ThreadSummary, codex_version_from_user_agent, collect_usage, parse_loaded_threads,
    thread_matches_session, thread_summary_from_raw,
};

const APP_SERVER_DEADLINE: Duration = Duration::from_secs(6);

const REFRESH_THROTTLE_SECS: i64 = 20;

pub(super) fn app_server_due(
    record: Option<&crate::agents::context::record::AgentContextRecord>,
) -> bool {
    let now = Timestamp::now().as_second();
    record
        .and_then(|record| record.rate_limits_observed_at)
        .is_none_or(|observed_at| now - observed_at.as_second() >= REFRESH_THROTTLE_SECS)
}

pub(super) fn merge_app_server_context(
    record: &mut crate::agents::context::record::AgentContextRecord,
    context: &AgentContext,
) -> bool {
    let observed_at = context.observed_at;
    record.context.source.clone_from(&context.source);
    if context.session_name.is_some() {
        record
            .context
            .session_name
            .clone_from(&context.session_name);
    }
    if context.session_preview.is_some() {
        record
            .context
            .session_preview
            .clone_from(&context.session_preview);
    }
    if context.model_id.is_some() {
        record.context.model_id.clone_from(&context.model_id);
    }
    record
        .context
        .model_display_name
        .clone_from(&context.model_display_name);
    record
        .context
        .agent_version
        .clone_from(&context.agent_version);
    record.context.rate_limits.clone_from(&context.rate_limits);
    record.context.account = record.stamped_account(context.account.clone(), observed_at);
    record.context.observed_at = observed_at;
    record.rate_limits_observed_at = Some(observed_at);
    true
}

const DAEMON_PROBE_DEADLINE: Duration = Duration::from_secs(2);

const CODEX_APP_SERVER_SOCK_ENV: &str = "RIMZ_CODEX_APP_SERVER_SOCK";
const LOADED_THREADS_MAX_PAGES: usize = 16;
const MODEL_CATALOG_MAX_PAGES: usize = 16;

pub(super) struct CodexAppServer<T: JsonRpcTransport> {
    transport: T,
    user_agent: Option<String>,
}

pub(super) struct AppServerObservation {
    pub(super) context: AgentContext,
    account_usage: Option<crate::AccountUsageSnapshot>,
}

impl AppServerObservation {
    pub(super) fn preserve_prior_rate_limits(
        &mut self,
        prior: Option<&crate::agents::context::record::AgentContextRecord>,
    ) {
        if self.account_usage.is_some() {
            return;
        }
        let Some(prior) = prior else {
            return;
        };
        self.context
            .rate_limits
            .clone_from(&prior.context.rate_limits);
        self.context.account.clone_from(&prior.context.account);
    }

    pub(super) fn account_usage(&self) -> Option<crate::AccountUsageSnapshot> {
        self.account_usage.clone()
    }
}

#[derive(Debug)]
enum ConnectAttempt {
    Broker(PathBuf),
    DaemonWs(PathBuf),
    Spawn,
}

fn read_from_attempts<T: JsonRpcTransport, R>(
    attempts: Vec<ConnectAttempt>,
    mut budget: impl FnMut(&ConnectAttempt) -> Option<Duration>,
    mut open: impl FnMut(&ConnectAttempt, Duration) -> Result<T, AppServerErr>,
    mut read: impl FnMut(&mut CodexAppServer<T>) -> Result<R, AppServerErr>,
) -> Result<R, AppServerErr> {
    let mut last_error = None;
    for attempt in attempts {
        let Some(budget) = budget(&attempt) else {
            break;
        };
        let result = open(&attempt, budget).and_then(|transport| {
            let mut client = CodexAppServer::new(transport);
            client.handshake()?;
            read(&mut client)
        });
        match result {
            Ok(value) => return Ok(value),
            Err(error) => {
                last_error = Some(AppServerErr::Attempt {
                    attempt: match attempt {
                        ConnectAttempt::Broker(_) => "broker",
                        ConnectAttempt::DaemonWs(_) => "daemon",
                        ConnectAttempt::Spawn => "cold spawn",
                    },
                    source: Box::new(error),
                });
            }
        }
    }
    Err(last_error.unwrap_or(AppServerErr::Timeout))
}

fn catalog_from_attempts<T: JsonRpcTransport>(
    attempts: Vec<ConnectAttempt>,
    deadline: Instant,
    open: impl FnMut(&ConnectAttempt, Duration) -> Result<T, AppServerErr>,
) -> Result<Vec<crate::agents::capabilities::ModelCatalogEntry>, AppServerErr> {
    read_from_attempts(
        attempts,
        |_| {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
        },
        open,
        CodexAppServer::model_catalog,
    )
}

fn observe_from_attempts<T: JsonRpcTransport>(
    attempts: Vec<ConnectAttempt>,
    open: impl FnMut(&ConnectAttempt, Duration) -> Result<T, AppServerErr>,
    session_id: Option<&str>,
    model_hint: Option<&str>,
    observed_at: Timestamp,
    expect_rate_limits: bool,
) -> Result<AppServerObservation, AppServerErr> {
    read_from_attempts(
        attempts,
        |attempt| Some(attempt_budget(attempt)),
        open,
        |client| client.observe(session_id, model_hint, observed_at, expect_rate_limits),
    )
}

fn attempt_budget(attempt: &ConnectAttempt) -> Duration {
    match attempt {
        ConnectAttempt::Spawn => APP_SERVER_DEADLINE,
        _ => DAEMON_PROBE_DEADLINE,
    }
}

#[cfg(test)]
pub(in crate::agents) fn max_observe_duration() -> Duration {
    attempts_for(Some(Path::new("broker")), Some(Path::new("daemon")))
        .iter()
        .map(attempt_budget)
        .sum()
}

pub(super) enum Transport {
    Framed(FramedTransport),
    Ws(Box<WsTransport>),
}

impl Transport {
    fn open(
        attempt: &ConnectAttempt,
        bin: &Path,
        login_env: &BTreeMap<String, String>,
        expected: Option<&ServedBy>,
        budget: Duration,
    ) -> Result<Self, AppServerErr> {
        match attempt {
            ConnectAttempt::Broker(path) => {
                let expected = expected.ok_or(AppServerErr::Unconfirmed)?;
                FramedTransport::connect(path, budget, expected.clone()).map(Self::Framed)
            }
            ConnectAttempt::DaemonWs(path) => WsTransport::connect(path, budget)
                .map(Box::new)
                .map(Self::Ws),
            ConnectAttempt::Spawn => {
                FramedTransport::spawn(bin, budget, login_env).map(Self::Framed)
            }
        }
    }
}

impl JsonRpcTransport for Transport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, AppServerErr> {
        match self {
            Self::Framed(transport) => transport.request(method, params),
            Self::Ws(transport) => transport.request(method, params),
        }
    }

    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr> {
        match self {
            Self::Framed(transport) => transport.notify_frame(frame),
            Self::Ws(transport) => transport.notify_frame(frame),
        }
    }
}

impl CodexAppServer<Transport> {
    pub(super) fn observe_login(
        broker_socket: Option<&Path>,
        login_env: &BTreeMap<String, String>,
        session_id: Option<&str>,
        model_hint: Option<&str>,
        observed_at: Timestamp,
    ) -> Option<AppServerObservation> {
        let bin = codex_bin();
        let expected = ServedBy::expected(login_env);
        observe_from_attempts(
            connect_attempts(broker_socket, login_env),
            |attempt, budget| Transport::open(attempt, &bin, login_env, expected.as_ref(), budget),
            session_id,
            model_hint,
            observed_at,
            super::oauth_usage::has_oauth_credentials(login_env),
        )
        .ok()
    }

    pub(super) fn fetch_catalog(
        broker_socket: Option<&Path>,
        login_env: &BTreeMap<String, String>,
        budget: Duration,
    ) -> Result<Vec<crate::agents::capabilities::ModelCatalogEntry>, AppServerErr> {
        let deadline = Instant::now() + budget;
        let bin = codex_bin();
        let expected = ServedBy::expected(login_env);
        catalog_from_attempts(
            connect_attempts(broker_socket, login_env),
            deadline,
            |attempt, remaining| {
                Transport::open(attempt, &bin, login_env, expected.as_ref(), remaining)
            },
        )
    }
}

pub(super) fn loaded_daemon_threads(
    login_env: &BTreeMap<String, String>,
) -> Option<BTreeSet<String>> {
    loaded_daemon_threads_at(
        &daemon_socket(login_env)?,
        loaded_threads_timeout(login_env),
    )
    .map(|ids| ids.into_iter().collect())
}

fn loaded_daemon_threads_at(socket: &Path, timeout: Duration) -> Option<Vec<String>> {
    if !socket.exists() {
        return None;
    }
    let transport = WsTransport::connect(socket, timeout).ok()?;
    let mut client = CodexAppServer::new(transport);
    client.handshake().ok()?;
    client.loaded_threads().ok()
}

fn connect_attempts(
    broker_socket: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Vec<ConnectAttempt> {
    attempts_for(
        broker_socket.filter(|path| path.exists()),
        daemon_socket(login_env)
            .filter(|path| path.exists())
            .as_deref(),
    )
}

fn attempts_for(broker: Option<&Path>, daemon: Option<&Path>) -> Vec<ConnectAttempt> {
    let mut attempts = Vec::new();
    if let Some(broker) = broker {
        attempts.push(ConnectAttempt::Broker(broker.to_path_buf()));
    }
    if let Some(daemon) = daemon {
        attempts.push(ConnectAttempt::DaemonWs(daemon.to_path_buf()));
    }
    attempts.push(ConnectAttempt::Spawn);
    attempts
}

fn daemon_socket(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    match login_env.get(CODEX_APP_SERVER_SOCK_ENV) {
        Some(value) if value.is_empty() => None,
        Some(value) => Some(PathBuf::from(value)),
        None => Some(daemon::control_socket(
            &CodexAdapter.config_home(login_env)?,
        )),
    }
}

fn loaded_threads_timeout(login_env: &BTreeMap<String, String>) -> Duration {
    #[cfg(feature = "testkit")]
    if let Some(ms) = login_env
        .get("RIMZ_TEST_CODEX_LOADED_THREADS_MS")
        .and_then(|value| value.parse::<std::num::NonZeroU64>().ok())
    {
        return Duration::from_millis(ms.get());
    }
    #[cfg(not(feature = "testkit"))]
    let _ = login_env;
    DAEMON_PROBE_DEADLINE
}

fn best_effort<R: Default>(read: Result<R, AppServerErr>) -> Result<R, AppServerErr> {
    match read {
        Err(AppServerErr::JsonRpc { .. } | AppServerErr::Protocol(_)) => Ok(R::default()),
        other => other,
    }
}

impl<T: JsonRpcTransport> CodexAppServer<T> {
    fn new(transport: T) -> Self {
        Self {
            transport,
            user_agent: None,
        }
    }

    fn handshake(&mut self) -> Result<(), AppServerErr> {
        let result = transport::initialize(&mut self.transport, Some(json!({})))?;
        self.user_agent = result
            .get("userAgent")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        Ok(())
    }

    fn rate_limits(
        &mut self,
        observed_at: Timestamp,
    ) -> Result<crate::AccountUsageSnapshot, AppServerErr> {
        let result = self
            .transport
            .request("account/rateLimits/read", Value::Null)?;
        let parsed: RateLimitsResponse = serde_json::from_value(result)
            .map_err(|err| AppServerErr::Protocol(err.to_string()))?;
        let mut usage = collect_usage(parsed);
        usage.rate_limits = usage
            .rate_limits
            .map(|limits| limits.stamped_at(observed_at));
        Ok(usage)
    }

    fn matched_model(&mut self, hint: &str) -> Result<Option<MatchedModel>, AppServerErr> {
        let result = self
            .transport
            .request("model/list", json!({ "includeHidden": true }))?;
        let parsed: ModelListResponse = serde_json::from_value(result)
            .map_err(|err| AppServerErr::Protocol(err.to_string()))?;
        Ok(parsed
            .data
            .into_iter()
            .find(|model| model.model == hint || model.id == hint)
            .map(|model| MatchedModel {
                id: if model.model.is_empty() {
                    model.id
                } else {
                    model.model
                },
                display_name: model.display_name,
            })
            .filter(|model| !model.display_name.is_empty()))
    }

    fn model_catalog(
        &mut self,
    ) -> Result<Vec<crate::agents::capabilities::ModelCatalogEntry>, AppServerErr> {
        let mut entries = Vec::new();
        let mut params = json!({ "includeHidden": true });
        let mut cursors = std::collections::HashSet::new();
        for _ in 0..MODEL_CATALOG_MAX_PAGES {
            let result = self.transport.request("model/list", params.clone())?;
            let page: ModelListResponse = serde_json::from_value(result)
                .map_err(|err| AppServerErr::Protocol(err.to_string()))?;
            entries.extend(page.data.into_iter().map(|entry| {
                crate::agents::capabilities::ModelCatalogEntry {
                    id: entry.id,
                    hidden: entry.hidden,
                    upgrade: entry.upgrade,
                    efforts: entry
                        .supported_reasoning_efforts
                        .into_iter()
                        .map(|effort| effort.reasoning_effort)
                        .collect(),
                }
            }));
            let Some(cursor) = page.next_cursor else {
                return Ok(entries);
            };
            if cursor.is_empty() {
                return Err(AppServerErr::Protocol(
                    "model/list returned an empty pagination cursor".into(),
                ));
            }
            if !cursors.insert(cursor.clone()) {
                return Err(AppServerErr::Protocol(
                    "model/list repeated a pagination cursor".into(),
                ));
            }
            params["cursor"] = json!(cursor);
        }
        Err(AppServerErr::Protocol(format!(
            "model/list: exceeded {MODEL_CATALOG_MAX_PAGES} pages"
        )))
    }

    fn thread_summary(&mut self, session_id: &str) -> Result<Option<ThreadSummary>, AppServerErr> {
        if session_id.is_empty() {
            return Ok(None);
        }
        let read = best_effort(self.thread_read_summary(session_id))?;
        if read
            .as_ref()
            .is_some_and(|summary| summary.preview.is_some())
        {
            return Ok(read);
        }
        let listed = best_effort(self.thread_list_summary(session_id))?;
        Ok(match (read, listed) {
            (Some(mut read), Some(listed)) => {
                if read.preview.is_none() {
                    read.preview = listed.preview;
                }
                if read.name.is_none() {
                    read.name = listed.name;
                }
                Some(read)
            }
            (Some(read), None) => Some(read),
            (None, Some(listed)) => Some(listed),
            (None, None) => None,
        })
    }

    fn thread_read_summary(
        &mut self,
        session_id: &str,
    ) -> Result<Option<ThreadSummary>, AppServerErr> {
        let result = self.transport.request(
            "thread/read",
            json!({ "threadId": session_id, "includeTurns": false }),
        )?;
        let parsed: ThreadReadResponse = Deserialize::deserialize(&result)
            .map_err(|err| AppServerErr::Protocol(err.to_string()))?;
        Ok(parsed
            .thread
            .or_else(|| serde_json::from_value(result).ok())
            .and_then(thread_summary_from_raw))
    }

    fn thread_list_summary(
        &mut self,
        session_id: &str,
    ) -> Result<Option<ThreadSummary>, AppServerErr> {
        let result = self.transport.request(
            "thread/list",
            json!({ "cursor": null, "limit": 100, "sortKey": "updated_at" }),
        )?;
        let parsed: ThreadListResponse = serde_json::from_value(result)
            .map_err(|err| AppServerErr::Protocol(err.to_string()))?;
        Ok(parsed
            .data
            .into_iter()
            .find(|thread| thread_matches_session(thread, session_id))
            .and_then(thread_summary_from_raw))
    }

    fn observe(
        &mut self,
        session_id: Option<&str>,
        model_hint: Option<&str>,
        observed_at: Timestamp,
        expect_rate_limits: bool,
    ) -> Result<AppServerObservation, AppServerErr> {
        let account_usage = match self.rate_limits(observed_at) {
            Ok(usage) => Some(usage),
            Err(AppServerErr::JsonRpc { .. }) if !expect_rate_limits => None,
            Err(err) => return Err(err),
        };
        let model = match model_hint {
            Some(hint) => best_effort(self.matched_model(hint))?,
            None => None,
        };
        let thread = match session_id {
            Some(id) => self.thread_summary(id)?,
            None => None,
        };
        let agent_version = self
            .user_agent
            .as_deref()
            .and_then(codex_version_from_user_agent);
        let (rate_limits, account) = match &account_usage {
            Some(usage) => (
                usage.rate_limits.clone(),
                (usage.plan.is_some() || usage.rate_limits.is_some()).then(|| AgentAccount {
                    profile_fingerprint: None,
                    metered: Some(true),
                    plan: usage.plan.clone(),
                    ..Default::default()
                }),
            ),
            None => (None, None),
        };
        let (session_name, session_preview) =
            thread.map_or((None, None), |thread| (thread.name, thread.preview));
        let (model_id, model_display_name) = model.map_or((None, None), |model| {
            (Some(model.id), Some(model.display_name))
        });
        let context = AgentContext {
            session_name,
            session_preview,
            model_id,
            model_display_name,
            agent_version,
            rate_limits,
            account,
            ..AgentContext::new("codex", observed_at)
        };
        Ok(AppServerObservation {
            context,
            account_usage,
        })
    }

    fn loaded_threads(&mut self) -> Result<Vec<String>, AppServerErr> {
        let mut loaded = Vec::new();
        let mut cursor = None;
        for _ in 0..LOADED_THREADS_MAX_PAGES {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({ "cursor": cursor }))
                .unwrap_or_else(|| json!({}));
            let result = self.transport.request("thread/loaded/list", params)?;
            let (mut ids, next_cursor) = parse_loaded_threads(&result)?;
            loaded.append(&mut ids);
            let Some(next) = next_cursor else {
                return Ok(loaded);
            };
            cursor = Some(next);
        }
        Err(AppServerErr::Protocol(format!(
            "thread/loaded/list: exceeded {LOADED_THREADS_MAX_PAGES} pages"
        )))
    }
}
