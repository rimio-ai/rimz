use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::Starter;
use super::seat_resolver::{
    AccountUnknownReason, ResolveSeatError, ResolvedSeat, RoomSelection, SeatReadinessStatus,
};
use crate::agents::{
    AgentState, MiddlewareFieldChange, MiddlewareStamp, MiddlewareValue, TierSkipReason,
};
use crate::config::tiers::TierWalkPass;
use crate::config::{MachineConfig, MiddlewareConfig, WorktreeConfig};
use crate::harness::ancestry;
use crate::harness::middleware::{
    Chain, ChainError, EvalOutcome, EvalTrace, FactKey, FactReader, HoldOutcome, LabelCount,
    MiddlewareChange, PlanFields, PlanPass, PlanPassReason, PlanReadiness, PlanUnavailableReason,
    PlanUnknownReason, RejectOutcome, RequestField, ResolvedPlan, changed_fields,
};
use crate::harness::middleware_data::DataRead;
use crate::harness::seat::SeatRequest;

mod log;
pub(super) use log::{AttemptMiddlewareLogger, MiddlewareHoldKey, SeatTraceEntry};
#[cfg(test)]
pub(super) use log::{MiddlewareLogRecord, capped_record, log_path};

#[derive(Debug)]
pub enum MiddlewareError {
    Reject {
        file: PathBuf,
        seat: String,
        reason: String,
        fixes: Vec<String>,
    },
    Hold {
        reason: String,
        key: String,
    },
    HoldTimeout {
        waited: Duration,
        hold: String,
        key: String,
    },
    Chain(ChainError),
    Refusal {
        source: anyhow::Error,
        changes: Vec<MiddlewareChange>,
    },
}

impl MiddlewareError {
    pub fn refusal(source: anyhow::Error, changes: Vec<MiddlewareChange>) -> Self {
        Self::Refusal { source, changes }
    }

    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Refusal { .. })
    }
}

pub fn is_launch_refusal_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<MiddlewareError>(),
            Some(
                MiddlewareError::Reject { .. }
                    | MiddlewareError::HoldTimeout { .. }
                    | MiddlewareError::Chain(_)
                    | MiddlewareError::Refusal { .. }
            )
        ) || matches!(
            cause.downcast_ref::<crate::config::ConfigErr>(),
            Some(crate::config::ConfigErr::UnreadableCore {
                action: crate::config::ConfigErr::LAUNCH_ACTION,
                ..
            })
        )
    })
}

impl fmt::Display for MiddlewareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reject {
                file,
                seat,
                reason,
                fixes,
            } => {
                write!(f, "middleware {} rejected {seat}: {reason}", file.display())?;
                for fix in fixes {
                    f.write_str("\n")?;
                    f.write_str(fix)?;
                }
                Ok(())
            }
            Self::Hold { reason, .. } => f.write_str(reason),
            Self::HoldTimeout { waited, hold, .. } => write!(
                f,
                "start held for {}: {hold}",
                crate::utils::time::format_duration_compact(*waited)
            ),
            Self::Chain(err) => err.fmt(f),
            Self::Refusal { changes, .. } => {
                f.write_str("after middleware ")?;
                for (index, change) in changes.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    write!(f, "{} changed ", change.file.display())?;
                    for (field_index, field) in change.fields.iter().enumerate() {
                        if field_index > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{field}")?;
                    }
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for MiddlewareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Chain(err) => err.source(),
            Self::Refusal { source, .. } => Some(source.as_ref()),
            Self::Reject { .. } | Self::Hold { .. } | Self::HoldTimeout { .. } => None,
        }
    }
}

