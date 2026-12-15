use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::Serialize;

use crate::address::selector::{AgentRow, card_row, child_card};
use crate::agents::PermissionMode;
use crate::agents::context::reading::ContextFill;
use crate::agents::{AgentState, AgentStatus, ContextSeverity, OpenAsk, TurnErrorClass, TurnPhase};
use crate::ids::{AgentKind, AgentSessionId, AskId, LoginKey};
use crate::store::snapshot::{
    AgentCard, CardDescription, SidebarRow, SidebarSnapshot, SidebarSubAgent, SidebarWorktreeGroup,
    SubAgentTokens, WorktreeCi, WorktreePrState, agent_idle_since, card_status,
    group_live_agents_by_worktree,
};

const AGENT_LIST_SCHEMA: u8 = 2;

const MIDDLEWARE_DROPPED_FIELDS: &[&str] = &[
    "description",
    "background_shells",
    "ask",
    "pending_waits",
    "turn_error",
    "launch_warnings",
    "me",
];

#[derive(Clone, Debug)]
pub struct AgentListReport<'r, 'a> {
    pub agents: Vec<AgentReportEntry>,
    pub rows: Vec<&'r AgentRow<'a>>,
}

#[derive(Debug, Serialize)]
pub struct AgentListJson {
    schema: u8,
    agents: Vec<serde_json::Value>,
}

impl AgentListJson {
    pub fn new(report: &AgentListReport<'_, '_>) -> serde_json::Result<Self> {
        let mut agents = Vec::with_capacity(report.agents.len());
        for (entry, row) in report.agents.iter().zip(&report.rows) {
            agents.push(merged_json_entry(entry, row, &[])?);
        }
        Ok(Self {
            schema: AGENT_LIST_SCHEMA,
            agents,
        })
    }
}

pub(crate) fn middleware_agent_rows(
    report: &AgentListReport<'_, '_>,
) -> serde_json::Result<Vec<serde_json::Value>> {
    let mut agents = Vec::with_capacity(report.agents.len());
    for (entry, row) in report.agents.iter().zip(&report.rows) {
        agents.push(merged_json_entry(entry, row, MIDDLEWARE_DROPPED_FIELDS)?);
    }
    Ok(agents)
}

