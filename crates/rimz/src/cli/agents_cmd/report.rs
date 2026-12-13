use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Serialize;

use crate::cli::render;
use rimz::address::selector::AgentRow;
use rimz::agents::PermissionMode;
use rimz::agents::context::reading::ContextFill;
use rimz::agents::{
    AgentCardRef, AgentState, AgentStatus, ContextSeverity, OpenAsk, TurnErrorClass, TurnPhase,
};
use rimz::ids::{AgentKind, AgentSessionId, LoginKey, PaneId};
use rimz::store::snapshot::{
    AgentCard, CardDescription, SidebarRow, SidebarSnapshot, SidebarSubAgent, SubAgentTokens,
    WorktreeCi, WorktreePrState, agent_idle_since, card_status, group_live_agents_by_worktree,
};
#[cfg(test)]
use rimz::store::snapshot::{PaneAgent, RowCard};

pub(super) const AGENT_LIST_SCHEMA: u8 = 2;

#[derive(Clone, Debug)]
pub(super) struct AgentListReport<'r, 'a> {
    pub agents: Vec<AgentReportEntry>,
    /// The row each entry was built from, in the same order.
    pub rows: Vec<&'r AgentRow<'a>>,
}

/// `agents list --json`: one entry per selected row.
#[derive(Debug, Serialize)]
pub(super) struct AgentListJson {
    schema: u8,
    agents: Vec<serde_json::Value>,
}