pub(super) fn load_launch_chain(
    config: &MiddlewareConfig,
) -> std::result::Result<Chain, MiddlewareError> {
    if config.launch.is_empty() {
        return Ok(Chain::empty());
    }
    Chain::load(&crate::disk::paths::middleware_dir(), &config.launch)
        .map_err(MiddlewareError::Chain)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchOrigin {
    Typed,
    Agent,
    Loop,
    Workflow,
}

impl LaunchOrigin {
    fn resolve(starter: Starter, has_workflow: bool, has_loop: bool, has_caller: bool) -> Self {
        if matches!(starter, Starter::Workflow) || has_workflow {
            Self::Workflow
        } else if has_loop {
            Self::Loop
        } else if matches!(starter, Starter::Agent) || has_caller {
            Self::Agent
        } else {
            Self::Typed
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Agent => "agent",
            Self::Loop => "loop",
            Self::Workflow => "workflow",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct LaunchOriginContext {
    origin: LaunchOrigin,
    workflow: Option<WorkflowContext>,
    loop_task: Option<String>,
}

impl LaunchOriginContext {
    pub(super) fn resolve(
        starter: Starter,
        workflow_pin: Option<&crate::store::workflow_run::Pin>,
        loop_task: Option<&str>,
        fire_env: Option<&crate::harness::loop_task::FireEnv>,
        has_loop_fire: bool,
        has_caller: bool,
    ) -> Self {
        let workflow = resolve_workflow_context(workflow_pin);
        let loop_task = loop_task
            .or_else(|| fire_env.map(|fire| fire.task.as_str()))
            .map(str::to_owned);
        let origin = LaunchOrigin::resolve(
            starter,
            workflow.is_some(),
            has_loop_fire || loop_task.is_some(),
            has_caller,
        );
        Self {
            origin,
            workflow,
            loop_task,
        }
    }

    pub(super) const fn as_str(&self) -> &'static str {
        self.origin.as_str()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkflowContext {
    run: String,
    step: Option<String>,
}

fn resolve_workflow_context(
    pin: Option<&crate::store::workflow_run::Pin>,
) -> Option<WorkflowContext> {
    resolve_workflow_context_with_env(
        pin,
        ancestry::workflow_run_env(),
        crate::utils::env::var("RIMZ_WORKFLOW_STEP").ok(),
    )
}

fn resolve_workflow_context_with_env(
    pin: Option<&crate::store::workflow_run::Pin>,
    env_run: Option<String>,
    env_step: Option<String>,
) -> Option<WorkflowContext> {
    if let Some(pin) = pin {
        return Some(WorkflowContext {
            run: pin.run.to_string(),
            step: Some(format!("{}.{}", pin.step, pin.attempt)),
        });
    }
    let run = env_run?;
    let step = env_step
        .map(|raw| raw.trim().to_owned())
        .filter(|value| !value.is_empty());
    Some(WorkflowContext { run, step })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CallerContext {
    profile: Option<String>,
    kind: String,
    account: String,
    mode: Option<String>,
    isolation: Option<String>,
}

fn caller_context(agent: &AgentState) -> CallerContext {
    CallerContext {
        profile: agent
            .profile
            .as_deref()
            .map(crate::config::public_profile_name)
            .map(str::to_owned),
        kind: agent.kind.to_string(),
        account: agent.login.clone().unwrap_or_default().to_string(),
        mode: agent.mode.map(|mode| mode.to_string()),
        isolation: agent
            .effective_isolation
            .or(agent.isolation)
            .map(|isolation| isolation.to_string()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeatSourceContext {
    address: String,
    kind: String,
    account: String,
    profile: Option<String>,
    labels: BTreeSet<String>,
}

pub(super) fn seat_source_context(agent: &AgentState, peers: &[AgentState]) -> SeatSourceContext {
    let peer_refs: Vec<&AgentState> = peers
        .iter()
        .filter(|peer| !peer.is_provider_subagent())
        .collect();
    SeatSourceContext {
        address: crate::address::agent_handle(agent, &peer_refs, true),
        kind: agent.kind.to_string(),
        account: agent.login.clone().unwrap_or_default().to_string(),
        profile: agent
            .profile
            .as_deref()
            .map(crate::config::public_profile_name)
            .map(str::to_owned),
        labels: agent.labels.clone(),
    }
}

fn launch_paths(
    cwd: Option<&Path>,
    workspace: &crate::ResolvedWorkspace,
    worktree_config: &WorktreeConfig,
    worktree_name: Option<&str>,
) -> Result<(PathBuf, PathBuf, Option<String>)> {
    let checkout = if let Some(worktree) =
        super::existing_launch_worktree(workspace, worktree_config, worktree_name)?
    {
        std::fs::canonicalize(&worktree.worktree_root).unwrap_or(worktree.worktree_root)
    } else if let Some(name) = worktree_name {
        super::reconcile::cohort_worktree_path(workspace, worktree_config, name)?
    } else if workspace.worktree_root.is_dir() {
        workspace.worktree_root.clone()
    } else {
        workspace.project_root.clone()
    };
    let launch_cwd = cwd
        .map(Path::to_path_buf)
        .unwrap_or_else(|| checkout.clone());
    Ok((launch_cwd, checkout, worktree_name.map(str::to_owned)))
}

pub(super) enum LaunchCtxPaths<'a> {
    Pending {
        cwd: Option<&'a Path>,
        workspace: &'a crate::ResolvedWorkspace,
        worktree_config: &'a WorktreeConfig,
        worktree_name: Option<&'a str>,
    },
    Settled {
        checkout: &'a Path,
        worktree_name: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
pub(super) struct LaunchFactScope<'a> {
    pub(super) runtime: &'a crate::RuntimePaths,
    pub(super) state: &'a crate::StatePaths,
    pub(super) workspace: &'a crate::ResolvedWorkspace,
    pub(super) machine: &'a MachineConfig,
    pub(super) room_accounts: &'a RoomSelection,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ReadingMemoKey {
    checkout: Option<PathBuf>,
    key: String,
    provider: Option<String>,
    account: Option<String>,
}

#[derive(Default)]
pub(super) struct AttemptFactMemo {
    properties: BTreeMap<(Option<PathBuf>, String), Value>,
    readings: BTreeMap<ReadingMemoKey, Option<String>>,
    ci_source: Option<crate::harness::when::CiSource>,
    label_census: Option<crate::harness::throttle::LabelCensus>,
    launch_starts: Option<crate::harness::throttle::LaunchStarts>,
    accepted_labels: BTreeMap<String, usize>,
    data: BTreeMap<String, DataRead>,
}

impl AttemptFactMemo {
    fn record_accepted_labels(&mut self, labels: &BTreeSet<String>) {
        for label in labels {
            let entry = self.accepted_labels.entry(label.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    fn accepted_label_count(&self, key: &str) -> usize {
        self.accepted_labels.get(key).copied().unwrap_or(0)
    }

    pub(super) fn take_label_census(&mut self) -> Option<crate::harness::throttle::LabelCensus> {
        self.label_census.take()
    }

    pub(super) fn take_launch_starts(&mut self) -> Option<crate::harness::throttle::LaunchStarts> {
        self.launch_starts.take()
    }
}

trait MachineHost {
    fn pressure(
        &self,
        resource: crate::proc::pressure::Resource,
    ) -> Option<crate::proc::pressure::Pressure>;
    fn memory_available_bytes(&self) -> Option<u64>;
    fn disk_free_bytes(&self, checkout: &Path) -> Option<u64>;
    fn label_census(
        &self,
        _exclude_launch: Option<&crate::ids::AgentSessionId>,
    ) -> crate::harness::throttle::LabelCensus {
        crate::harness::throttle::LabelCensus::default()
    }
    fn launch_starts(&self) -> crate::harness::throttle::LaunchStarts {
        crate::harness::throttle::LaunchStarts::default()
    }
    fn account_agents(
        &self,
        _now: jiff::Timestamp,
    ) -> Option<BTreeMap<crate::ids::LoginKey, crate::room::LoginLiveAgents>> {
        None
    }
}

struct SystemMachineHost;

impl MachineHost for SystemMachineHost {
    fn pressure(
        &self,
        resource: crate::proc::pressure::Resource,
    ) -> Option<crate::proc::pressure::Pressure> {
        crate::proc::pressure::read(resource).ok()
    }

    fn memory_available_bytes(&self) -> Option<u64> {
        crate::proc::memory::sample()
            .ok()
            .map(|mem| mem.available_bytes)
    }

    fn disk_free_bytes(&self, checkout: &Path) -> Option<u64> {
        if !checkout.exists() {
            return None;
        }
        crate::disk::usage::disk_space(checkout)
            .ok()
            .map(|space| space.free)
    }

    fn label_census(
        &self,
        exclude_launch: Option<&crate::ids::AgentSessionId>,
    ) -> crate::harness::throttle::LabelCensus {
        crate::harness::throttle::label_census(exclude_launch)
    }

    fn launch_starts(&self) -> crate::harness::throttle::LaunchStarts {
        crate::harness::throttle::launch_starts()
    }

    fn account_agents(
        &self,
        now: jiff::Timestamp,
    ) -> Option<BTreeMap<crate::ids::LoginKey, crate::room::LoginLiveAgents>> {
        crate::room::known_agents_by_login(now)
            .inspect_err(|err| {
                tracing::warn!("leaving the agent fields of ctx.accounts null: {err}");
            })
            .ok()
    }
}

const _: () = assert!(
    crate::harness::middleware::LimitWindow::MAX.as_secs()
        == crate::harness::throttle::LAUNCH_START_RETENTION.as_secs()
        && crate::harness::middleware::LimitWindow::MAX.subsec_nanos()
            == crate::harness::throttle::LAUNCH_START_RETENTION.subsec_nanos()
);

const PROPERTY_FACTS: &[&str] = &["accounts", "agents", "machine"];

fn pressure_number(value: f32) -> serde_json::Number {
    let normalized = if value == 0.0 { 0.0 } else { value };
    normalized
        .to_string()
        .parse()
        .expect("proc::pressure::parse_pressure rejects non-finite PSI values")
}

fn pressure_json(reading: Option<crate::proc::pressure::Pressure>) -> Value {
    let Some(pressure) = reading else {
        return Value::Null;
    };
    json!({
        "avg10": pressure_number(pressure.avg10),
        "avg60": pressure_number(pressure.avg60),
    })
}

#[derive(serde::Serialize)]
struct ContextAccountRow {
    #[serde(flatten)]
    cached: crate::sidebar::enrich::accounts::CachedAccountRow,
    #[serde(flatten)]
    selection: crate::room::AccountSelection,
    #[serde(flatten)]
    live: crate::room::AccountAgents,
}

pub(super) struct LaunchFactReader<'a> {
    scope: LaunchFactScope<'a>,
    checkout: PathBuf,
    now: jiff::Timestamp,
    memo: Rc<RefCell<AttemptFactMemo>>,
    windows: crate::harness::when::WindowReadings<'a>,
    machine_host: Box<dyn MachineHost + 'a>,
    overrides: Option<&'a ContextOverride>,
    exclude_launch: Option<&'a crate::ids::AgentSessionId>,
    enforce_limits: bool,
}

struct CanonicalReading {
    key: crate::harness::when::WhenKey,
    is_window: bool,
    provider: Option<crate::ids::AgentKind>,
    account: Option<crate::ids::LoginName>,
    fact: FactKey,
}

fn canonicalize_reading(
    raw_key: &str,
    raw_provider: Option<&str>,
    raw_account: Option<&str>,
) -> std::result::Result<CanonicalReading, String> {
    let key = crate::harness::when::WhenKey::parse(raw_key)
        .map_err(|err| format!("invalid reading key `{raw_key}`: {}", err.fix()))?;
    let is_window = key.as_str().starts_with("window.");
    let (provider, account) = if is_window {
        let provider = match raw_provider {
            Some(raw) => {
                let def = crate::agents::find_definition(raw)
                    .ok_or_else(|| format!("unknown provider `{raw}` in `ctx.reading`"))?;
                Some(crate::ids::AgentKind::new_unchecked(def.spec().kind))
            }
            None => None,
        };
        let account = match raw_account {
            Some(raw) => Some(
                raw.parse::<crate::ids::LoginName>()
                    .map_err(|err| format!("invalid account `{raw}` in `ctx.reading`: {err}"))?,
            ),
            None => None,
        };
        (provider, account)
    } else {
        (None, None)
    };
    let fact = FactKey::Reading {
        key: key.as_str().to_owned(),
        provider: provider.as_ref().map(|kind| kind.as_str().to_owned()),
        account: account.as_ref().map(|login| login.as_str().to_owned()),
    };
    Ok(CanonicalReading {
        key,
        is_window,
        provider,
        account,
        fact,
    })
}

impl<'a> LaunchFactReader<'a> {
    pub(super) fn new(
        scope: LaunchFactScope<'a>,
        checkout: PathBuf,
        now: jiff::Timestamp,
        memo: Rc<RefCell<AttemptFactMemo>>,
    ) -> Self {
        let windows = crate::harness::when::WindowReadings::with_config(
            Some(scope.runtime),
            scope.state,
            Some(&scope.workspace.project_root),
            scope.machine,
            now,
        );
        Self {
            scope,
            checkout,
            now,
            memo,
            windows,
            machine_host: Box::new(SystemMachineHost),
            overrides: None,
            exclude_launch: None,
            enforce_limits: true,
        }
    }

    pub(super) fn with_overrides(mut self, overrides: Option<&'a ContextOverride>) -> Self {
        self.overrides = overrides;
        self
    }

    pub(super) fn with_exclude_launch(
        mut self,
        exclude_launch: Option<&'a crate::ids::AgentSessionId>,
    ) -> Self {
        self.exclude_launch = exclude_launch;
        self
    }

    pub(super) fn with_enforce_limits(mut self, enforce_limits: bool) -> Self {
        self.enforce_limits = enforce_limits;
        self
    }

    #[cfg(test)]
    fn with_machine_host(mut self, host: impl MachineHost + 'a) -> Self {
        self.machine_host = Box::new(host);
        self
    }

    fn memo_property(
        &mut self,
        checkout: Option<PathBuf>,
        name: &str,
        compute: impl FnOnce(&mut Self) -> std::result::Result<Value, String>,
    ) -> std::result::Result<Value, String> {
        let key = (checkout, name.to_owned());
        if let Some(cached) = self.memo.borrow().properties.get(&key) {
            return Ok(cached.clone());
        }
        let value = compute(self)?;
        self.memo.borrow_mut().properties.insert(key, value.clone());
        Ok(value)
    }

    fn read_property(&mut self, name: &str) -> std::result::Result<Value, String> {
        match name {
            "accounts" => self.memo_property(None, "accounts", |reader| reader.read_accounts()),
            "agents" => self.memo_property(None, "agents", |reader| reader.read_agents()),
            "machine" => {
                let checkout = self.checkout.clone();
                self.memo_property(
                    Some(checkout),
                    "machine",
                    |reader| Ok(reader.read_machine()),
                )
            }
            other => Err(format!("unknown context fact `{other}`")),
        }
    }

    fn read_accounts(&self) -> std::result::Result<Value, String> {
        let inventory = self.machine_host.account_agents(self.now);
        let rows: Vec<_> = crate::sidebar::enrich::accounts::read_cached_account_rows(
            self.scope.runtime,
            self.scope.machine,
            self.now,
        )
        .into_iter()
        .map(|cached| ContextAccountRow {
            selection: crate::room::AccountSelection::of(
                self.scope.room_accounts.as_ref(),
                &cached.account,
            ),
            live: crate::room::AccountAgents::of(inventory.as_ref(), &cached.account),
            cached,
        })
        .collect();
        serde_json::to_value(rows).map_err(|err| format!("serializing `ctx.accounts`: {err}"))
    }

    fn read_agents(&self) -> std::result::Result<Value, String> {
        let mut reader = crate::sidebar::consumer::PublishedSnapshotReader::new(
            self.scope.runtime.clone(),
            self.scope.workspace.session_name.clone(),
            None,
        );
        let Ok(snapshot) = reader.read_with_config(
            self.scope.state,
            std::sync::Arc::new(self.scope.machine.clone()),
        ) else {
            return Ok(Value::Null);
        };
        let store =
            crate::Store::open_existing(self.scope.state.clone(), self.scope.runtime.clone());
        let demotion = crate::harness::auto_continue::park_demotion(
            store.as_ref(),
            self.scope.state,
            self.scope.runtime,
            self.scope.machine,
            &snapshot.agents,
            snapshot.resume_outcomes.as_deref().unwrap_or_default(),
            self.now,
        );
        let address_reader = crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        };
        let query = crate::address::selector::Query::default();
        let rows = crate::address::selector::rows_in_scope(
            &snapshot,
            None,
            crate::address::selector::LaneScope::Room,
            &query,
            &demotion,
            &address_reader,
            self.now,
        );
        let audit = store
            .as_ref()
            .and_then(|store| {
                store
                    .runtime_projection(crate::RuntimeScope::Audit)
                    .ok()
                    .map(|projection| projection.agents)
            })
            .unwrap_or_default();
        let agents: Vec<&AgentState> = rows
            .iter()
            .map(crate::address::selector::AgentRow::agent)
            .collect();
        let row_refs: Vec<&crate::address::selector::AgentRow<'_>> = rows.iter().collect();
        let refs = audit.iter().collect::<Vec<_>>();
        let lifetimes = crate::worktree::lane_lifetimes(refs.iter().copied());
        let slots = crate::agents::attribution::slot_groups(&refs, &lifetimes);
        let active_secs = crate::store::active_time::display_secs_for_keys(
            self.scope.runtime,
            agents
                .iter()
                .flat_map(|agent| {
                    crate::sidebar::enrich::agents::slot_records_for_agent(&slots, agent)
                })
                .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
            self.now,
            self.scope.machine.agents.attention.active_grace_secs.get(),
        );
        let report = crate::sidebar::enrich::agents::build_list_report(
            &demotion,
            &snapshot,
            &row_refs,
            self.now,
            Some(self.scope.runtime),
            &slots,
            &active_secs,
            None,
        );
        let entries = crate::sidebar::enrich::agents::middleware_agent_rows(&report)
            .map_err(|err| format!("serializing `ctx.agents`: {err}"))?;
        Ok(Value::Array(entries))
    }

    fn read_machine(&self) -> Value {
        use crate::proc::pressure::Resource;
        json!({
            "pressure": {
                "cpu": pressure_json(self.machine_host.pressure(Resource::Cpu)),
                "io": pressure_json(self.machine_host.pressure(Resource::Io)),
                "memory": pressure_json(self.machine_host.pressure(Resource::Memory)),
            },
            "memory_available_bytes": self.machine_host.memory_available_bytes(),
            "disk_free_bytes": self.machine_host.disk_free_bytes(&self.checkout),
        })
    }

    fn read_reading(
        &mut self,
        raw_key: &str,
        raw_provider: Option<&str>,
        raw_account: Option<&str>,
    ) -> std::result::Result<(FactKey, Value), String> {
        let canonical = canonicalize_reading(raw_key, raw_provider, raw_account)?;
        if let Some(value) = self
            .overrides
            .and_then(|overrides| overrides.lookup_reading(&canonical))
        {
            return Ok((canonical.fact, value));
        }
        let memo_key = ReadingMemoKey {
            checkout: (!canonical.is_window).then(|| self.checkout.clone()),
            key: canonical.key.as_str().to_owned(),
            provider: canonical
                .provider
                .as_ref()
                .map(|kind| kind.as_str().to_owned()),
            account: canonical
                .account
                .as_ref()
                .map(|login| login.as_str().to_owned()),
        };
        if let Some(cached) = self.memo.borrow().readings.get(&memo_key) {
            return Ok((
                canonical.fact,
                match cached {
                    Some(value) => Value::String(value.clone()),
                    None => Value::Null,
                },
            ));
        }
        let reading = {
            let mut memo = self.memo.borrow_mut();
            let ci_source = if canonical.key.reads_forge() {
                Some(memo.ci_source.get_or_insert_with(|| {
                    crate::harness::when::CiSource::read(self.scope.runtime)
                }))
            } else {
                None
            };
            let ci_ref = ci_source.map(|source| &*source);
            crate::harness::when::read_key_cached(
                &canonical.key,
                &self.checkout,
                ci_ref,
                canonical.provider.as_ref(),
                canonical.account.as_ref(),
                &self.windows,
            )
        };
        self.memo
            .borrow_mut()
            .readings
            .insert(memo_key, reading.clone());
        Ok((
            canonical.fact,
            match reading {
                Some(value) => Value::String(value),
                None => Value::Null,
            },
        ))
    }

    fn read_data(&mut self, name: &str) -> std::result::Result<(FactKey, Value), String> {
        if let Some(given) = self
            .overrides
            .and_then(|overrides| overrides.data.get(name))
        {
            return Ok(data_reply(name, &given.resolve(self.now)));
        }
        if let Some(read) = self.memo.borrow().data.get(name) {
            return Ok(data_reply(name, read));
        }
        let source = self
            .scope
            .machine
            .middleware
            .data
            .get(name)
            .ok_or_else(|| format!("unknown data source `{name}`"))?;
        let read = crate::harness::middleware_data::read(name, source, self.now);
        let reply = data_reply(name, &read);
        self.memo.borrow_mut().data.insert(name.to_owned(), read);
        Ok(reply)
    }
}

fn data_reply(name: &str, read: &DataRead) -> (FactKey, Value) {
    (
        FactKey::Data {
            name: name.to_owned(),
            error: read.error.clone(),
        },
        json!({
            "value": read.value,
            "readAt": read.read_at.map(|at| at.to_string()),
            "ageMs": read.age_ms,
            "error": read.error,
        }),
    )
}

impl FactReader for LaunchFactReader<'_> {
    fn properties(&self) -> &'static [&'static str] {
        PROPERTY_FACTS
    }

    fn data_sources(&self) -> Vec<String> {
        let mut names: BTreeSet<&String> = self.scope.machine.middleware.data.keys().collect();
        if let Some(overrides) = self.overrides {
            names.extend(overrides.data.keys());
        }
        names.into_iter().cloned().collect()
    }

    fn read(&mut self, fact: &FactKey) -> std::result::Result<(FactKey, Value), String> {
        match fact {
            FactKey::Property(name) => {
                if let Some(overlay) = self
                    .overrides
                    .and_then(|overrides| overrides.properties.get(name))
                {
                    if overlay.is_object() {
                        let base = self.read_property(name)?;
                        return Ok((fact.clone(), merge_json(base, overlay)));
                    }
                    return Ok((fact.clone(), overlay.clone()));
                }
                Ok((fact.clone(), self.read_property(name)?))
            }
            FactKey::Reading {
                key,
                provider,
                account,
            } => self.read_reading(key, provider.as_deref(), account.as_deref()),
            FactKey::Count { key, per } => {
                let parsed_per = per
                    .as_deref()
                    .map(crate::harness::middleware::LimitWindow::parse)
                    .transpose()?;
                let count = self.read_count(key, parsed_per)?;
                Ok((
                    FactKey::Count {
                        key: key.clone(),
                        per: parsed_per.map(crate::harness::middleware::LimitWindow::canonical),
                    },
                    Value::from(count.total()),
                ))
            }
            FactKey::Data { name, .. } => self.read_data(name),
        }
    }

    fn read_count(
        &mut self,
        raw_key: &str,
        per: Option<crate::harness::middleware::LimitWindow>,
    ) -> std::result::Result<LabelCount, String> {
        crate::harness::middleware::validate_label_key(raw_key)?;
        let external = match per {
            None => {
                if let Some(overridden) = self
                    .overrides
                    .and_then(|overrides| overrides.lookup_count(raw_key))
                {
                    overridden
                } else {
                    let mut memo = self.memo.borrow_mut();
                    let census = memo
                        .label_census
                        .get_or_insert_with(|| self.machine_host.label_census(self.exclude_launch));
                    census.count(raw_key)
                }
            }
            Some(window) => {
                if let Some(overridden) = self
                    .overrides
                    .and_then(|overrides| overrides.lookup_starts(raw_key, window))
                {
                    overridden
                } else {
                    let now_ms = u64::try_from(self.now.as_millisecond()).unwrap_or(0);
                    let mut memo = self.memo.borrow_mut();
                    let starts = memo
                        .launch_starts
                        .get_or_insert_with(|| self.machine_host.launch_starts());
                    starts.count(raw_key, window.as_duration(), now_ms)
                }
            }
        };
        let earlier_seats = self.memo.borrow().accepted_label_count(raw_key);
        Ok(LabelCount {
            external,
            earlier_seats,
        })
    }

    fn enforce_limits(&self) -> bool {
        self.enforce_limits
    }
}

const VALID_CONTEXT_KEYS: &[&str] = &[
    "origin", "loop", "workflow", "caller", "launch", "seat", "now", "accounts", "agents",
    "machine", "reading", "counts", "starts", "data",
];

const DATA_OVERRIDE_FIELDS: &[&str] = &["value", "readAt", "ageMs", "error"];

#[derive(Clone, Debug, Default, PartialEq)]
struct DataOverride {
    value: Option<Value>,
    read_at: Option<jiff::Timestamp>,
    age_ms: Option<u64>,
    error: Option<String>,
}

impl DataOverride {
    fn parse(name: &str, raw: &Value) -> std::result::Result<Self, String> {
        let fields = raw.as_object().ok_or_else(|| {
            format!(
                "context data `{name}` must be an object with fields {}",
                DATA_OVERRIDE_FIELDS.join(", ")
            )
        })?;
        let mut parsed = Self::default();
        for (field, value) in fields {
            match (field.as_str(), value) {
                (known, Value::Null) if DATA_OVERRIDE_FIELDS.contains(&known) => {}
                ("value", value) => parsed.value = Some(value.clone()),
                ("readAt", value) => {
                    let read_at = value
                        .as_str()
                        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
                        .ok_or_else(|| {
                            format!(
                                "context data `{name}` field `readAt` must be an RFC 3339 timestamp string"
                            )
                        })?;
                    parsed.read_at = Some(read_at);
                }
                ("ageMs", value) => {
                    let age_ms = value.as_u64().ok_or_else(|| {
                        format!(
                            "context data `{name}` field `ageMs` must be a non-negative integer"
                        )
                    })?;
                    parsed.age_ms = Some(age_ms);
                }
                ("error", value) => {
                    let error = value.as_str().ok_or_else(|| {
                        format!("context data `{name}` field `error` must be a string")
                    })?;
                    parsed.error = Some(error.to_owned());
                }
                _ => {
                    return Err(format!(
                        "unknown field `{field}` in context data `{name}`; valid fields are: {}",
                        DATA_OVERRIDE_FIELDS.join(", ")
                    ));
                }
            }
        }
        Ok(parsed)
    }

    fn resolve(&self, now: jiff::Timestamp) -> DataRead {
        let read_at = self.read_at.or_else(|| match self.age_ms {
            Some(age) => i64::try_from(age)
                .ok()
                .and_then(|ms| now.checked_sub(jiff::SignedDuration::from_millis(ms)).ok()),
            None => self.value.is_some().then_some(now),
        });
        DataRead {
            value: self.value.clone(),
            age_ms: self.age_ms.or_else(|| {
                read_at.map(|read_at| {
                    u64::try_from(now.duration_since(read_at).as_millis()).unwrap_or(0)
                })
            }),
            read_at,
            last_attempt_at: None,
            error: self.error.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadingOverride {
    Scalar(Option<String>),
    ByWindowTarget(BTreeMap<(String, Option<String>), Option<String>>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ContextOverride {
    eager: serde_json::Map<String, Value>,
    properties: BTreeMap<String, Value>,
    readings: BTreeMap<String, ReadingOverride>,
    counts: BTreeMap<String, usize>,
    starts: BTreeMap<String, BTreeMap<crate::harness::middleware::LimitWindow, usize>>,
    data: BTreeMap<String, DataOverride>,
    now: Option<jiff::Timestamp>,
}

impl ContextOverride {
    pub(super) fn parse(map: &serde_json::Map<String, Value>) -> std::result::Result<Self, String> {
        let mut eager = serde_json::Map::new();
        let mut properties = BTreeMap::new();
        let mut readings = BTreeMap::new();
        let mut counts = BTreeMap::new();
        let mut starts = BTreeMap::new();
        let mut data = BTreeMap::new();
        let mut now = None;
        for (key, value) in map {
            if !VALID_CONTEXT_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "unknown context key `{key}`; valid keys are: {}",
                    VALID_CONTEXT_KEYS.join(", ")
                ));
            }
            match key.as_str() {
                "now" => {
                    let raw = value.as_str().ok_or_else(|| {
                        "context `now` must be an RFC 3339 timestamp string".to_owned()
                    })?;
                    let ts = raw.parse::<jiff::Timestamp>().map_err(|err| {
                        format!("context `now` must be an RFC 3339 timestamp string: {err}")
                    })?;
                    now = Some(ts);
                    eager.insert(key.clone(), value.clone());
                }
                "reading" => {
                    let obj = value
                        .as_object()
                        .ok_or_else(|| "context `reading` must be a JSON object".to_owned())?;
                    for (raw_key, raw_value) in obj {
                        let parsed =
                            crate::harness::when::WhenKey::parse(raw_key).map_err(|err| {
                                format!("invalid context reading key `{raw_key}`: {}", err.fix())
                            })?;
                        let canonical = parsed.as_str().to_owned();
                        if readings.contains_key(&canonical) {
                            return Err(format!("duplicate context reading key `{canonical}`"));
                        }
                        let is_window = canonical.starts_with("window.");
                        let entry = match raw_value {
                            Value::Null => ReadingOverride::Scalar(None),
                            Value::String(text) => ReadingOverride::Scalar(Some(text.clone())),
                            Value::Object(targets) if is_window => {
                                let mut by_target = BTreeMap::new();
                                for (target_key, target_value) in targets {
                                    let pair = parse_window_override_target(raw_key, target_key)?;
                                    if by_target.contains_key(&pair) {
                                        return Err(format!(
                                            "duplicate target `{target_key}` in context reading `{raw_key}`"
                                        ));
                                    }
                                    let mapped = match target_value {
                                        Value::Null => None,
                                        Value::String(text) => Some(text.clone()),
                                        _ => {
                                            return Err(format!(
                                                "context reading `{raw_key}` target `{target_key}` must be a string or null"
                                            ));
                                        }
                                    };
                                    by_target.insert(pair, mapped);
                                }
                                ReadingOverride::ByWindowTarget(by_target)
                            }
                            _ if is_window => {
                                return Err(format!(
                                    "context reading `{raw_key}` must be a string, null, or object of provider targets"
                                ));
                            }
                            _ => {
                                return Err(format!(
                                    "context reading `{raw_key}` must be a string or null"
                                ));
                            }
                        };
                        readings.insert(canonical, entry);
                    }
                }
                "counts" => {
                    let obj = value
                        .as_object()
                        .ok_or_else(|| "context `counts` must be a JSON object".to_owned())?;
                    for (raw_key, raw_value) in obj {
                        crate::harness::middleware::validate_label_key(raw_key).map_err(|err| {
                            format!("invalid context count key `{raw_key}`: {err}")
                        })?;
                        let count = raw_value
                            .as_u64()
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| {
                                format!("context count `{raw_key}` must be a non-negative integer")
                            })?;
                        counts.insert(raw_key.clone(), count);
                    }
                }
                "starts" => {
                    let obj = value
                        .as_object()
                        .ok_or_else(|| "context `starts` must be a JSON object".to_owned())?;
                    for (raw_key, raw_windows) in obj {
                        crate::harness::middleware::validate_label_key(raw_key).map_err(|err| {
                            format!("invalid context starts key `{raw_key}`: {err}")
                        })?;
                        let windows_obj = raw_windows.as_object().ok_or_else(|| {
                            format!(
                                "context starts `{raw_key}` must be a JSON object mapping windows to counts"
                            )
                        })?;
                        let mut parsed_windows = BTreeMap::new();
                        for (raw_window, raw_count) in windows_obj {
                            let window = crate::harness::middleware::LimitWindow::parse(raw_window)
                                .map_err(|err| {
                                    format!(
                                        "invalid window `{raw_window}` in context starts `{raw_key}`: {err}"
                                    )
                                })?;
                            if parsed_windows.contains_key(&window) {
                                return Err(format!(
                                    "duplicate window `{window}` in context starts `{raw_key}`"
                                ));
                            }
                            let count = raw_count
                                .as_u64()
                                .and_then(|value| usize::try_from(value).ok())
                                .ok_or_else(|| {
                                    format!(
                                        "context starts `{raw_key}` window `{raw_window}` must be a non-negative integer"
                                    )
                                })?;
                            parsed_windows.insert(window, count);
                        }
                        starts.insert(raw_key.clone(), parsed_windows);
                    }
                }
                "data" => {
                    let obj = value
                        .as_object()
                        .ok_or_else(|| "context `data` must be a JSON object".to_owned())?;
                    for (name, raw) in obj {
                        MiddlewareConfig::validate_data_name(name)
                            .map_err(|rule| format!("context data source name `{name}` {rule}"))?;
                        data.insert(name.clone(), DataOverride::parse(name, raw)?);
                    }
                }
                name if PROPERTY_FACTS.contains(&name) => {
                    properties.insert(key.clone(), value.clone());
                }
                _ => {
                    eager.insert(key.clone(), value.clone());
                }
            }
        }
        Ok(Self {
            eager,
            properties,
            readings,
            counts,
            starts,
            data,
            now,
        })
    }

    pub(super) fn now(&self) -> Option<jiff::Timestamp> {
        self.now
    }

    pub(super) fn lookup_starts(
        &self,
        key: &str,
        per: crate::harness::middleware::LimitWindow,
    ) -> Option<usize> {
        self.starts.get(key)?.get(&per).copied()
    }

    fn apply_eager(&self, base: Value) -> Value {
        if self.eager.is_empty() {
            return base;
        }
        merge_json(base, &Value::Object(self.eager.clone()))
    }

    fn lookup_reading(&self, canonical: &CanonicalReading) -> Option<Value> {
        let entry = self.readings.get(canonical.key.as_str())?;
        match entry {
            ReadingOverride::Scalar(value) => Some(match value {
                Some(text) => Value::String(text.clone()),
                None => Value::Null,
            }),
            ReadingOverride::ByWindowTarget(targets) => {
                let provider = canonical.provider.as_ref()?.as_str().to_owned();
                let account = canonical
                    .account
                    .as_ref()
                    .map(|login| login.as_str().to_owned());
                let value = targets.get(&(provider, account))?;
                Some(match value {
                    Some(text) => Value::String(text.clone()),
                    None => Value::Null,
                })
            }
        }
    }

    fn lookup_count(&self, key: &str) -> Option<usize> {
        self.counts.get(key).copied()
    }
}

fn parse_window_override_target(
    raw_key: &str,
    target_key: &str,
) -> std::result::Result<(String, Option<String>), String> {
    match target_key.split_once('@') {
        Some((raw_provider, raw_account)) => {
            let def = crate::agents::find_definition(raw_provider).ok_or_else(|| {
                format!("unknown provider `{raw_provider}` in context reading `{raw_key}`")
            })?;
            let login = raw_account
                .parse::<crate::ids::LoginName>()
                .map_err(|err| {
                    format!("invalid account `{raw_account}` in context reading `{raw_key}`: {err}")
                })?;
            Ok((def.spec().kind.to_owned(), Some(login.as_str().to_owned())))
        }
        None => {
            let def = crate::agents::find_definition(target_key).ok_or_else(|| {
                format!("unknown provider `{target_key}` in context reading `{raw_key}`")
            })?;
            Ok((def.spec().kind.to_owned(), None))
        }
    }
}

fn merge_json(base: Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(mut base_map), Value::Object(overlay_map)) => {
            for (key, value) in overlay_map {
                let merged = match base_map.remove(key) {
                    Some(existing) => merge_json(existing, value),
                    None => value.clone(),
                };
                base_map.insert(key.clone(), merged);
            }
            Value::Object(base_map)
        }
        (_, other) => other.clone(),
    }
}

pub(super) struct LaunchCtxParams<'a, 'f> {
    pub(super) origin: &'a LaunchOriginContext,
    pub(super) caller: Option<&'a AgentState>,
    pub(super) paths: LaunchCtxPaths<'a>,
    pub(super) facts: LaunchFactScope<'f>,
    pub(super) fact_memo: Option<Rc<RefCell<AttemptFactMemo>>>,
    pub(super) now: jiff::Timestamp,
    pub(super) context_override: Option<&'f ContextOverride>,
    pub(super) exclude_launch: Option<&'f crate::ids::AgentSessionId>,
}

pub(super) struct LaunchCtxInput<'f> {
    origin: LaunchOrigin,
    loop_task: Option<String>,
    workflow: Option<WorkflowContext>,
    caller: Option<CallerContext>,
    cwd: PathBuf,
    checkout: PathBuf,
    worktree: Option<String>,
    now: jiff::Timestamp,
    fact_scope: LaunchFactScope<'f>,
    fact_memo: Rc<RefCell<AttemptFactMemo>>,
    context_override: Option<&'f ContextOverride>,
    exclude_launch: Option<&'f crate::ids::AgentSessionId>,
    cohort_probe: Option<&'f super::reconcile::CohortPresenceProbe<'f>>,
}

impl<'f> LaunchCtxInput<'f> {
    pub(super) fn with_cohort_probe(
        mut self,
        probe: &'f super::reconcile::CohortPresenceProbe<'f>,
    ) -> Self {
        self.cohort_probe = Some(probe);
        self
    }

    pub(super) fn cohort_present(
        &self,
        layout: &crate::harness::spec::LayoutSpec,
        team_name: Option<&str>,
        qualified_spec: Option<&str>,
    ) -> bool {
        self.cohort_probe.is_some_and(|probe| {
            probe
                .is_present(layout, team_name, qualified_spec)
                .unwrap_or(false)
        })
    }

    pub(super) fn take_label_census(&self) -> Option<crate::harness::throttle::LabelCensus> {
        self.fact_memo.borrow_mut().take_label_census()
    }

    pub(super) fn take_launch_starts(&self) -> Option<crate::harness::throttle::LaunchStarts> {
        self.fact_memo.borrow_mut().take_launch_starts()
    }
}

pub(super) fn build_launch_ctx_input<'f>(
    chain: &Chain,
    params: LaunchCtxParams<'_, 'f>,
) -> Result<Option<LaunchCtxInput<'f>>> {
    if chain.is_empty() {
        return Ok(None);
    }
    let (cwd, checkout, worktree) = match params.paths {
        LaunchCtxPaths::Pending {
            cwd,
            workspace,
            worktree_config,
            worktree_name,
        } => launch_paths(cwd, workspace, worktree_config, worktree_name)?,
        LaunchCtxPaths::Settled {
            checkout,
            worktree_name,
        } => {
            let checkout =
                std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.to_path_buf());
            let worktree = worktree_name.map(str::to_owned).or_else(|| {
                crate::worktree::read_marker_from_checkout_metadata(&checkout)
                    .ok()
                    .flatten()
                    .map(|marker| marker.name)
            });
            (checkout.clone(), checkout, worktree)
        }
    };
    let caller = params.caller.map(caller_context);
    let fact_memo = params.fact_memo.unwrap_or_default();
    Ok(Some(LaunchCtxInput {
        origin: params.origin.origin,
        loop_task: params.origin.loop_task.clone(),
        workflow: params.origin.workflow.clone(),
        caller,
        cwd,
        checkout,
        worktree,
        now: params.now,
        fact_scope: params.facts,
        fact_memo,
        context_override: params.context_override,
        exclude_launch: params.exclude_launch,
        cohort_probe: None,
    }))
}

pub(super) struct SeatCtxBuilder<'a> {
    input: &'a LaunchCtxInput<'a>,
    team: Option<String>,
    seats: Vec<(Value, Value)>,
    facts: LaunchFactReader<'a>,
}

impl<'a> SeatCtxBuilder<'a> {
    pub(super) fn new(
        input: &'a LaunchCtxInput<'a>,
        team: Option<&str>,
        base_requests: &[SeatRequest],
    ) -> Result<Self> {
        let mut seats = Vec::with_capacity(base_requests.len());
        for request in base_requests {
            seats.push((serde_json::to_value(request)?, Value::Null));
        }
        let facts = LaunchFactReader::new(
            input.fact_scope,
            input.checkout.clone(),
            input.now,
            Rc::clone(&input.fact_memo),
        )
        .with_overrides(input.context_override)
        .with_exclude_launch(input.exclude_launch);
        Ok(Self {
            input,
            team: team.map(str::to_owned),
            seats,
            facts,
        })
    }

    pub(super) fn with_enforce_limits(mut self, enforce_limits: bool) -> Self {
        self.facts = self.facts.with_enforce_limits(enforce_limits);
        self
    }

    #[cfg(test)]
    fn with_machine_host(mut self, host: impl MachineHost + 'a) -> Self {
        self.facts = self.facts.with_machine_host(host);
        self
    }

    pub(super) fn facts_mut(&mut self) -> &mut dyn FactReader {
        &mut self.facts
    }

    pub(super) fn record_plan(&mut self, index: usize, plan: Value, labels: &BTreeSet<String>) {
        if let Some(entry) = self.seats.get_mut(index) {
            entry.1 = plan;
        }
        self.input
            .fact_memo
            .borrow_mut()
            .record_accepted_labels(labels);
    }

    pub(super) fn seat_ctx(
        &self,
        index: usize,
        role: Option<&str>,
        prompt: Option<&str>,
        source: Option<&SeatSourceContext>,
    ) -> Value {
        let seats: Vec<Value> = self
            .seats
            .iter()
            .map(|(request, plan)| json!({ "request": request, "plan": plan }))
            .collect();
        let ctx = json!({
            "origin": self.input.origin.as_str(),
            "loop": self.input.loop_task.as_deref().map(|task| json!({ "task": task })),
            "workflow": self.input.workflow.as_ref().map(|workflow| json!({
                "run": workflow.run,
                "step": workflow.step,
            })),
            "caller": self.input.caller.as_ref().map(|caller| json!({
                "profile": caller.profile,
                "kind": caller.kind,
                "account": caller.account,
                "mode": caller.mode,
                "isolation": caller.isolation,
            })),
            "launch": {
                "cwd": self.input.cwd.display().to_string(),
                "checkout": self.input.checkout.display().to_string(),
                "worktree": self.input.worktree,
                "team": self.team,
                "seats": seats,
            },
            "seat": {
                "index": index,
                "role": role,
                "prompt": prompt,
                "source": source.map(|source| json!({
                    "address": source.address,
                    "kind": source.kind,
                    "account": source.account,
                    "profile": source.profile,
                    "labels": source.labels,
                })),
            },
            "now": self.input.now.to_string(),
        });
        match self.input.context_override {
            Some(overrides) => overrides.apply_eager(ctx),
            None => ctx,
        }
    }
}

pub(super) fn build_plan_fields(seat: &ResolvedSeat) -> PlanFields {
    let harness = seat
        .cell
        .launch
        .record
        .as_ref()
        .and_then(|record| record.harness.clone())
        .or_else(|| seat.cell.variant.map(|variant| variant.name.to_owned()))
        .unwrap_or_else(|| seat.cell.kind.to_string());
    let tier = seat
        .cell
        .launch
        .tier
        .as_ref()
        .map(|stamp| stamp.used_tier.unwrap_or(stamp.tier).to_string());
    let readiness = match &seat.readiness.status {
        SeatReadinessStatus::Yes => PlanReadiness::Yes,
        SeatReadinessStatus::No(reason) => PlanReadiness::No(plan_unavailable_reason(reason)),
        SeatReadinessStatus::Unknown(reason) => PlanReadiness::Unknown(plan_unknown_reason(reason)),
    };
    let passes = seat
        .cell
        .tier_passes
        .iter()
        .map(|pass| match pass {
            TierWalkPass::Unavailable { model, reason } => PlanPass {
                model: model.clone(),
                reason: PlanPassReason::Unavailable(plan_unavailable_reason(reason)),
            },
            TierWalkPass::Unbuildable { model, error } => PlanPass {
                model: model.clone(),
                reason: PlanPassReason::Unbuildable {
                    error: error.clone(),
                },
            },
        })
        .collect();
    PlanFields {
        kind: seat.cell.kind.to_string(),
        harness,
        model: seat.cell.launch.model.clone(),
        tier,
        account: seat.login.name().to_string(),
        mode: seat.cell.launch.mode.map(|mode| mode.to_string()),
        isolation: seat.isolation.to_string(),
        budget: seat.cell.launch.budget.clone(),
        readiness,
        passes,
        read_at: seat.readiness.checked_at.map(|ts| ts.to_string()),
    }
}

fn plan_unavailable_reason(reason: &TierSkipReason) -> PlanUnavailableReason {
    match reason {
        TierSkipReason::LoggedOut => PlanUnavailableReason::LoggedOut,
        TierSkipReason::Exhausted { .. } => PlanUnavailableReason::Exhausted,
        TierSkipReason::DailyCap { .. } => PlanUnavailableReason::DailyCap,
    }
}

fn plan_unknown_reason(reason: &AccountUnknownReason) -> PlanUnknownReason {
    match reason {
        AccountUnknownReason::NoRecord => PlanUnknownReason::NoRecord,
        AccountUnknownReason::AmbiguousLogin => PlanUnknownReason::AmbiguousLogin,
        AccountUnknownReason::StaleProbe => PlanUnknownReason::StaleProbe,
        AccountUnknownReason::FailedProbe => PlanUnknownReason::FailedProbe,
        AccountUnknownReason::CacheMissing => PlanUnknownReason::CacheMissing,
        AccountUnknownReason::CacheUnreadable(_) => PlanUnknownReason::CacheUnreadable,
        AccountUnknownReason::CacheCorrupt(_) => PlanUnknownReason::CacheCorrupt,
    }
}

pub(super) fn seat_label(
    index: usize,
    total: usize,
    role: Option<&str>,
    base_profile: Option<&str>,
) -> String {
    let display = base_profile
        .map(crate::config::public_profile_name)
        .filter(|name| !name.is_empty())
        .or(role);
    if total <= 1 {
        return display.unwrap_or("seat").to_owned();
    }
    match display {
        Some(name) => format!("seat {index} ({name})"),
        None => format!("seat {index}"),
    }
}

pub(super) fn format_change_notice(
    seat: &str,
    before: &SeatRequest,
    after: &SeatRequest,
    base_plan: Option<&PlanFields>,
    accepted_plan: &PlanFields,
) -> Option<String> {
    let fields = changed_fields(before, after);
    if fields.is_empty() {
        return None;
    }
    let has_mode = fields.contains(&RequestField::Mode);
    let has_isolation = fields.contains(&RequestField::Isolation);
    let routing_changed = fields.iter().copied().any(is_routing_field);
    let mut changes: Vec<String> = fields
        .into_iter()
        .map(|field| {
            format!(
                "{field} {} -> {}",
                format_request_field(before, field),
                format_request_field(after, field)
            )
        })
        .collect();
    match base_plan {
        Some(base) => {
            if !has_mode && base.mode != accepted_plan.mode {
                changes.push(format!(
                    "mode {} -> {}",
                    format_effective_mode(base),
                    format_effective_mode(accepted_plan)
                ));
            }
            if !has_isolation && base.isolation != accepted_plan.isolation {
                changes.push(format!(
                    "isolation {} -> {}",
                    base.isolation, accepted_plan.isolation
                ));
            }
        }
        None if routing_changed => {
            if !has_mode {
                changes.push(format!("mode {}", format_effective_mode(accepted_plan)));
            }
            if !has_isolation {
                changes.push(format!("isolation {}", accepted_plan.isolation));
            }
        }
        None => {}
    }
    Some(format!(
        "rimz: middleware changed {seat}: {}",
        changes.join(", ")
    ))
}

fn is_routing_field(field: RequestField) -> bool {
    matches!(
        field,
        RequestField::Profile
            | RequestField::Harness
            | RequestField::Model
            | RequestField::Effort
            | RequestField::Account
            | RequestField::Fast
    )
}

fn format_effective_mode(plan: &PlanFields) -> &str {
    plan.mode.as_deref().unwrap_or("unset")
}

fn format_request_field(request: &SeatRequest, field: RequestField) -> String {
    match field {
        RequestField::Profile => format_opt_str(request.profile.as_deref()),
        RequestField::Harness => request
            .harness
            .map(|rt| rt.name().to_owned())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Model => format_opt_str(request.model.as_deref()),
        RequestField::Effort => format_opt_str(request.effort.as_deref()),
        RequestField::Account => request
            .account
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Mode => request
            .mode
            .map(|mode| mode.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Isolation => request
            .isolation
            .map(|isolation| isolation.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Budget => request
            .budget
            .map(|budget| budget.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Timeout => request
            .timeout
            .map(crate::utils::time::format_duration_compact)
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::MaxTurns => request
            .max_turns
            .map(|turns| turns.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Fast => request
            .fast
            .map(|fast| fast.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
    }
}

fn format_opt_str(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("unset")
        .to_owned()
}

fn build_middleware_stamp(
    before: &SeatRequest,
    after: &SeatRequest,
    notes: &[String],
) -> Option<MiddlewareStamp> {
    let before_wire = serde_json::to_value(before).ok();
    let after_wire = serde_json::to_value(after).ok();
    let wire_field = |wire: &Option<Value>, name: &str| -> Option<MiddlewareValue> {
        let value = wire.as_ref()?.as_object()?.get(name)?;
        serde_json::from_value(value.clone()).ok()
    };
    let changes: Vec<MiddlewareFieldChange> = changed_fields(before, after)
        .into_iter()
        .map(|field| {
            let name = field.wire_name();
            MiddlewareFieldChange {
                field: name.to_owned(),
                before: wire_field(&before_wire, name),
                after: wire_field(&after_wire, name),
            }
        })
        .collect();
    let stamp = MiddlewareStamp::from_evaluation(changes, notes.to_vec());
    (!stamp.is_empty()).then_some(stamp)
}

pub(super) fn reject_error(seat: &str, reject: &RejectOutcome) -> anyhow::Error {
    anyhow::Error::new(MiddlewareError::Reject {
        file: reject.file.clone(),
        seat: seat.to_owned(),
        reason: reject.reason.clone(),
        fixes: reject.fixes.clone(),
    })
}

pub(super) fn format_hold_reason(file: &Path, seat: &str, reason: &str) -> String {
    format!("middleware {} held {seat}: {reason}", file.display())
}

pub(super) fn hold_reason(seat: &str, hold: &HoldOutcome) -> String {
    format_hold_reason(&hold.file, seat, &hold.reason)
}

pub(super) fn refusal_error(
    source: anyhow::Error,
    changes: Vec<MiddlewareChange>,
) -> anyhow::Error {
    if changes.is_empty() {
        source
    } else {
        anyhow::Error::new(MiddlewareError::refusal(source, changes))
    }
}

pub(super) enum SeatEvalOutcome<H> {
    Accepted {
        handle: H,
        request: Box<SeatRequest>,
        plan_json: Value,
        change_notice: Option<String>,
        stamp: Option<Box<MiddlewareStamp>>,
        labels: BTreeSet<String>,
        limits: Vec<crate::harness::middleware::PlanLimit>,
    },
    Hold {
        reason: String,
        key: String,
    },
}

pub(super) struct SeatEvalReport<H> {
    pub(super) result: std::result::Result<SeatEvalOutcome<H>, ResolveSeatError>,
    pub(super) trace: Option<EvalTrace>,
}

pub(super) fn evaluate_seat<H, F>(
    chain: &Chain,
    seat: &str,
    base: &SeatRequest,
    ctx: &Value,
    facts: Option<&mut dyn FactReader>,
    mut resolve: F,
) -> SeatEvalReport<H>
where
    F: FnMut(&SeatRequest) -> std::result::Result<(H, PlanFields), ResolveSeatError>,
{
    if chain.is_empty() {
        let result = resolve(base).map(|(handle, _)| SeatEvalOutcome::Accepted {
            handle,
            request: Box::new(base.clone()),
            plan_json: Value::Null,
            change_notice: None,
            stamp: None,
            labels: BTreeSet::new(),
            limits: Vec::new(),
        });
        return SeatEvalReport {
            result,
            trace: None,
        };
    }
    let mut no_facts = ();
    let facts: &mut dyn FactReader = match facts {
        Some(facts) => facts,
        None => &mut no_facts,
    };
    let mut base_fields: Option<PlanFields> = None;
    let evaluation = chain.evaluate(base, ctx, facts, |request| {
        let (handle, fields) = resolve(request)?;
        if base_fields.is_none() && changed_fields(base, request).is_empty() {
            base_fields = Some(fields.clone());
        }
        Ok(ResolvedPlan { fields, handle })
    });
    let trace = Some(evaluation.trace);
    let outcome = match evaluation.outcome {
        Ok(outcome) => outcome,
        Err(err) => {
            return SeatEvalReport {
                result: Err(ResolveSeatError::plain(anyhow::Error::new(
                    MiddlewareError::Chain(err),
                ))),
                trace,
            };
        }
    };
    let result = match outcome {
        EvalOutcome::Plan(accepted) => match accepted.plan_json() {
            Ok(plan_json) => {
                let change_notice = format_change_notice(
                    seat,
                    base,
                    &accepted.request,
                    base_fields.as_ref(),
                    &accepted.fields,
                );
                let stamp =
                    build_middleware_stamp(base, &accepted.request, &accepted.notes).map(Box::new);
                Ok(SeatEvalOutcome::Accepted {
                    handle: accepted.handle,
                    request: Box::new(accepted.request),
                    plan_json,
                    change_notice,
                    stamp,
                    labels: accepted.labels,
                    limits: accepted.limits,
                })
            }
            Err(err) => Err(ResolveSeatError::plain(anyhow::anyhow!("{err}"))),
        },
        EvalOutcome::Reject(reject) => Err(ResolveSeatError::plain(reject_error(seat, &reject))),
        EvalOutcome::Hold(hold) => Ok(SeatEvalOutcome::Hold {
            reason: hold_reason(seat, &hold),
            key: hold.key,
        }),
        EvalOutcome::Refusal(refusal) => {
            let ResolveSeatError { source, warnings } = refusal.error;
            let unchanged = refusal.changes.is_empty();
            Err(ResolveSeatError {
                source: refusal_error(source, refusal.changes),
                warnings: if unchanged { warnings } else { Vec::new() },
            })
        }
    };
    SeatEvalReport { result, trace }
}

#[cfg(test)]
mod tests;
