//! `tasks`: what the caller started, from the list `rimz agents show` prints under `started`,
//! flattened to one row per thing a stop or join takes, each by its id.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use jiff::Timestamp;
use serde::Serialize;

use super::Tools;
use super::owned::Owners;
use super::room::Room;
use super::start::TaskKind;
use crate::agents::{AgentState, AgentStatus};
use crate::config::MachineConfig;
use crate::harness::idle_stop::started::{RowKey, RowKind, StartedRow};
use crate::harness::schedule::attention::{self, ReadContext, TaskReading};
use crate::harness::schedule::catalog::TaskCatalog;
use crate::harness::schedule::run_log::{self, LoopRunRecord};
use crate::harness::schedule::strikes;
use crate::launcher::context::resolve_live_caller;
use crate::mcp::catalog::TasksArgs;
use crate::mcp::{Answer, Failure};
use crate::store::workflow_run::{Hold, OpenStep, StepAgents, Work, waits_on_user};

/// The longest `about` a row carries, in characters, before it is cut.
const ABOUT_MAX: usize = 80;

/// How many recent runs `full: true` attaches to a schedule row, newest first.
const RECENT_RUNS_MAX: usize = 5;

#[derive(Serialize)]
struct Tasks {
    tasks: Vec<Task>,
}

#[derive(Serialize)]
struct OpenStepRow {
    step: u64,
    block: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    waits_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_on_user: Option<bool>,
}

#[derive(Serialize)]
struct RecentRunRow {
    at: String,
    result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
struct Task {
    id: String,
    kind: &'static str,
    status: &'static str,
    on_your_stop: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    age: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
    detail: String,
    #[serde(flatten)]
    full: FullFields,
}

#[derive(Default, Serialize)]
struct FullFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    open_steps: Option<Vec<OpenStepRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_fire: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strikes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strike_threshold: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recent_runs: Option<Vec<RecentRunRow>>,
}

/// What a row's lookups read.
struct Sources<'a> {
    owners: Owners<'a>,
    snapshot_agents: &'a [AgentState],
    agents: Vec<&'a AgentState>,
    runs: crate::store::run::RunListing,
    root: &'a Path,
    state: &'a crate::StatePaths,
    catalog: TaskCatalog,
    schedule_readings: BTreeMap<String, TaskReading>,
    now: Timestamp,
    full: bool,
}

pub(super) fn tasks(tools: &Tools, args: &TasksArgs) -> Result<Answer, Failure> {
    let room = Room::open(&tools.start_dir)?;
    let snapshot = room
        .store
        .snapshot_cached()
        .context("reading agent snapshot")?;
    let agent = resolve_live_caller(&room.store, &snapshot)?;
    let started = super::control::started(&room, agent)?;
    let audit = room.store.audit_rows().map_err(anyhow::Error::from)?;
    let runs = crate::harness::run::listing(room.store.paths()).map_err(anyhow::Error::from)?;
    let groups = [
        ("holds", &started.holding),
        ("closes", &started.closing),
        ("outlives", &started.outliving),
    ];
    let has_schedules = groups.iter().any(|(_, rows)| {
        rows.iter()
            .any(|row| matches!(row.key, Some(RowKey::Task(_))))
    });
    let catalog = TaskCatalog::load_room_lenient(&room.workspace.project_root, room.store.paths());
    let now = Timestamp::now();
    let schedule_readings = if has_schedules {
        let zone = MachineConfig::load_lenient().time_zone();
        let now_zoned = now.to_zoned_datetime(zone);
        let stats = run_log::stats(
            &crate::disk::paths::logs_dir(),
            &now_zoned,
            Some(&room.workspace.project_root),
        );
        attention::read_catalog(
            &catalog,
            &room.workspace.project_root,
            room.store.paths(),
            room.store.runtime_paths(),
            ReadContext {
                open: true,
                stats: &stats,
                now: &now_zoned,
            },
        )
    } else {
        BTreeMap::new()
    };
    // Keep the live snapshot row (with its attached context sidecar) ahead of any audit copy so
    // `launch_row` and `team_cohorts` never select a context-stripped audit duplicate.
    let agents: Vec<&AgentState> = snapshot
        .agents
        .iter()
        .chain(audit.iter().filter(|row| {
            crate::store::snapshot::find_agent(&snapshot.agents, &row.kind, &row.agent_id).is_none()
        }))
        .collect();
    let sources = Sources {
        owners: Owners::new(agent, &snapshot.agents, &audit, room.store.paths()),
        snapshot_agents: &snapshot.agents,
        agents,
        runs,
        root: &room.workspace.project_root,
        state: room.store.paths(),
        catalog,
        schedule_readings,
        now,
        full: args.full,
    };
    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    for (on_your_stop, rows) in groups {
        for row in rows {
            let Some(task) = sources.task(row, on_your_stop) else {
                continue;
            };
            if !seen.insert(task.id.clone()) {
                continue;
            }
            tasks.push(task);
        }
    }
    Ok(Answer::data(&Tasks { tasks }))
}