impl AgentListJson {
    /// Each row's flat fields beside its card detail. The row's keys win, the
    /// detail's `model` object moves to `model_detail` beside the flat `model`,
    /// and `sub_agents` leaves, since each launched child is a row of its own.
    pub(super) fn new(report: &AgentListReport<'_, '_>) -> serde_json::Result<Self> {
        let mut agents = Vec::with_capacity(report.agents.len());
        for (entry, row) in report.agents.iter().zip(&report.rows) {
            let mut fields = serde_json::Map::new();
            if let serde_json::Value::Object(flat) = serde_json::to_value(row)? {
                fields = flat;
            }
            if let serde_json::Value::Object(detail) = serde_json::to_value(entry)? {
                for (key, value) in detail {
                    let key = match key.as_str() {
                        "sub_agents" => continue,
                        "model" => "model_detail".to_owned(),
                        _ => key,
                    };
                    fields.entry(key).or_insert(value);
                }
            }
            agents.push(serde_json::Value::Object(fields));
        }
        Ok(Self {
            schema: AGENT_LIST_SCHEMA,
            agents,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct AgentReportEntry {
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
    #[serde(skip)]
    pub needs_you: Option<rimz::store::snapshot::NeedsYou>,
    pub pending_waits: Vec<rimz::agents::state::PendingWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<rimz::agents::PendingIdleStop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hibernation: Option<rimz::agents::state::Hibernation>,
    pub background_shells: Vec<rimz::agents::BackgroundShell>,
    pub phase: TurnPhase,
    pub turn_error: Option<TurnErrorReport>,
    pub ask: Option<AskReport>,
    pub unread: bool,
    pub attention_score: u32,
    pub description: Option<String>,
    pub model: ModelReport,
    pub context: ContextReport,
    pub stats: StatsReport,
    pub timeline: TimelineReport,
    pub placement: PlacementReport,
    pub budget: BudgetReport,
    pub sub_agents: Vec<SubAgentReport>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TurnErrorReport {
    pub class: TurnErrorClass,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct AskReport {
    pub id: rimz::ids::AskId,
    pub kind: rimz::agents::AskKind,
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
pub(super) struct ModelReport {
    pub id: Option<String>,
    pub effort: Option<String>,
    pub fast: bool,
    pub label: Option<String>,
    #[serde(skip)]
    pub human_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<rimz::agents::TierStamp>>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ContextReport {
    pub fill_pct: Option<u8>,
    pub used_tokens: Option<u64>,
    pub window: Option<u64>,
    pub capacity: Option<u64>,
    pub severity: Option<ContextSeverity>,
    pub compactions: u32,
    pub compacting: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct StatsReport {
    pub total_tokens: Option<u64>,
    pub fresh_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub active_secs: Option<u64>,
    pub tool_calls: BTreeMap<String, u32>,
    pub tool_repeat: Option<rimz::agent_activity::ToolRepeat>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TimelineReport {
    pub registered_at: Option<Timestamp>,
    pub turn_started_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    pub last_seen: Timestamp,
    pub idle_since: Timestamp,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct PlacementReport {
    pub channel: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub pane: Option<String>,
    pub pr: Option<PrInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct PrInfo {
    pub number: Option<u64>,
    pub state: WorktreePrState,
    pub ci: Option<WorktreeCi>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct BudgetReport {
    pub cap: Option<String>,
    pub spent_usd: Option<f64>,
    pub parked: bool,
    pub park: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct SubAgentReport {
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
pub(super) struct ReportOverrides<'a> {
    pub attention_now: Option<Timestamp>,
    pub child: Option<&'a SidebarSubAgent>,
    pub runtime: Option<&'a rimz::RuntimePaths>,
    pub effort: Option<rimz::agents::spending::SlotEffort>,
    pub active_secs: Option<u64>,
    pub budget_cost_usd: Option<f64>,
    /// The displayed status and phase, when the caller already projected them.
    pub card: Option<(AgentStatus, TurnPhase)>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SelfIdentity {
    pane: Option<PaneId>,
    kind: Option<AgentKind>,
    name: Option<String>,
    profile: Option<String>,
    role: Option<String>,
}

impl SelfIdentity {
    pub fn from_env() -> Self {
        Self {
            pane: rimz::mux::ambient_pane_id(),
            kind: env_string(rimz::harness::launch::ENV_AGENT_KIND).map(AgentKind::new_unchecked),
            name: env_string(rimz::harness::launch::ENV_AGENT_NAME),
            profile: env_string(rimz::harness::launch::ENV_AGENT_PROFILE),
            role: env_string(rimz::harness::launch::ENV_AGENT_ROLE),
        }
    }

    pub fn resolve(&self, snapshot: &SidebarSnapshot) -> Option<AgentSessionId> {
        if let Some(pane) = self.pane.as_ref()
            && let Some(agent_id) = snapshot
                .agent_panes
                .iter()
                .find(|binding| &binding.pane_id == pane)
                .and_then(|binding| binding.agent_id.clone())
        {
            return Some(agent_id);
        }

        let kind = self.kind.as_ref()?;
        let mut matches = rimz::address::addressable_agents(snapshot)
            .into_iter()
            .filter(|agent| agent.ended_at.is_none())
            .filter(|agent| {
                launch_identity_matches(
                    agent,
                    kind,
                    self.name.as_deref(),
                    self.profile.as_deref(),
                    self.role.as_deref(),
                )
            });
        let agent_id = matches.next()?.agent_id.clone();
        matches.next().is_none().then_some(agent_id)
    }
}

/// One entry per row, in the room's group order. Each entry reads its card
/// against the row's own snapshot and takes the row's status, phase, and
/// address, so the table, the summary, and the filter agree. A closed
/// session's row never needs you: nothing can be answered in a closed pane.
pub(super) fn build_list_report<'r, 'a>(
    demotion: &rimz::agents::ParkDemotion,
    snapshot: &SidebarSnapshot,
    rows: &[&'r AgentRow<'a>],
    now: Timestamp,
    runtime: Option<&rimz::RuntimePaths>,
    slots: &[Vec<&AgentState>],
    active_secs: &rimz::agents::attribution::ActiveSecs,
) -> AgentListReport<'r, 'a> {
    let me = SelfIdentity::from_env().resolve(snapshot);
    let agents = rows.iter().map(|row| row.agent()).collect::<Vec<_>>();
    let mut report = AgentListReport {
        agents: Vec::with_capacity(rows.len()),
        rows: Vec::with_capacity(rows.len()),
    };
    for group in group_live_agents_by_worktree(&agents, snapshot) {
        let pr = super::list::group_pr(snapshot, &group.key).and_then(super::list::pr_info);
        for agent in group.agents {
            let Some(row) = rows.iter().find(|row| std::ptr::eq(row.agent(), agent)) else {
                continue;
            };
            let source = row.source();
            let mut entry = build_entry(
                demotion,
                agent,
                row_for_agent(source, agent),
                pr,
                row.handle().to_owned(),
                me.as_ref(),
                now,
                ReportOverrides {
                    attention_now: Some(source.now),
                    child: child_for_agent(source, agent),
                    runtime,
                    active_secs: rimz::agents::attribution::seat_active_secs(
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

pub(super) fn slot_records_for_agent<'a>(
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
pub(super) fn build_entry(
    demotion: &rimz::agents::ParkDemotion,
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
        | CardDescription::Wait(text)
        | CardDescription::Activity(text) => Some(text),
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
            .map(|profile| rimz::config::public_profile_name(profile).to_owned()),
        checkout: agent.checkout.clone(),
        add_dirs: agent.add_dirs.clone(),
        untrusted_checkout: agent.untrusted_checkout,
        role: agent.role.clone(),
        team: agent.team.clone(),
        mode: agent.mode,
        launch_warnings: agent.launch_warnings.clone(),
        me: me == Some(&agent.agent_id),
        status,
        pending_waits: agent.pending_waits.clone(),
        needs_you: rimz::store::snapshot::needs_you(agent, row, child, demotion, attention_now),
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
            let call = reading.and_then(rimz::agents::context::reading::ContextReading::call);
            StatsReport {
                total_tokens: effort_tokens
                    .map(rimz::agents::spending::EffortTokens::display_total)
                    .or_else(|| {
                        call.map(|call| call.input_tokens().saturating_add(call.output()))
                            .or_else(|| {
                                reading.and_then(
                                    rimz::agents::context::reading::ContextReading::occupancy_tokens,
                                )
                            })
                    }),
                fresh_input_tokens: effort_tokens.map(|tokens| tokens.input).or_else(|| {
                    call.and_then(rimz::agents::context::reading::CallSplit::raw_fresh_input)
                }),
                cache_read_tokens: effort_tokens.map(|tokens| tokens.cache_read).or_else(|| {
                    call.and_then(rimz::agents::context::reading::CallSplit::raw_cache_read)
                }),
                cache_write_tokens: effort_tokens.map(|tokens| tokens.cache_write).or_else(|| {
                    call.and_then(rimz::agents::context::reading::CallSplit::raw_cache_write)
                }),
                output_tokens: effort_tokens.map(|tokens| tokens.output).or_else(|| {
                    call.and_then(rimz::agents::context::reading::CallSplit::raw_output)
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
    runtime: Option<&rimz::RuntimePaths>,
    agent: &AgentState,
    session_cost: Option<f64>,
) -> BudgetReport {
    let park = agent.budget_park.as_ref();
    let fallback_cap = park
        .map(|park| rimz::harness::budget::BudgetSpec {
            cap_usd: park.cap_usd,
            window: park.window,
        })
        .or_else(|| {
            agent
                .budget
                .as_deref()
                .and_then(|raw| raw.parse::<rimz::harness::budget::BudgetSpec>().ok())
        });
    let (cap, spent_usd) = match runtime {
        Some(runtime) => {
            let spend = rimz::harness::budget::agent_budget_spend(runtime, agent, session_cost);
            (spend.cap, spend.spent_usd)
        }
        None => {
            let spent_usd = park.map(|park| park.spend_usd).or_else(|| {
                fallback_cap.and_then(|cap| {
                    rimz::harness::budget::total_cost_usd(agent)
                        .or(session_cost)
                        .map(|total| rimz::harness::budget::BudgetLedger::new(cap).spend_usd(total))
                })
            });
            (fallback_cap, spent_usd)
        }
    };
    BudgetReport {
        cap: cap.map(|cap| cap.to_string()),
        spent_usd,
        parked: park.is_some(),
        park: park.map(rimz::agents::BudgetPark::label),
    }
}

pub(super) fn row_for_agent<'a>(
    snapshot: &'a SidebarSnapshot,
    agent: &AgentState,
) -> Option<&'a SidebarRow> {
    rimz::address::selector::card_row(snapshot, agent)
}

pub(super) fn child_for_agent<'a>(
    snapshot: &'a SidebarSnapshot,
    agent: &AgentState,
) -> Option<&'a SidebarSubAgent> {
    rimz::address::selector::child_card(snapshot, agent)
}

/// Where a started list prints, which places its group names and rows.
#[derive(Clone, Copy)]
pub(super) enum StartedPlace {
    /// Under `show`'s Started heading: names indented 2, rows 4, no blank lines.
    Card,
    /// Under a receipt's line: a blank line before each name at column 0, rows indented 2.
    Receipt,
}

/// What an agent started, one headed table per group that has rows (`headings` names the
/// holding, closing, and outliving groups), as `agents show` and the `--when-idle` receipt print
/// it.
pub(super) fn render_started(
    w: &mut impl std::io::Write,
    started: &rimz::harness::idle_stop::started::Started,
    headings: [&str; 3],
    place: StartedPlace,
    now: jiff::Timestamp,
) -> std::io::Result<()> {
    let (names, gap) = match place {
        StartedPlace::Card => (2, false),
        StartedPlace::Receipt => (0, true),
    };
    // One table, so the columns line up from group to group.
    let mut table = render::Table::new(["kind", "name", "state", "facts", "command"])
        .without_headers()
        .indent(names + 2)
        .sections(names, gap);
    let groups = [&started.holding, &started.closing, &started.outliving];
    for (heading, rows) in headings.into_iter().zip(groups) {
        if rows.is_empty() {
            continue;
        }
        table.section_cells(vec![render::cell(heading).fg(render::palette::muted())]);
        for row in rows {
            table.row(started_cells(row, now));
        }
    }
    table.render(w)
}

/// Whether `agent` is the caller as `@me` resolves it: the same launch, whichever session holds
/// it now.
pub(super) fn is_me(
    store: &rimz::Store,
    snapshot: &SidebarSnapshot,
    reader: &rimz::address::AddressContext,
    agent: &AgentState,
) -> bool {
    crate::cli::resolve_agent_one(store, snapshot, "@me", None, reader)
        .is_ok_and(|me| me.launch_key() == agent.launch_key())
}

/// What a command printed for the room at `root` starts with: `rimz`, with `--root` when the
/// reader's own commands resolve another room, by the resolver they run.
pub(super) fn rimz_for(root: &std::path::Path) -> String {
    let home = rimz::workspace::WorkspaceResolver::resolve_participant(".", None)
        .is_ok_and(|own| own.project_root == root);
    crate::cli::workflow_view::resolve::rimz_prefix((!home).then_some(root))
}

/// The warning a failed started read leaves on stderr, after `lead`; what it would have joined
/// prints without it.
pub(super) fn warn_started_unread(
    err: &mut impl std::io::Write,
    lead: &str,
    read: &anyhow::Error,
) -> std::io::Result<()> {
    writeln!(
        err,
        "warning: {lead}what it started could not be read: {read:#}"
    )
}

/// An agent's name in its provider's identity and a team's as `teams list` paints it; any
/// other name in the default foreground.
fn started_name(row: &rimz::harness::idle_stop::started::StartedRow) -> render::Cell {
    let name = render::cell(row.name.as_str());
    match (&row.provider, row.kind) {
        (Some(provider), _) => name.fg(render::palette::identity(provider.as_str())),
        (None, rimz::harness::idle_stop::started::RowKind::Team) => {
            name.fg(render::palette::accent())
        }
        (None, _) => name,
    }
}

fn started_cells(
    row: &rimz::harness::idle_stop::started::StartedRow,
    now: jiff::Timestamp,
) -> Vec<render::Cell> {
    let facts: Vec<String> = row
        .since
        .map(|since| render::rel_age(since, now))
        .into_iter()
        .chain(row.due.map(|due| render::rel_until(due, now)))
        .chain(row.detail.iter().cloned())
        .collect();
    let mut cells = vec![
        render::cell(row.kind.as_str()).fg(render::palette::meta()),
        started_name(row),
        render::cell(row.status.as_str()).fg(render::status::agent(row.tone, row.phase)),
        render::cell(facts.join(" · ")).fg(render::palette::faint()),
    ];
    cells.extend(
        row.command
            .as_deref()
            .map(|command| render::cell(command).fg(render::palette::faint())),
    );
    cells
}

pub(super) fn status_style(entry: &AgentReportEntry) -> anstyle::Style {
    render::status::agent(entry.status, entry.phase)
}

/// Context fill warms as it climbs: gold past 75%, rose past 90%.
pub(super) fn context_cell(fill_pct: Option<u8>) -> render::Cell {
    let text = fill_pct
        .map(|pct| format!("{pct}%"))
        .unwrap_or_else(|| "-".to_owned());
    let cell = render::cell(text);
    match fill_pct {
        Some(pct) if pct >= 90 => cell.fg(render::palette::alarm()),
        Some(pct) if pct >= 75 => cell.fg(render::palette::warn()),
        Some(_) => cell,
        None => cell.dash(),
    }
}

pub(super) fn model_report(agent: &AgentState) -> ModelReport {
    let context = agent.context.as_ref();
    let id = context
        .and_then(|context| context.model_id.clone())
        .or_else(|| agent.model.clone());
    let effort = context
        .and_then(|context| context.effort.clone())
        .or_else(|| agent.effort.clone());
    let parsed = rimz::agents::model_display::model_label_source(
        context.and_then(|context| context.model_display_name.as_deref()),
        context.and_then(|context| context.model_id.as_deref()),
        agent.model.as_deref(),
    )
    .map(rimz::agents::model_display::ParsedModel::parse);
    let format_with_window = |parsed: &rimz::agents::model_display::ParsedModel, home| {
        let name = parsed.render(home).full();
        parsed
            .window()
            .map_or(name.clone(), |window| format!("{name}[{window}]"))
    };
    let json_display = parsed
        .as_ref()
        .map(|parsed| format_with_window(parsed, None));
    let human_display = parsed.as_ref().map(|parsed| {
        format_with_window(
            parsed,
            rimz::agents::model_display::home_series(agent.kind.as_str()),
        )
    });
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

fn launch_identity_matches(
    agent: &AgentState,
    kind: &AgentKind,
    name: Option<&str>,
    profile: Option<&str>,
    role: Option<&str>,
) -> bool {
    if &agent.kind != kind {
        return false;
    }
    if let Some(name) = name {
        // Launch identities have no session id; an empty id is impossible for
        // adapter observations, so AgentCardRef exercises only its stable-name join.
        let env_id = AgentSessionId::from("");
        if !AgentCardRef::new(kind, &env_id, Some(name)).matches(agent.card_ref()) {
            return false;
        }
    }
    profile.is_none_or(|profile| agent.profile.as_deref() == Some(profile))
        && role.is_none_or(|role| agent.role.as_deref() == Some(role))
}

fn env_string(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests;