fn merged_json_entry(
    entry: &AgentReportEntry,
    row: &AgentRow<'_>,
    dropped: &[&str],
) -> serde_json::Result<serde_json::Value> {
    let mut fields = serde_json::Map::new();
    if let serde_json::Value::Object(flat) = serde_json::to_value(row)? {
        fields = flat;
    }
    if let serde_json::Value::Object(detail) = serde_json::to_value(entry)? {
        for (key, value) in detail {
            if dropped.contains(&key.as_str()) {
                continue;
            }
            let key = match key.as_str() {
                "sub_agents" => continue,
                "model" => "model_detail".to_owned(),
                _ => key,
            };
            fields.entry(key).or_insert(value);
        }
    }
    Ok(serde_json::Value::Object(fields))
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentReportEntry {
    pub id: AgentSessionId,
    pub kind: AgentKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginKey>,
    pub handle: String,
    pub name: Option<String>,
    pub name_explicit: bool,
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub add_dirs: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_checkout: bool,
    pub role: Option<String>,
    pub team: Option<String>,
    pub mode: Option<PermissionMode>,
    pub launch_warnings: Vec<String>,
    pub me: bool,
    pub status: AgentStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(skip)]
    pub needs_you: Option<crate::store::snapshot::NeedsYou>,
    pub pending_waits: Vec<crate::agents::state::PendingWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<crate::agents::PendingIdleStop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hibernation: Option<crate::agents::state::Hibernation>,
    pub background_shells: Vec<crate::agents::BackgroundShell>,
    pub phase: TurnPhase,
    pub turn_error: Option<TurnErrorReport>,
    pub ask: Option<AskReport>,
    pub unread: bool,
    pub attention_score: u32,
    pub description: Option<String>,
    pub model: ModelReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middleware: Option<Box<crate::agents::MiddlewareStamp>>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    pub context: ContextReport,
    pub stats: StatsReport,
    pub timeline: TimelineReport,
    pub placement: PlacementReport,
    pub budget: BudgetReport,
    pub sub_agents: Vec<SubAgentReport>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TurnErrorReport {
    pub class: TurnErrorClass,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AskReport {
    pub id: AskId,
    pub kind: crate::agents::AskKind,
    pub detail: Option<String>,
    pub native_key: Option<String>,
    pub since: Timestamp,
}

impl From<&OpenAsk> for AskReport {
    fn from(ask: &OpenAsk) -> Self {
        Self {
            id: ask.id.clone(),
            kind: ask.kind,
            detail: ask.detail.clone(),
            native_key: ask.native_key.clone(),
            since: ask.since,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelReport {
    pub id: Option<String>,
    pub effort: Option<String>,
    pub fast: bool,
    pub label: Option<String>,
    #[serde(skip)]
    pub human_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<crate::agents::TierStamp>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ContextReport {
    pub fill_pct: Option<u8>,
    pub used_tokens: Option<u64>,
    pub window: Option<u64>,
    pub capacity: Option<u64>,
    pub severity: Option<ContextSeverity>,
    pub compactions: u32,
    pub compacting: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatsReport {
    pub total_tokens: Option<u64>,
    pub fresh_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub active_secs: Option<u64>,
    pub tool_calls: BTreeMap<String, u32>,
    pub tool_repeat: Option<crate::agent_activity::ToolRepeat>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TimelineReport {
    pub registered_at: Option<Timestamp>,
    pub turn_started_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    pub last_seen: Timestamp,
    pub idle_since: Timestamp,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlacementReport {
    pub channel: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub pane: Option<String>,
    pub pr: Option<PrInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PrInfo {
    pub number: Option<u64>,
    pub state: WorktreePrState,
    pub ci: Option<WorktreeCi>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BudgetReport {
    pub cap: Option<String>,
    pub spent_usd: Option<f64>,
    pub parked: bool,
    pub park: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubAgentReport {
    pub id: String,
    pub name: String,
    pub status: AgentStatus,
    pub phase: TurnPhase,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SubAgentTokens>,
    pub elapsed_secs: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReportOverrides<'a> {
    pub attention_now: Option<Timestamp>,
    pub child: Option<&'a SidebarSubAgent>,
    pub runtime: Option<&'a crate::RuntimePaths>,
    pub effort: Option<crate::agents::spending::SlotEffort>,
    pub active_secs: Option<u64>,
    pub budget_cost_usd: Option<f64>,
    pub card: Option<(AgentStatus, TurnPhase)>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "list report projection keeps caller identity and precomputed attribution inputs explicit"
)]
pub fn build_list_report<'r, 'a>(
    demotion: &crate::agents::ParkDemotion,
    snapshot: &SidebarSnapshot,
    rows: &[&'r AgentRow<'a>],
    now: Timestamp,
    runtime: Option<&crate::RuntimePaths>,
    slots: &[Vec<&AgentState>],
    active_secs: &crate::agents::attribution::ActiveSecs,
    me: Option<&AgentSessionId>,
) -> AgentListReport<'r, 'a> {
    let agents = rows.iter().map(|row| row.agent()).collect::<Vec<_>>();
    let mut report = AgentListReport {
        agents: Vec::with_capacity(rows.len()),
        rows: Vec::with_capacity(rows.len()),
    };
    for group in group_live_agents_by_worktree(&agents, snapshot) {
        let pr = group_pr(snapshot, &group.key).and_then(pr_info);
        for agent in group.agents {
            let Some(row) = rows.iter().find(|row| std::ptr::eq(row.agent(), agent)) else {
                continue;
            };
            let source = row.source();
            let mut entry = build_entry(
                demotion,
                agent,
                card_row(source, agent),
                pr,
                row.handle().to_owned(),
                me,
                now,
                ReportOverrides {
                    attention_now: Some(source.now),
                    child: child_card(source, agent),
                    runtime,
                    active_secs: crate::agents::attribution::seat_active_secs(
                        slot_records_for_agent(slots, agent),
                        active_secs,
                    ),
                    card: Some(row.card()),
                    ..ReportOverrides::default()
                },
            );
            if !row.live() {
                entry.needs_you = None;
            }
            report.agents.push(entry);
            report.rows.push(row);
        }
    }
    report
}

pub fn slot_records_for_agent<'a>(
    slots: &[Vec<&'a AgentState>],
    agent: &'a AgentState,
) -> Vec<&'a AgentState> {
    slots
        .iter()
        .find(|slot| slot.iter().any(|record| record.agent_id == agent.agent_id))
        .cloned()
        .unwrap_or_else(|| vec![agent])
}

#[expect(
    clippy::too_many_arguments,
    reason = "report projection keeps durable demotion and presentation overrides explicit"
)]
pub fn build_entry(
    demotion: &crate::agents::ParkDemotion,
    agent: &AgentState,
    row: Option<&SidebarRow>,
    pr: Option<PrInfo>,
    handle: String,
    me: Option<&AgentSessionId>,
    now: Timestamp,
    overrides: ReportOverrides<'_>,
) -> AgentReportEntry {
    let attention_now = overrides.attention_now.unwrap_or(now);
    let card = row.and_then(SidebarRow::as_agent);
    let child = overrides.child;
    let (status, phase) = overrides
        .card
        .unwrap_or_else(|| card_status(agent, row, child, demotion, now));
    let displayed_error = agent.displayed_turn_error(now);
    let turn_error = displayed_error.map(|(class, error)| TurnErrorReport {
        class,
        label: row
            .and_then(SidebarRow::turn_error_label)
            .or(error.label.as_deref())
            .map(ToOwned::to_owned),
    });
    let fallback_card;
    let description_card = match card {
        Some(card) => card,
        None => {
            fallback_card = AgentCard {
                status,
                phase,
                turn_error_label: child
                    .and_then(|child| child.turn_error_label.clone())
                    .or_else(|| turn_error.as_ref().and_then(|error| error.label.clone())),
                ..AgentCard::from_agent(agent, now)
            };
            &fallback_card
        }
    };
    let mut description = match description_card.description(now) {
        CardDescription::Error(text)
        | CardDescription::Retrying(text)
        | CardDescription::Wait(text)
        | CardDescription::Activity(text)
        | CardDescription::PredecessorEnded(text) => Some(text),
        CardDescription::None => None,
    };
    if let Some(card) =
        card.filter(|card| card.status == AgentStatus::Running && card.phase == TurnPhase::Idle)
    {
        let children = card
            .current_sub_agents()
            .filter(|child| child.holds_parent_turn())
            .map(|child| format!("@{}", child.petname.as_deref().unwrap_or(&child.name)))
            .collect::<Vec<_>>();
        if !children.is_empty() {
            let plural = if children.len() == 1 { "" } else { "s" };
            let suffix = format!(
                "on {} subagent{plural} ({})",
                children.len(),
                children.join(", ")
            );
            description = Some(
                description.map_or_else(|| suffix.clone(), |text| format!("{text} · {suffix}")),
            );
        }
    }
    let model = model_report(agent);
    let pane = row
        .and_then(|row| row.pane.as_ref())
        .or(agent.pane.as_ref())
        .map(|pane| pane.pane_id.to_string());
    let cost_usd = overrides.effort.map_or_else(
        || card.and_then(AgentCard::cost_usd),
        |effort| effort.cost_usd,
    );
    let effort_tokens = overrides
        .effort
        .map(|effort| effort.tokens)
        .filter(|tokens| tokens.display_total() > 0);
    let budget = budget_report(overrides.runtime, agent, overrides.budget_cost_usd);

    let ask = if card.is_some_and(|card| card.delegated_wait.is_some()) {
        None
    } else {
        agent.attention_ask(attention_now).map(AskReport::from)
    };

    AgentReportEntry {
        id: agent.agent_id.clone(),
        kind: agent.kind.clone(),
        login: agent.login.as_ref().map(|_| agent.login_key()),
        handle,
        name: agent.name.clone(),
        name_explicit: agent.name_explicit,
        profile: agent
            .profile
            .as_deref()
            .map(|profile| crate::config::public_profile_name(profile).to_owned()),
        checkout: agent.checkout.clone(),
        add_dirs: agent.add_dirs.clone(),
        untrusted_checkout: agent.untrusted_checkout,
        role: agent.role.clone(),
        team: agent.team.clone(),
        mode: agent.mode,
        launch_warnings: agent.launch_warnings.clone(),
        me: me == Some(&agent.agent_id),
        status,
        end_reason: agent.end_reason,
        pending_waits: agent.pending_waits.clone(),
        needs_you: crate::store::snapshot::needs_you(agent, row, child, demotion, attention_now),
        idle_stop: agent.idle_stop.clone(),
        hibernation: agent.hibernation.clone(),
        background_shells: agent.background_shells.clone(),
        phase,
        turn_error,
        ask,
        unread: row.is_some_and(|row| row.unread),
        attention_score: row.map_or(0, |row| row.attention_score),
        description,
        model,
        middleware: agent.middleware.clone(),
        labels: agent.labels.clone(),
        context: {
            let fill = agent.context_fill();
            let window = agent.context_window();
            ContextReport {
                fill_pct: fill.and_then(ContextFill::display_percent),
                used_tokens: fill.and_then(ContextFill::tokens),
                window,
                capacity: agent
                    .native_compaction()
                    .map(|limits| limits.capacity)
                    .or(window),
                severity: card.and_then(|card| card.context_severity),
                compactions: agent.compaction_count,
                compacting: agent.is_compacting(now),
            }
        },
        stats: {
            let reading = agent.usage.reading();
            let call = reading.and_then(crate::agents::context::reading::ContextReading::call);
            StatsReport {
                total_tokens: effort_tokens
                    .map(crate::agents::spending::EffortTokens::display_total)
                    .or_else(|| {
                        call.map(|call| call.input_tokens().saturating_add(call.output()))
                            .or_else(|| {
                                reading.and_then(
                                    crate::agents::context::reading::ContextReading::occupancy_tokens,
                                )
                            })
                    }),
                fresh_input_tokens: effort_tokens.map(|tokens| tokens.input).or_else(|| {
                    call.and_then(crate::agents::context::reading::CallSplit::raw_fresh_input)
                }),
                cache_read_tokens: effort_tokens.map(|tokens| tokens.cache_read).or_else(|| {
                    call.and_then(crate::agents::context::reading::CallSplit::raw_cache_read)
                }),
                cache_write_tokens: effort_tokens.map(|tokens| tokens.cache_write).or_else(|| {
                    call.and_then(crate::agents::context::reading::CallSplit::raw_cache_write)
                }),
                output_tokens: effort_tokens.map(|tokens| tokens.output).or_else(|| {
                    call.and_then(crate::agents::context::reading::CallSplit::raw_output)
                }),
                cost_usd,
                active_secs: overrides.active_secs,
                tool_calls: agent.tool_calls.clone(),
                tool_repeat: agent.tool_repeat.clone(),
            }
        },
        timeline: TimelineReport {
            registered_at: agent.registered_at,
            turn_started_at: agent.turn_started_at,
            last_activity: agent.last_activity,
            last_seen: agent.last_seen,
            idle_since: agent_idle_since(agent, row),
        },
        placement: PlacementReport {
            channel: agent.lane_name().map(String::from),
            worktree: agent.worktree_path.clone(),
            branch: agent.worktree_branch.clone(),
            pane,
            pr,
        },
        budget,
        sub_agents: card
            .map(|card| {
                card.current_sub_agents()
                    .map(|sub_agent| SubAgentReport {
                        id: sub_agent.id.clone(),
                        name: sub_agent
                            .petname
                            .clone()
                            .unwrap_or_else(|| sub_agent.name.clone()),
                        status: sub_agent.status,
                        phase: sub_agent.phase,
                        model: model_label(sub_agent.model.as_deref(), sub_agent.effort.as_deref()),
                        tokens: sub_agent.tokens,
                        elapsed_secs: sub_agent.elapsed_secs,
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn budget_report(
    runtime: Option<&crate::RuntimePaths>,
    agent: &AgentState,
    session_cost: Option<f64>,
) -> BudgetReport {
    let park = agent.budget_park.as_ref();
    let fallback_cap = park
        .map(|park| crate::harness::budget::BudgetSpec {
            cap_usd: park.cap_usd,
            window: park.window,
        })
        .or_else(|| {
            agent
                .budget
                .as_deref()
                .and_then(|raw| raw.parse::<crate::harness::budget::BudgetSpec>().ok())
        });
    let (cap, spent_usd) = match runtime {
        Some(runtime) => {
            let spend = crate::harness::budget::agent_budget_spend(runtime, agent, session_cost);
            (spend.cap, spend.spent_usd)
        }
        None => {
            let spent_usd = park.map(|park| park.spend_usd).or_else(|| {
                fallback_cap.and_then(|cap| {
                    crate::harness::budget::total_cost_usd(agent)
                        .or(session_cost)
                        .map(|total| {
                            crate::harness::budget::BudgetLedger::new(cap).spend_usd(total)
                        })
                })
            });
            (fallback_cap, spent_usd)
        }
    };
    BudgetReport {
        cap: cap.map(|cap| cap.to_string()),
        spent_usd,
        parked: park.is_some(),
        park: park.map(crate::agents::BudgetPark::label),
    }
}

pub fn model_report(agent: &AgentState) -> ModelReport {
    let context = agent.context.as_ref();
    let id = context
        .and_then(|context| context.model_id.clone())
        .or_else(|| agent.model.clone());
    let effort = context
        .and_then(|context| context.effort.clone())
        .or_else(|| agent.effort.clone());
    let parsed = crate::agents::model_display::model_label_source(
        context.and_then(|context| context.model_display_name.as_deref()),
        context.and_then(|context| context.model_id.as_deref()),
        agent.model.as_deref(),
    )
    .map(crate::agents::model_display::ParsedModel::parse);
    let json_display = parsed
        .as_ref()
        .map(|parsed| parsed.display_with_window(None));
    let human_display = parsed
        .as_ref()
        .map(|parsed| parsed.display_with_window(Some(agent.kind.as_str())));
    let label = model_label(json_display.as_deref(), effort.as_deref());
    let human_label = model_label(human_display.as_deref(), effort.as_deref());
    ModelReport {
        id,
        effort,
        fast: agent.fast_mode(),
        label,
        human_label,
        tier: agent.tier.clone(),
    }
}

fn model_label(model: Option<&str>, effort: Option<&str>) -> Option<String> {
    match (model, effort) {
        (Some(model), Some(effort)) => Some(format!("{model}@{effort}")),
        (Some(model), None) => Some(model.to_owned()),
        (None, Some(effort)) => Some(format!("auto@{effort}")),
        (None, None) => None,
    }
}

pub fn agent_pr(snapshot: &SidebarSnapshot, agent: &AgentState) -> Option<PrInfo> {
    snapshot
        .worktree_groups
        .iter()
        .find(|group| {
            group
                .rows
                .iter()
                .any(|row| row.is_agent() && row.id == agent.agent_id.as_str())
        })
        .and_then(pr_info)
}

pub fn group_pr<'a>(snapshot: &'a SidebarSnapshot, key: &str) -> Option<&'a SidebarWorktreeGroup> {
    snapshot
        .worktree_groups
        .iter()
        .find(|group| group.key == key)
}

pub fn pr_info(group: &SidebarWorktreeGroup) -> Option<PrInfo> {
    let state = group.pr_state?;
    Some(PrInfo {
        number: group.pr_number,
        state,
        ci: (state == WorktreePrState::Open)
            .then_some(group.ci)
            .flatten(),
    })
}