impl Sources<'_> {
    /// The row a list row names by its key; none for a row a stop or join does not take.
    fn task(&self, row: &StartedRow, on_your_stop: &'static str) -> Option<Task> {
        let mut full = FullFields::default();
        let (kind, name, status, about, started, detail) = match row.key.as_ref()? {
            RowKey::Agent { kind, launch } => {
                let task_kind = if row.kind == RowKind::Subagent {
                    TaskKind::Subagent
                } else {
                    TaskKind::Agent
                };
                let agent = crate::address::launch_row(self.agents.iter().copied(), kind, launch)?;
                let terminal_child_run = task_kind == TaskKind::Subagent
                    && self
                        .runs
                        .iter()
                        .filter(|run| run.matches_agent(agent))
                        .max_by_key(|run| run.updated_at)
                        .is_some_and(|run| run.status.is_terminal());
                let status = if row.status == "ended" || terminal_child_run {
                    "done"
                } else {
                    "running"
                };
                let about = agent
                    .description
                    .as_deref()
                    .or(agent.first_prompt.as_deref());
                let name = super::owned::agent_name(self.agents.iter().copied(), agent);
                let detail = self.agent_detail(agent, &row.status);
                (
                    task_kind,
                    name,
                    status,
                    about.and_then(one_line),
                    agent.registered_at,
                    detail,
                )
            }
            RowKey::Team(instance) => {
                let cohort = crate::address::team_cohorts(self.agents.iter().copied())
                    .into_iter()
                    .find(|cohort| &cohort.instance == instance);
                let goal = cohort.as_ref().and_then(|cohort| {
                    cohort.members.iter().find_map(|member| {
                        let checkout = member.worktree_path.as_deref()?;
                        crate::harness::scratch::board_section(Path::new(checkout), "Goal")
                    })
                });
                let detail = cohort
                    .as_ref()
                    .and_then(|cohort| self.team_trouble(&cohort.members))
                    .unwrap_or_else(|| row.status.clone());
                let about = goal.as_deref().and_then(one_line);
                (
                    TaskKind::Team,
                    instance.to_string(),
                    "running",
                    about,
                    None,
                    detail,
                )
            }
            RowKey::Workflow(id) => {
                let record = crate::ids::WorkflowRunId::parse(id).ok().and_then(|run| {
                    crate::store::workflow_run::load(&self.state.workflow_run(&run)).ok()?
                });
                let status = if record.as_ref().is_some_and(|record| record.ended.is_some()) {
                    "done"
                } else {
                    "running"
                };
                let created = record.as_ref().map(|record| record.created_at);
                let step_agents = StepAgents::new(&self.runs, self.snapshot_agents);
                let detail = record
                    .as_ref()
                    .and_then(|record| self.workflow_trouble(record, &step_agents))
                    .unwrap_or_else(|| row.status.clone());
                if self.full
                    && let Some(record) = &record
                    && !record.open.is_empty()
                {
                    full.open_steps = Some(
                        record
                            .open
                            .values()
                            .map(|step| OpenStepRow {
                                step: step.number,
                                block: step.block.clone(),
                                summary: one_line(&step.summary),
                                waits_on: step.work.waits_on(),
                                waiting_on_user: step_waiting_on_user(step, &step_agents)
                                    .then_some(true),
                            })
                            .collect(),
                    );
                }
                (
                    TaskKind::Workflow,
                    id.clone(),
                    status,
                    None,
                    created,
                    detail,
                )
            }
            RowKey::Task(name) => {
                let status = if row.status == "disabled" {
                    "disabled"
                } else {
                    "running"
                };
                let detail = self
                    .schedule_readings
                    .get(name)
                    .and_then(|reading| {
                        reading.attention.as_ref().map(|(_, reason)| reason.clone())
                    })
                    .unwrap_or_else(|| row.status.clone());
                if self.full {
                    full = self.schedule_full(name);
                }
                (
                    TaskKind::Schedule,
                    name.clone(),
                    status,
                    self.label(name),
                    None,
                    detail,
                )
            }
            RowKey::Wait(name) => {
                // The started list holds every wait that wakes the caller; a stop or join takes
                // only one it armed, by the rule `owned::resolve` applies.
                let entry = self.catalog.visible().get(name).map(|task| task.entry());
                if let Some(entry) = entry
                    && let Some(target) = &entry.wait
                    && !self.owners.armed_wait(entry, target, &self.catalog)
                {
                    return None;
                }
                let kind = match entry.map(super::owned::wait_kind) {
                    Some(crate::harness::schedule::wait::WaitKind::Shell) => TaskKind::Shell,
                    _ => TaskKind::Watch,
                };
                (
                    kind,
                    name.clone(),
                    "running",
                    self.label(name),
                    row.since,
                    row.status.clone(),
                )
            }
        };
        Some(Task {
            id: kind.id(&name),
            kind: kind.as_str(),
            status,
            on_your_stop,
            age: started.map(|started| self.age(started)),
            about,
            detail,
            full,
        })
    }

    fn agent_detail(&self, agent: &AgentState, fallback: &str) -> String {
        if fallback == "ended" {
            return fallback.to_owned();
        }
        match agent.effective_status(self.now) {
            AgentStatus::Waiting => match ask_phrase(agent, self.now) {
                Some(ask) => format!("waiting: {ask}"),
                None => fallback.to_owned(),
            },
            AgentStatus::Failed => match agent.displayed_turn_error(self.now) {
                Some((class, _)) => format!("failed: {}", class.words()),
                None => fallback.to_owned(),
            },
            _ => fallback.to_owned(),
        }
    }

    fn team_trouble(&self, members: &[&AgentState]) -> Option<String> {
        if let Some(member) = members
            .iter()
            .copied()
            .find(|m| m.ended_at.is_none() && m.effective_status(self.now) == AgentStatus::Waiting)
        {
            let who = super::owned::agent_name(self.agents.iter().copied(), member);
            return Some(match ask_phrase(member, self.now) {
                Some(ask) => format!("waiting on @{who}: {ask}"),
                None => format!("waiting on @{who}"),
            });
        }
        if let Some(member) = members
            .iter()
            .copied()
            .find(|m| m.ended_at.is_none() && m.effective_status(self.now) == AgentStatus::Failed)
        {
            let who = super::owned::agent_name(self.agents.iter().copied(), member);
            return Some(match member.displayed_turn_error(self.now) {
                Some((class, _)) => format!("@{who} failed: {}", class.words()),
                None => format!("@{who} failed"),
            });
        }
        None
    }

    fn workflow_trouble(
        &self,
        record: &crate::store::workflow_run::Record,
        step_agents: &StepAgents<'_>,
    ) -> Option<String> {
        if record.ended.is_some() {
            return None;
        }
        if let Some(step_num) = waits_on_user(record, step_agents) {
            let step = record.open.get(&step_num);
            let waiting = step.and_then(|step| match &step.work {
                Work::Launch { launches, handle } => {
                    let agent = launches
                        .iter()
                        .filter(|launch| step_agents.asking(launch))
                        .find_map(|launch| step_agents.agent(launch));
                    let who = agent
                        .map(|agent| {
                            format!(
                                "@{}",
                                super::owned::agent_name(self.agents.iter().copied(), agent)
                            )
                        })
                        .or_else(|| handle.clone());
                    Some((who, agent))
                }
                _ => None,
            });
            return Some(match waiting {
                Some((Some(who), agent)) => {
                    match agent.and_then(|agent| ask_phrase(agent, self.now)) {
                        Some(ask) => format!("waiting on {who}: {ask} (step {step_num})"),
                        None => format!("waiting on {who} (step {step_num})"),
                    }
                }
                _ => format!("waiting on user (step {step_num})"),
            });
        }
        for step in record.open.values() {
            if let Work::Held { hold, .. } = &step.work {
                return Some(match hold {
                    Hold::Room { reason, .. } => format!("held: {reason}"),
                    Hold::Parallel => "held on parallel cap".to_owned(),
                });
            }
        }
        None
    }

    fn schedule_full(&self, name: &str) -> FullFields {
        let Some(task) = self.catalog.visible().get(name) else {
            return FullFields::default();
        };
        let reading = self.schedule_readings.get(name);
        let id = reading.and_then(|reading| reading.id.as_ref());
        let next_fire = reading.and_then(|reading| reading.timing.next_fire_text(self.now));
        let strike_threshold = strikes::threshold(task.entry());
        let strikes = reading
            .and_then(|reading| reading.id.as_ref().map(|_| reading.strikes))
            .or_else(|| strike_threshold.map(|_| 0));
        let history = run_log::task_history(
            &crate::disk::paths::logs_dir(),
            id,
            Some(self.root),
            task.entry().wait_meta.as_ref().map(|meta| meta.armed_at),
        );
        let runs = recent_runs(&history, self.now);
        FullFields {
            open_steps: None,
            next_fire,
            strikes,
            strike_threshold,
            recent_runs: (!runs.is_empty()).then_some(runs),
        }
    }

    fn label(&self, name: &str) -> Option<String> {
        let task = self.catalog.visible().get(name)?;
        task.entry().label.as_deref().and_then(one_line)
    }

    fn age(&self, started: Timestamp) -> String {
        let millis = self.now.as_millisecond() - started.as_millisecond();
        crate::utils::time::format_duration_compact(Duration::from_millis(
            u64::try_from(millis).unwrap_or(0),
        ))
    }
}

/// Recent runs of a schedule, newest first, up to [`RECENT_RUNS_MAX`]: logged fires merged with
/// the quiet block (`history.quiet`) at its last fire's time, matching `rimz loop logs`.
fn recent_runs(history: &run_log::TaskHistory, now: Timestamp) -> Vec<RecentRunRow> {
    let mut entries: Vec<(Timestamp, RecentRunRow)> = history
        .fires
        .iter()
        .rev()
        .take(RECENT_RUNS_MAX)
        .map(|record| {
            (
                record.at,
                RecentRunRow {
                    at: crate::theme::fmt::rel_age(record.at, now),
                    result: record.result.label().to_owned(),
                    detail: run_detail(record),
                },
            )
        })
        .collect();
    if let Some(quiet) = &history.quiet {
        let pos = entries
            .iter()
            .position(|(at, _)| *at <= quiet.last.at)
            .unwrap_or(entries.len());
        entries.insert(
            pos,
            (
                quiet.last.at,
                RecentRunRow {
                    at: crate::theme::fmt::rel_age(quiet.last.at, now),
                    result: quiet.last.result.label().to_owned(),
                    detail: Some(quiet.summary()),
                },
            ),
        );
        entries.truncate(RECENT_RUNS_MAX);
    }
    entries.into_iter().map(|(_, row)| row).collect()
}

fn ask_phrase(agent: &AgentState, now: Timestamp) -> Option<String> {
    if let Some(ask) = agent.attention_ask(now) {
        return ask
            .detail
            .as_deref()
            .and_then(one_line)
            .or_else(|| Some(ask.kind.short_label().to_owned()));
    }
    let raised = agent
        .ended_at
        .is_none()
        .then_some(agent.raised_ask.as_ref())
        .flatten()?;
    raised
        .detail()
        .as_deref()
        .and_then(one_line)
        .or_else(|| Some("question".to_owned()))
}

fn step_waiting_on_user(step: &OpenStep, step_agents: &StepAgents<'_>) -> bool {
    match &step.work {
        Work::Launch { launches, .. } => launches.iter().any(|launch| step_agents.asking(launch)),
        _ => false,
    }
}

fn run_detail(record: &LoopRunRecord) -> Option<String> {
    record
        .error
        .as_deref()
        .and_then(one_line)
        .or_else(|| record.exit_detail())
}

/// The first line of `text` with words, cut at [`ABOUT_MAX`] characters.
fn one_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if line.chars().count() <= ABOUT_MAX {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(ABOUT_MAX - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;
    use crate::harness::schedule::run_log::{
        CheckRecord, LoopRunMode, LoopRunResult, QuietFires, TaskHistory,
    };

    #[test]
    fn run_detail_shares_cli_exit_wording_for_timeout_signal_and_exit_code() {
        let make = |code, timed_out| {
            let mut rec = LoopRunRecord::new("t", LoopRunResult::Failed, LoopRunMode::Scheduled, 5);
            rec.check = Some(CheckRecord {
                code,
                timed_out,
                output: String::new(),
                output_path: None,
                duration_ms: Some(5),
                agent: None,
            });
            rec
        };
        assert_eq!(run_detail(&make(None, true)).as_deref(), Some("timeout"));
        assert_eq!(run_detail(&make(None, false)).as_deref(), Some("signal"));
        assert_eq!(run_detail(&make(Some(2), false)).as_deref(), Some("exit 2"));
    }

    #[test]
    fn recent_runs_merges_quiet_block_by_last_fire_time_within_cap() {
        let now = Timestamp::now();
        let at = |secs_ago: i64| {
            now.checked_sub(SignedDuration::from_secs(secs_ago))
                .unwrap()
        };
        let fire = |secs_ago: i64, code: i32| {
            let mut rec = LoopRunRecord::new("t", LoopRunResult::Failed, LoopRunMode::Scheduled, 1);
            rec.at = at(secs_ago);
            rec.check = Some(CheckRecord {
                code: Some(code),
                timed_out: false,
                output: String::new(),
                output_path: None,
                duration_ms: Some(1),
                agent: None,
            });
            rec
        };
        let mut quiet_last =
            LoopRunRecord::new("t", LoopRunResult::Completed, LoopRunMode::Scheduled, 1);
        quiet_last.at = at(100);
        let quiet = QuietFires {
            count: 1,
            streak: 1,
            last: quiet_last,
        };

        // Five fires newer than the quiet block push the quiet block past `RECENT_RUNS_MAX`.
        let five_newer = TaskHistory {
            fires: vec![
                fire(50, 5),
                fire(40, 4),
                fire(30, 3),
                fire(20, 2),
                fire(10, 1),
            ],
            quiet: Some(quiet.clone()),
            ..TaskHistory::default()
        };
        let rows = recent_runs(&five_newer, now);
        assert_eq!(rows.len(), RECENT_RUNS_MAX);
        assert!(
            rows.iter().all(|row| row.result == "failed"),
            "five newer fires must displace older quiet block: {:?}",
            rows.iter()
                .map(|r| (&r.result, &r.detail))
                .collect::<Vec<_>>()
        );

        // One newer fire and one older fire: quiet sits between them with singular wording.
        let between = TaskHistory {
            fires: vec![fire(200, 2), fire(50, 1)],
            quiet: Some(quiet),
            ..TaskHistory::default()
        };
        let rows = recent_runs(&between, now);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].detail.as_deref(), Some("exit 1"));
        assert_eq!(rows[1].detail.as_deref(), Some("1 quiet fire · 1 in a row"));
        assert_eq!(rows[2].detail.as_deref(), Some("exit 2"));
    }

    #[test]
    fn ask_phrase_reads_live_raised_ask_brief_and_skips_ended_rows() {
        use crate::agents::state::{RaisedAsk, RaisedAskState};
        use crate::ids::AskId;

        let now = Timestamp::now();
        let mut agent = AgentState::stub("claude", "fixer", AgentStatus::Success);
        agent.raised_ask = Some(RaisedAsk {
            ask_id: AskId::new(),
            state: RaisedAskState::Open,
            raised_at: now,
            basis_at: now,
            opened_at: Some(now),
            raised_by: None,
            text: Some("Full question body".to_owned()),
            brief: Some("Keep legacy flag?".to_owned()),
        });
        assert_eq!(
            ask_phrase(&agent, now).as_deref(),
            Some("Keep legacy flag?")
        );

        agent.ended_at = Some(now);
        assert_eq!(ask_phrase(&agent, now), None);
    }

    #[test]
    fn tasks_output_schema_matches_serialized_payloads() {
        use std::collections::BTreeSet;

        let schema = crate::mcp::catalog::TOOLS
            .iter()
            .find(|tool| tool.name == "tasks")
            .expect("tasks tool in catalog")
            .output_schema()
            .expect("tasks output schema");

        #[track_caller]
        fn assert_object_schema(
            obj_schema: &serde_json::Value,
            minimal: &serde_json::Value,
            populated: &serde_json::Value,
        ) {
            let min_map = minimal.as_object().expect("minimal payload is an object");
            assert!(
                !min_map.values().any(serde_json::Value::is_null),
                "minimal payload emitted null: {minimal}"
            );
            let min_keys: BTreeSet<&str> = min_map.keys().map(String::as_str).collect();
            let required: BTreeSet<&str> = obj_schema["required"]
                .as_array()
                .expect("schema required array")
                .iter()
                .map(|v| v.as_str().expect("required name is string"))
                .collect();
            assert_eq!(min_keys, required);

            let pop_map = populated
                .as_object()
                .expect("populated payload is an object");
            assert!(
                !pop_map.values().any(serde_json::Value::is_null),
                "populated payload emitted null: {populated}"
            );
            let props = obj_schema["properties"]
                .as_object()
                .expect("schema properties object");
            let pop_keys: BTreeSet<&str> = pop_map.keys().map(String::as_str).collect();
            let prop_keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
            assert_eq!(pop_keys, prop_keys);
            for (key, value) in pop_map {
                let expected_type = props[key]["type"].as_str().expect("property type string");
                let matches = match expected_type {
                    "string" => value.is_string(),
                    "integer" => value.is_u64() || value.is_i64(),
                    "boolean" => value.is_boolean(),
                    "array" => value.is_array(),
                    other => panic!("unexpected schema type {other:?} for {key}"),
                };
                assert!(
                    matches,
                    "field {key} serialized as {value}, does not match schema type {expected_type}"
                );
            }
        }

        let minimal_task = Task {
            id: "shell:otter".to_owned(),
            kind: "shell",
            status: "running",
            on_your_stop: "closes",
            age: None,
            about: None,
            detail: "running".to_owned(),
            full: FullFields::default(),
        };
        let minimal_open_step = OpenStepRow {
            step: 1,
            block: "build".to_owned(),
            summary: None,
            waits_on: "agent".to_owned(),
            waiting_on_user: None,
        };
        let populated_open_step = OpenStepRow {
            step: 2,
            block: "review".to_owned(),
            summary: Some("checking diff".to_owned()),
            waits_on: "user".to_owned(),
            waiting_on_user: Some(true),
        };
        let minimal_recent_run = RecentRunRow {
            at: "1m ago".to_owned(),
            result: "ok".to_owned(),
            detail: None,
        };
        let populated_recent_run = RecentRunRow {
            at: "2m ago".to_owned(),
            result: "failed".to_owned(),
            detail: Some("exit 1".to_owned()),
        };
        let populated_task = Task {
            id: "schedule:nightly".to_owned(),
            kind: "schedule",
            status: "running",
            on_your_stop: "outlives",
            age: Some("5m".to_owned()),
            about: Some("nightly check".to_owned()),
            detail: "next in 1h".to_owned(),
            full: FullFields {
                open_steps: Some(vec![minimal_open_step, populated_open_step]),
                next_fire: Some("in 1h".to_owned()),
                strikes: Some(1),
                strike_threshold: Some(3),
                recent_runs: Some(vec![minimal_recent_run, populated_recent_run]),
            },
        };

        let minimal_wrapper = serde_json::to_value(Tasks {
            tasks: vec![minimal_task],
        })
        .unwrap();
        let populated_wrapper = serde_json::to_value(Tasks {
            tasks: vec![populated_task],
        })
        .unwrap();

        assert_object_schema(&schema, &minimal_wrapper, &populated_wrapper);
        let row_schema = &schema["properties"]["tasks"]["items"];
        let min_row = &minimal_wrapper["tasks"][0];
        let pop_row = &populated_wrapper["tasks"][0];
        assert_object_schema(row_schema, min_row, pop_row);
        assert_object_schema(
            &row_schema["properties"]["open_steps"]["items"],
            &pop_row["open_steps"][0],
            &pop_row["open_steps"][1],
        );
        assert_object_schema(
            &row_schema["properties"]["recent_runs"]["items"],
            &pop_row["recent_runs"][0],
            &pop_row["recent_runs"][1],
        );
    }
}
