//! List, show, and log loop task state.

use super::*;
use rimz::config::CheckOn;
use rimz::harness::schedule::attention::{self, InProgress, NoRoomKind, Status};
use rimz::harness::when::{Verdict, WhenExpr};
use rimz::ids::TaskId;
use schedule::fanout::{CheckoutCondition, CheckoutState};
use unicode_width::UnicodeWidthStr;

const BLOCKED_WARN_AFTER_SECS: i64 = 30 * 60;

pub(super) use crate::cli::wake_view::room_open;

struct ActionWords {
    subject: String,
    base: &'static str,
    untouched: &'static str,
}

fn action_words(action: &TaskAction) -> ActionWords {
    match action {
        TaskAction::Shell(_) => ActionWords {
            subject: format!("`{}`", action.subject()),
            base: "run",
            untouched: "not run",
        },
        TaskAction::Launch(_) => ActionWords {
            subject: format!("`{}`", action.subject()),
            base: "launch",
            untouched: "not launched",
        },
        TaskAction::Deliver(target) => ActionWords {
            subject: target.handle.clone(),
            base: "wake",
            untouched: "not woken",
        },
    }
}

pub(super) fn task_run_rule(task_action: &TaskAction) -> String {
    let words = action_words(task_action);
    format!("{} {}", words.base, words.subject)
}

pub(super) fn check_skip_decision(entry: &TaskEntry, task_action: &TaskAction) -> String {
    let words = action_words(task_action);
    let condition = match entry.on.unwrap_or_default() {
        CheckOn::Fail => "fails",
        CheckOn::Success => "passes",
        CheckOn::Any => "finishes",
    };
    format!(
        "{} {}; fires when the check {condition}",
        words.subject, words.untouched
    )
}

fn spend_label(records: &[LoopRunRecord], now: &jiff::ZonedDateTime) -> Option<String> {
    let spend_today_usd = run_log::spend_on_local_day(records, now);
    let mut segments = Vec::new();
    if run_log::has_cost_on_local_day(records, now) {
        segments.push(format!("${spend_today_usd:.2} today"));
    }
    let summary = run_log::cost_summary(records);
    if let Some(last_usd) = summary.last_usd {
        segments.push(format!("${last_usd:.2} last"));
    }
    if summary.costed_runs >= 2
        && let Some(avg_usd) = summary.avg_usd
    {
        segments.push(format!("ø ${avg_usd:.2} over {} runs", summary.costed_runs));
    }
    (!segments.is_empty()).then(|| segments.join(" · "))
}

fn source_path(source: TaskSource, entry: &TaskEntry) -> PathBuf {
    source.path(entry)
}

fn display_path(path: &Path) -> String {
    ui::home_relative(path.to_string_lossy().as_ref())
}

struct ShowView {
    name: String,
    kind: schedule::TaskKind,
    entry: TaskEntry,
    source: TaskSource,
    held: Option<rimz::trust::HeldItemRefusal>,
    timing: schedule::TaskTiming,
    status: attention::Status,
    theme: rimz::config::ThemeConfig,
    timer_active: bool,
    other_root: Option<PathBuf>,
    width: Option<usize>,
    blocker_states: BTreeMap<rimz::ids::WorkflowRunId, &'static str>,
    now_zoned: jiff::ZonedDateTime,
    records: Vec<LoopRunRecord>,
    heard: Option<run_log::HeardSummary>,
    /// The task's quiet fires, which leave no row in `records`.
    quiet: Option<run_log::QuietFires>,
    launch: Option<task_record::FireMark>,
    capacity: BTreeMap<PathBuf, list::CapacityWaitView>,
    /// The task's run in progress: its held run lock, or an active workflow run of the task.
    in_progress: Option<InProgress<InFlightRun>>,
    backlog: Option<schedule::backlog::TaskBacklog>,
    condition: String,
    subscriptions: Vec<SubscriptionView>,
    room_is_open: bool,
    strike_count: u32,
    you: bool,
    /// The agent that booked the task: its handle while the room's rows resolve it, else its id.
    booker: Option<String>,
    worktrees: Vec<schedule::fanout::CheckoutCondition>,
    worktrees_error: Option<String>,
    workflow_runs: Vec<list::WorkflowRunRow>,
    /// What the task's fires launched that is still alive.
    launches: Vec<LaunchView>,
    all: bool,
}

/// One alive launch of the task's fires, as `loop show` lists it and its `--json` names it.
#[derive(Clone, Debug, serde::Serialize)]
struct LaunchView {
    /// `workflow run`, `supervised run`, `agent` or `launch process`.
    what: &'static str,
    /// The id or `@handle#lane` its own stop takes; a launch process's pid.
    address: String,
    /// A supervised run's agent pet name.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    fire: rimz::ids::FireId,
    /// The run's state, or the agent's effective status.
    state: &'static str,
    /// The checkout or worktree it works in.
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<PathBuf>,
    /// Whether it is a workflow run, whose stop command the view offers only while it executes.
    #[serde(skip)]
    workflow: bool,
}

/// Whether an alive launch the view offers `rimz loop stop` for: an agent, a team's agents, a
/// supervised run or a launch process; a workflow run follows its own executing state.
fn offers_stop(launches: &[LaunchView]) -> bool {
    launches.iter().any(|launch| !launch.workflow)
}

impl LaunchView {
    fn new(
        launch: &schedule::launches::AliveLaunch,
        rows: &[rimz::agents::AgentState],
        now: Timestamp,
    ) -> Self {
        use schedule::launches::Launch;
        let address = launch.launch.address(rows);
        let (name, state, destination) = match &launch.launch {
            Launch::Workflow(run) => (None, "running", Some(run.checkout.clone())),
            Launch::Supervised(run) => (
                run.agent_name.clone(),
                run.status.as_str(),
                Some(run.worktree_path.clone()),
            ),
            Launch::Child { checkout, .. } => (None, "running", Some(checkout.clone())),
            Launch::Agent(agent) => (
                None,
                agent.effective_status(now).as_str(),
                agent
                    .worktree_path
                    .as_ref()
                    .or(agent.checkout.as_ref())
                    .map(PathBuf::from),
            ),
        };
        Self {
            what: launch.launch.what(),
            workflow: matches!(launch.launch, Launch::Workflow(_)),
            address,
            name,
            fire: launch.fire.clone(),
            state,
            destination,
        }
    }
}

/// The task's alive launches, or none while the task has no record.
fn launch_views(id: Option<&TaskId>, root: &Path, now: Timestamp) -> Result<Vec<LaunchView>> {
    let Some(id) = id else {
        return Ok(Vec::new());
    };
    let (alive, rows) = alive_launches(id, root)?;
    Ok(alive
        .iter()
        .map(|launch| LaunchView::new(launch, &rows, now))
        .collect())
}

fn write_launches(
    out: &mut impl Write,
    launches: &[LaunchView],
    width: Option<usize>,
) -> Result<()> {
    if launches.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nLAUNCHES")?;
    let mut table = ui::Table::new(["WHAT", "ADDRESS", "STATE", "WHERE", "FIRE"]).indent(2);
    if let Some(width) = width {
        table = table.max_width(width);
    }
    for launch in launches {
        let address = match &launch.name {
            Some(name) => format!("{} @{name}", launch.address),
            None => launch.address.clone(),
        };
        let fire = launch.fire.as_str();
        table.row([
            ui::cell(launch.what),
            ui::cell(address),
            ui::cell(launch.state),
            launch
                .destination
                .as_deref()
                .map_or_else(|| ui::cell("-").dash(), |path| ui::cell(display_path(path))),
            ui::cell(format!("…{}", &fire[fire.len().saturating_sub(8)..])),
        ]);
    }
    table.render(out)?;
    Ok(())
}

impl ShowView {
    fn takeover_refusals(&self) -> BTreeMap<&Path, CheckoutRefusals<'_>> {
        takeover_refusals(&self.records)
    }
}

struct CheckoutRefusals<'a> {
    count: usize,
    reason: &'a str,
    active_since: Option<Timestamp>,
}

fn takeover_refusals(records: &[LoopRunRecord]) -> BTreeMap<&Path, CheckoutRefusals<'_>> {
    let mut refusals = BTreeMap::<&Path, CheckoutRefusals<'_>>::new();
    for record in records {
        let Some(checkout) = record.checkout.as_deref() else {
            continue;
        };
        if record.result != LoopRunResult::TakeoverBlocked {
            refusals.remove(checkout);
            continue;
        }
        let refusal = refusals.entry(checkout).or_insert(CheckoutRefusals {
            count: 0,
            reason: "",
            active_since: None,
        });
        refusal.count += 1;
        refusal.reason = record.error.as_deref().unwrap_or_default();
        refusal.active_since.get_or_insert(record.at);
    }
    refusals
}

struct SubscriptionView {
    name: String,
    checkout: PathBuf,
    target: Option<TaskTarget>,
    signal: Option<String>,
    last: String,
    last_style: anstyle::Style,
}

fn write_attention(
    out: &mut impl Write,
    view: &ShowView,
    rows: &[WorktreeRow<'_>],
) -> std::io::Result<()> {
    let now = view.now_zoned.timestamp();
    let blocked = if view.entry.each_worktree {
        rows.iter()
            .filter_map(|row| Some((row.condition.name.clone(), row.blocked.as_ref()?.0)))
            .collect::<Vec<_>>()
    } else {
        view.takeover_refusals()
            .into_iter()
            .filter_map(|(checkout, refusal)| {
                Some((
                    checkout
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    refusal.active_since?,
                ))
            })
            .collect()
    };
    let blocked = blocked
        .into_iter()
        .filter(|(_, since)| now.duration_since(*since).as_secs() >= BLOCKED_WARN_AFTER_SECS)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        let text = format!(
            "! {} ready but blocked over 30m: {}",
            blocked.len(),
            blocked.join(", ")
        );
        write_indented_line(out, &text, view.width, Some(ui::palette::warn()))?;
    }
    Ok(())
}

struct WorktreeRow<'a> {
    condition: &'a CheckoutCondition,
    blocked: Option<(Timestamp, CheckoutRefusals<'a>)>,
    run: Option<&'a list::WorkflowRunRow>,
    armed: usize,
    short: Vec<&'a str>,
    capacity: Option<&'a list::CapacityWaitView>,
}

impl WorktreeRow<'_> {
    fn state_name(&self) -> &'static str {
        if self.capacity.is_some() {
            return "capacity";
        }
        if self.blocked.is_some() {
            return "blocked";
        }
        match self.condition.state {
            CheckoutState::Launched { .. } | CheckoutState::Workflow { .. } => "launched",
            CheckoutState::Holding { .. } => "holding",
            CheckoutState::Ready { .. } => "ready",
            CheckoutState::Fired { .. } => "fired",
            CheckoutState::Waiting { .. } => "waiting",
            CheckoutState::Unknown { .. } => "unknown",
        }
    }

    fn rank(&self) -> u8 {
        if self.capacity.is_some() {
            return 2;
        }
        if self.blocked.is_some() {
            return 0;
        }
        match self.condition.state {
            CheckoutState::Ready { .. } => 1,
            CheckoutState::Holding { .. } => 2,
            CheckoutState::Launched { .. } => 3,
            CheckoutState::Workflow { .. }
                if self
                    .run
                    .is_some_and(|run| matches!(run.state, "running" | "failed")) =>
            {
                3
            }
            CheckoutState::Waiting { .. } | CheckoutState::Unknown { .. } => 4,
            CheckoutState::Fired { .. } => 5,
            CheckoutState::Workflow { .. } => 6,
        }
    }
}

/// Orders the WORKTREES table by rank, then newest launch first inside the two
/// launched ranks, then by name. The launch time is a key of every row, `None`
/// outside those ranks: a capacity hold or a block puts a launched row in a rank
/// it shares with other states, and a tiebreak that compared launch times only
/// between two launched rows was no total order there, which panics the sort.
fn sort_worktree_rows(rows: &mut [WorktreeRow<'_>]) {
    fn key<'r>(row: &'r WorktreeRow<'_>) -> (u8, std::cmp::Reverse<Option<Timestamp>>, &'r str) {
        let rank = row.rank();
        let launched_at = match (rank, &row.condition.state) {
            (3 | 6, CheckoutState::Launched { at, .. } | CheckoutState::Workflow { at, .. }) => {
                Some(*at)
            }
            _ => None,
        };
        (rank, std::cmp::Reverse(launched_at), &row.condition.name)
    }
    rows.sort_by(|a, b| key(a).cmp(&key(b)));
}

fn worktree_expr(view: &ShowView) -> Option<&WhenExpr> {
    let schedule::Trigger::Condition { expr, .. } = &view.timing.parsed().ok()?.trigger else {
        return None;
    };
    Some(expr)
}

fn worktree_verdict(state: &CheckoutState) -> Option<&Verdict> {
    match state {
        CheckoutState::Launched { .. } | CheckoutState::Workflow { .. } => None,
        CheckoutState::Holding { verdict, .. }
        | CheckoutState::Ready { verdict, .. }
        | CheckoutState::Fired { verdict, .. }
        | CheckoutState::Waiting { verdict }
        | CheckoutState::Unknown { verdict } => Some(verdict),
    }
}

fn worktree_rows<'a>(view: &'a ShowView, expr: Option<&'a WhenExpr>) -> Vec<WorktreeRow<'a>> {
    let mut refusals = view.takeover_refusals();
    view.worktrees
        .iter()
        .map(|condition| {
            let blocked = if matches!(condition.state, CheckoutState::Ready { .. }) {
                refusals
                    .remove(condition.checkout.as_path())
                    .and_then(|refusal| Some((refusal.active_since?, refusal)))
            } else {
                None
            };
            let mut short = Vec::new();
            if let (Some(expr), Some(verdict)) = (expr, worktree_verdict(&condition.state)) {
                for (term, negated) in expr.leaves() {
                    let reading = verdict
                        .readings
                        .get(&term.key)
                        .and_then(|value| value.as_deref());
                    let met = term.truth(reading).map(|truth| truth != negated);
                    if met != Some(true) && !short.contains(&term.key.as_str()) {
                        short.push(term.key.as_str());
                    }
                }
            }
            let run = match &condition.state {
                CheckoutState::Workflow { run, .. } => {
                    view.workflow_runs.iter().find(|row| &row.id == run)
                }
                _ => None,
            };
            let checkout = condition
                .checkout
                .canonicalize()
                .unwrap_or_else(|_| condition.checkout.clone());
            let armed = view
                .subscriptions
                .iter()
                .filter(|subscription| subscription.checkout == checkout)
                .count();
            WorktreeRow {
                capacity: view.capacity.get(&condition.checkout),
                condition,
                blocked,
                run,
                armed,
                short,
            }
        })
        .collect()
}

fn write_worktrees(
    out: &mut impl Write,
    view: &ShowView,
    expr: Option<&WhenExpr>,
    mut rows: Vec<WorktreeRow<'_>>,
) -> Result<()> {
    if let Some(error) = &view.worktrees_error {
        writeln!(out, "\n{}", ui::paint(ui::palette::header(), "WORKTREES"))?;
        writeln!(out, "  worktrees unavailable: {}", first_line(error))?;
        return Ok(());
    }
    let mut counts = vec![format!("{} owned", rows.len())];
    for state in [
        "blocked", "ready", "holding", "capacity", "waiting", "unknown", "fired", "launched",
    ] {
        let count = rows.iter().filter(|row| row.state_name() == state).count();
        if count > 0 {
            counts.push(format!("{count} {state}"));
        }
    }
    writeln!(
        out,
        "\n{}",
        ui::paint(
            ui::palette::header(),
            &format!("WORKTREES ({})", counts.join(" · "))
        )
    )?;
    let mut keys = std::collections::BTreeSet::new();
    let mut repeated_keys = std::collections::BTreeSet::new();
    let terms = expr
        .map(|expr| {
            expr.leaves()
                .filter(|(term, _)| {
                    let first = keys.insert(term.key.as_str());
                    if !first {
                        repeated_keys.insert(term.key.as_str());
                    }
                    first
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    sort_worktree_rows(&mut rows);
    let rendered = rows
        .iter()
        .filter(|row| view.all || row.rank() <= 3)
        .collect::<Vec<_>>();
    let source = runtime_for_root(&view.entry.resolved_root())
        .filter(|_| view.room_is_open)
        .map(|runtime| rimz::harness::when::CiSource::read(&runtime));
    if !rendered.is_empty() {
        let has_launch = rendered.iter().any(|row| {
            matches!(
                row.condition.state,
                CheckoutState::Launched { .. } | CheckoutState::Workflow { .. }
            )
        });
        let has_reason = rendered.iter().any(|row| row.blocked.is_some());
        let mut headers = vec!["WORKTREE".to_owned(), "STATE".to_owned()];
        headers.extend(terms.iter().map(|(term, negated)| {
            if *negated && !repeated_keys.contains(term.key.as_str()) {
                format!("!{}", term.key)
            } else {
                term.key.clone()
            }
        }));
        if has_launch {
            headers.push("RUN".to_owned());
        }
        if has_reason {
            headers.push("REASON".to_owned());
        }
        let mut table = ui::Table::new(headers).indent(2);
        if let Some(width) = view.width {
            table = table.max_width(width);
        }
        let now = view.now_zoned.timestamp();
        for row in rendered {
            let state = if let Some(wait) = row.capacity {
                format!("{} · {}", wait.text(now), wait.reason())
            } else if let Some((since, _)) = &row.blocked {
                format!("ready · blocked {}", ui::rel_age(*since, now))
            } else {
                match &row.condition.state {
                    CheckoutState::Launched { at, .. } | CheckoutState::Workflow { at, .. } => {
                        format!("launched {}", ui::rel_age(*at, now))
                    }
                    CheckoutState::Holding { since, hold, .. } => {
                        schedule::TaskTimingState::Holding {
                            elapsed: Duration::from_millis(
                                u64::try_from(now.duration_since(*since).as_millis()).unwrap_or(0),
                            ),
                            hold: *hold,
                        }
                        .condition_label()
                        .unwrap_or_default()
                    }
                    CheckoutState::Ready { .. } => "ready".into(),
                    CheckoutState::Fired { .. } => "fired".into(),
                    CheckoutState::Waiting { .. } => "waiting".into(),
                    CheckoutState::Unknown { .. } => "unknown".into(),
                }
            };
            let mut cells = vec![ui::cell(&row.condition.name), ui::cell(state)];
            for (term, negated) in &terms {
                let Some(verdict) =
                    worktree_verdict(&row.condition.state).filter(|_| row.blocked.is_none())
                else {
                    cells.push(ui::cell(""));
                    continue;
                };
                let Some(value) = verdict
                    .readings
                    .get(&term.key)
                    .and_then(|value| value.as_deref())
                else {
                    let reason =
                        unread_term_reason(term, verdict, &row.condition.checkout, source.as_ref());
                    let (glyph, style) = ui::verdict(ui::status::StateRole::Unknown);
                    cells.push(ui::cell(format!("{glyph} {reason}")).fg(style));
                    continue;
                };
                if repeated_keys.contains(term.key.as_str()) {
                    cells.push(ui::cell(value));
                    continue;
                }
                let role = if term.matches(value) != *negated {
                    ui::status::StateRole::Success
                } else {
                    ui::status::StateRole::Neutral
                };
                let (glyph, style) = ui::verdict(role);
                cells.push(ui::cell(format!("{glyph} {value}")).fg(style));
            }
            if has_launch {
                let launch = if let Some(run) = row.run {
                    let mut text = format!("{}  {}", run.short_name(), run.state);
                    if !run.step.is_empty() {
                        text.push_str(&format!(" · {}", run.step));
                    }
                    if !run.detail.is_empty() {
                        text.push_str(&format!(" · {}", run.detail));
                    }
                    text
                } else if matches!(row.condition.state, CheckoutState::Launched { .. }) {
                    "fired · no run yet".to_owned()
                } else {
                    String::new()
                };
                cells.push(ui::cell(launch));
            }
            if has_reason {
                let reason = row
                    .blocked
                    .as_ref()
                    .map_or_else(String::new, |(_, refusal)| refusal.reason.to_owned());
                cells.push(ui::cell(reason));
            }
            table.row(cells);
        }
        table.render(out)?;
    }
    if !view.all {
        write_worktree_folds(out, view, expr, &rows, source.as_ref())?;
    }
    Ok(())
}

fn unread_term_reason(
    term: &rimz::harness::when::WhenTerm,
    verdict: &Verdict,
    checkout: &Path,
    source: Option<&rimz::harness::when::CiSource>,
) -> String {
    if let Some(reason) = verdict.unread.get(&term.key) {
        reason.clone()
    } else if term.reads_forge() {
        source
            .and_then(|source| source.unread_reason(&term.key, checkout))
            .map(|reason| condition::unread_reason(Some(reason)))
            .unwrap_or_else(|| "not read".into())
    } else {
        "not read".into()
    }
}

fn blocking_fold_label(
    row: &WorktreeRow<'_>,
    expr: Option<&WhenExpr>,
    source: Option<&rimz::harness::when::CiSource>,
) -> String {
    let Some((expr, verdict)) = expr.zip(worktree_verdict(&row.condition.state)) else {
        return "waiting".to_owned();
    };
    let (term, _) = expr.blocking_term(verdict);
    match verdict
        .readings
        .get(&term.key)
        .and_then(|value| value.as_deref())
    {
        Some(value) => format!("waiting: {}={value}", term.key),
        None => {
            let reason = unread_term_reason(term, verdict, &row.condition.checkout, source);
            format!("waiting: {} {reason}", term.key)
        }
    }
}

fn write_worktree_folds(
    out: &mut impl Write,
    view: &ShowView,
    expr: Option<&WhenExpr>,
    rows: &[WorktreeRow<'_>],
    source: Option<&rimz::harness::when::CiSource>,
) -> Result<()> {
    let now = view.now_zoned.timestamp();
    let mut waiting = BTreeMap::<String, usize>::new();
    for row in rows.iter().filter(|row| row.rank() == 4) {
        *waiting
            .entry(blocking_fold_label(row, expr, source))
            .or_insert(0) += 1;
    }
    let mut waiting = waiting.into_iter().collect::<Vec<_>>();
    waiting.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let mut items = Vec::<(usize, String)>::new();
    for (label, count) in waiting {
        items.push((count, label));
    }
    let fired_count = rows.iter().filter(|row| row.rank() == 5).count();
    if fired_count > 0 {
        items.push((fired_count, "fired".to_owned()));
    }
    if let Some(launched) = fold_launched(rows, now) {
        items.push(launched);
    }
    if items.is_empty() {
        return Ok(());
    }
    let count_w = items
        .iter()
        .map(|(count, _)| count.to_string().len())
        .max()
        .unwrap_or(1);
    for (count, label) in &items {
        let line = format!("{count:>count_w$}  {label}");
        write_indented_line(out, &line, view.width, Some(ui::palette::muted()))?;
    }
    let prefix = crate::cli::workflow_view::resolve::rimz_prefix(view.other_root.as_deref());
    let name = quote_shell_arg(&view.name);
    let hint = format!("→ all worktrees: {prefix} loop show {name} --all");
    write_indented_line(out, &hint, None, Some(ui::palette::muted()))?;
    Ok(())
}

fn fold_launched(rows: &[WorktreeRow<'_>], now: Timestamp) -> Option<(usize, String)> {
    let mut counts = BTreeMap::new();
    let mut newest = None;
    for row in rows.iter().filter(|row| row.rank() == 6) {
        let (at, subject, status) = match &row.condition.state {
            CheckoutState::Workflow { at, run } => (
                *at,
                row.run
                    .map_or_else(|| short_run_id(run), |run| short_run_id(&run.id)),
                row.run.map_or("gone", |run| run.state),
            ),
            _ => continue,
        };
        *counts.entry(status).or_insert(0usize) += 1;
        if newest.as_ref().is_none_or(|(_, _, latest)| at > *latest) {
            newest = Some((&row.condition.name, subject, at));
        }
    }
    let (name, subject, at) = newest?;
    let count: usize = counts.values().sum();
    let mut counts = counts.into_iter().collect::<Vec<_>>();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let breakdown = counts
        .into_iter()
        .map(|(status, count)| format!("{count} {status}"))
        .collect::<Vec<_>>()
        .join(" · ");
    Some((
        count,
        format!(
            "launched: {breakdown} · newest {name} {subject} {}",
            ui::rel_age(at, now)
        ),
    ))
}

struct ConditionReadings<'a> {
    expr: &'a WhenExpr,
    verdict: &'a Verdict,
}

impl serde::Serialize for ConditionReadings<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in self.expr.readings(self.verdict) {
            map.serialize_entry(key, &value)?;
        }
        map.end()
    }
}

#[derive(serde::Serialize)]
struct WorktreeJson<'a> {
    checkout: &'a Path,
    name: &'a str,
    state: &'static str,
    capacity_wait: Option<list::CapacityWaitView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hold_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    held_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readings: Option<ConditionReadings<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    short: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    armed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<&'a list::WorkflowRunRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked: Option<BlockedJson<'a>>,
}

#[derive(serde::Serialize)]
struct BlockedJson<'a> {
    count: usize,
    since: Timestamp,
    reason: &'a str,
}

fn worktrees_json(view: &ShowView) -> Vec<WorktreeJson<'_>> {
    let expr = worktree_expr(view);
    worktree_rows(view, expr)
        .into_iter()
        .map(|row| {
            let readings = expr
                .zip(worktree_verdict(&row.condition.state))
                .map(|(expr, verdict)| ConditionReadings { expr, verdict });
            let mut json = WorktreeJson {
                checkout: &row.condition.checkout,
                name: &row.condition.name,
                state: row.state_name(),
                capacity_wait: row.capacity.cloned(),
                since: None,
                hold_ms: None,
                held_ms: None,
                short: readings.as_ref().map(|_| row.short),
                readings,
                armed: None,
                run: row.run,
                blocked: None,
            };
            match &row.condition.state {
                CheckoutState::Launched { at } => {
                    json.since = Some(*at);
                    json.armed = Some(row.armed);
                }
                CheckoutState::Holding { since, hold, .. } => {
                    json.since = Some(*since);
                    json.hold_ms = Some(hold.as_millis());
                    json.held_ms = Some(
                        u64::try_from(
                            view.now_zoned
                                .timestamp()
                                .duration_since(*since)
                                .as_millis(),
                        )
                        .unwrap_or(0),
                    );
                }
                CheckoutState::Ready { since, .. } => json.since = Some(*since),
                CheckoutState::Fired { since, .. } => json.since = *since,
                CheckoutState::Workflow { at, .. } => json.since = Some(*at),
                CheckoutState::Waiting { .. } | CheckoutState::Unknown { .. } => {}
            }
            if let Some((since, refusal)) = row.blocked {
                json.since = Some(since);
                json.blocked = Some(BlockedJson {
                    count: refusal.count,
                    since,
                    reason: refusal.reason,
                });
            }
            json
        })
        .collect()
}

fn write_empty_history(
    out: &mut impl Write,
    name: &str,
    entry: Option<&TaskEntry>,
    allow_fire_hint: bool,
) -> std::io::Result<()> {
    if let Some(entry) = entry {
        let shape = schedule::TaskShape::compile(name, entry);
        if let Ok(TaskAction::Deliver(target)) = shape.action() {
            return writeln!(out, "wakes {}; not fired yet", target.handle);
        }
        if allow_fire_hint
            && matches!(
                shape.trigger().as_ref().map(|parsed| &parsed.trigger),
                Ok(schedule::Trigger::Schedule(_))
            )
        {
            return writeln!(
                out,
                "no runs recorded; try `rimz loop fire {}`",
                rimz::packs::one_line(name)
            );
        }
    }
    writeln!(out, "no runs recorded")
}

fn quote_shell_arg(arg: &str) -> String {
    shlex::try_quote(arg)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| rimz::packs::one_line(arg))
}

fn short_run_id(id: &rimz::ids::WorkflowRunId) -> String {
    let raw = id.as_str();
    if let Some(rest) = raw.strip_prefix("wf_")
        && rest.len() > 4
    {
        format!("wf_…{}", &rest[rest.len() - 4..])
    } else {
        raw.to_owned()
    }
}

fn write_indented_line(
    out: &mut impl Write,
    text: &str,
    width: Option<usize>,
    style: Option<anstyle::Style>,
) -> std::io::Result<()> {
    let body = match width {
        Some(width) => ui::clip_to_width(text, width.saturating_sub(2)),
        None => text.to_owned(),
    };
    match style {
        Some(style) => writeln!(out, "  {}", ui::paint(style, &body)),
        None => writeln!(out, "  {body}"),
    }
}

fn show_action_line(view: &ShowView) -> Option<String> {
    let shape = schedule::TaskShape::compile(&view.name, &view.entry);
    let action = shape.action().ok()?;
    let subject = rimz::packs::one_line(&action.subject());
    let mut text = match action.kind() {
        TaskActionKind::Shell | TaskActionKind::Workflow => format!("runs {subject}"),
        TaskActionKind::Agent | TaskActionKind::Team => format!("launches {subject}"),
        TaskActionKind::Deliver => {
            let target = subject.split('#').next().unwrap_or(&subject);
            format!("wakes {target}")
        }
    };
    if view.you && action.kind() == TaskActionKind::Deliver {
        text.push_str(" (you)");
    }
    if let Some(account) = view.entry.account.as_ref() {
        text.push_str(&format!(" · account {account}"));
    }
    if view.entry.each_worktree {
        text.push_str(" · in each worktree");
    }
    Some(text)
}

fn show_schedule_part(view: &ShowView) -> String {
    match view.timing.parsed() {
        Ok(parsed) => match &parsed.trigger {
            schedule::Trigger::Schedule(schedule) => schedule.human_describe(),
            schedule::Trigger::Watch(rimz::config::WatchSpec::Command(_)) => {
                "on command exit".to_owned()
            }
            schedule::Trigger::Condition { .. } | schedule::Trigger::Signal { .. } => {
                parsed.describe()
            }
        },
        Err(_)
            if view.held.as_ref().is_some_and(|refusal| {
                refusal.state() == rimz::trust::ItemState::Unreadable
                    && refusal.requested().is_none()
            }) =>
        {
            "unreadable".to_owned()
        }
        Err(schedule::ScheduleErr::Refused(_)) => "refused row".to_owned(),
        Err(_) => "invalid trigger".to_owned(),
    }
}

fn late_slots_phrase(
    missed: usize,
    capped: bool,
    schedule: Option<&schedule::ParsedSchedule>,
) -> String {
    let count = if capped {
        format!("{missed}+")
    } else {
        missed.to_string()
    };
    let noun = if missed == 1 && !capped {
        "slot"
    } else {
        "slots"
    };
    match schedule.and_then(schedule::ParsedSchedule::slot_unit) {
        Some(unit) => format!("{count} {unit} {noun} passed without a run"),
        None => format!("{count} {noun} passed without a run"),
    }
}

fn blocker_state<'a>(view: &'a ShowView, id: &rimz::ids::WorkflowRunId) -> &'a str {
    view.blocker_states
        .get(id)
        .copied()
        .or_else(|| {
            view.workflow_runs
                .iter()
                .find(|row| &row.id == id)
                .map(|row| row.state)
        })
        .unwrap_or("gone")
}

fn gone_run_blocker(view: &ShowView, floor: Timestamp) -> Option<&rimz::ids::WorkflowRunId> {
    let latest = view
        .records
        .iter()
        .rev()
        .find(|record| record.at >= floor)?;
    if !is_at_lock_fire(latest) {
        return None;
    }
    let blocker = latest.blocking_run.as_ref()?;
    (blocker_state(view, blocker) == "gone").then_some(blocker)
}

fn show_last_started<'a>(view: &'a ShowView) -> Option<LastStart<'a>> {
    let running = matches!(view.status, Status::Running);
    let of_record = |record: &'a LoopRunRecord| LastStart {
        at: record.at,
        took: run_duration_label(record),
        checkout: record.checkout.as_deref(),
    };
    let acting = view
        .records
        .iter()
        .rev()
        .find(|record| record.polarity().is_some());
    let newest_record = view
        .records
        .last()
        .map(|record| (record.result, of_record(record)));
    let workflow = view
        .workflow_runs
        .iter()
        .filter(|row| {
            !row.child
                && (!running || !row.live)
                && attention::since_wait_armed(Some(&view.entry), row.created_at)
        })
        .max_by_key(|row| row.created_at)
        .map(|run| LastStart {
            at: run.created_at,
            took: run.duration_ms.map(format_duration_ms),
            checkout: Some(run.checkout.as_path()),
        });
    let running_since = (!running)
        .then(|| match view.in_progress.as_ref()? {
            InProgress::Locked(in_flight) => in_flight.holder.map(|info| info.started_at),
            InProgress::Run {
                since,
                executing: true,
            } => Some(*since),
            InProgress::Run { .. } => None,
        })
        .flatten();
    last_started(LastStartInputs {
        quiet: view.quiet.as_ref().map(|quiet| of_record(&quiet.last)),
        acting: acting.map(of_record),
        newest_record,
        workflow,
        launch: view
            .launch
            .as_ref()
            .filter(|launch| !running || launch.result.is_some())
            .map(|launch| launch.at),
        running_since,
    })
}

fn show_last_output_line(view: &ShowView) -> Option<String> {
    let acting = run_log::with_quiet(run_log::acting_run(&view.records), view.quiet.as_ref())?;
    if let Some(stage) = acting.record.stages().last() {
        let line = match stage {
            RunStage::Check(check) => check
                .output
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| rimz::packs::one_line(line.trim())),
            RunStage::Judge(judge) => judge
                .reason
                .as_deref()
                .or(judge.error.as_deref())
                .and_then(|output| output.lines().rev().find(|line| !line.trim().is_empty()))
                .map(|line| rimz::packs::one_line(line.trim())),
        };
        if line.is_some() {
            return line;
        }
    }
    acting
        .record
        .last_message
        .as_deref()
        .and_then(|msg| msg.lines().rev().find(|line| !line.trim().is_empty()))
        .map(|line| rimz::packs::one_line(line.trim()))
}

enum FixLine {
    Single(String),
    Pair { first: String, second: String },
}

#[derive(Default)]
struct StatusNotes {
    cause: Option<String>,
    fix: Option<FixLine>,
    printed_logs_link: bool,
    showed_failure_output: bool,
}

fn failing_cause(view: &ShowView, reason: &str) -> (String, bool) {
    let Some(record) = view
        .records
        .iter()
        .rev()
        .find(|record| record_is_failure(record))
    else {
        return (rimz::packs::one_line(reason), false);
    };
    let head = record
        .exit_detail()
        .unwrap_or_else(|| record.result.label().to_owned());
    let detail = check_failure_line(record)
        .or_else(|| {
            record
                .error
                .as_deref()
                .map(first_line)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            record
                .last_message
                .as_deref()
                .map(first_line)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
        });
    match detail {
        Some(detail) => (format!("{head}: {}", rimz::packs::one_line(&detail)), true),
        None => (head, false),
    }
}

fn write_pair_or_split(
    out: &mut impl Write,
    first: &str,
    second: &str,
    sep: &str,
    width: Option<usize>,
) -> std::io::Result<()> {
    let combined = format!("→ {first}{sep}{second}");
    if width.is_some_and(|w| 2 + combined.width() > w) {
        write_indented_line(out, &format!("→ {first}"), None, None)?;
        write_indented_line(out, &format!("→ {second}"), None, None)
    } else {
        write_indented_line(out, &combined, None, None)
    }
}

fn write_show_header(
    out: &mut impl Write,
    view: &ShowView,
    now: Timestamp,
) -> std::io::Result<bool> {
    let display_name = rimz::packs::one_line(&view.name);
    let cell = status_cell(&view.status, &view.theme);
    let suffix_w = " · ".width() + cell.text().width();
    let head_name = match view.width {
        Some(width) if display_name.width() + suffix_w > width => {
            ui::clip_to_width(&display_name, width.saturating_sub(suffix_w))
        }
        _ => display_name,
    };
    writeln!(
        out,
        "{} · {cell}",
        ui::paint(ui::palette::header(), &head_name)
    )?;
    if let Some(action) = show_action_line(view) {
        write_indented_line(out, &action, view.width, None)?;
    }
    if let Some(rimz::config::WatchSpec::Command(command)) = &view.entry.watch {
        write_indented_line(
            out,
            &format!("watches {}", rimz::packs::one_line(command)),
            view.width,
            None,
        )?;
    }

    let mut meta = vec![show_schedule_part(view)];
    let gone_blocker = match &view.status {
        Status::Late { floor, .. } => gone_run_blocker(view, *floor),
        _ => None,
    };
    let parsed_schedule = view
        .timing
        .parsed()
        .ok()
        .and_then(|parsed| match &parsed.trigger {
            schedule::Trigger::Schedule(schedule) => Some(schedule),
            _ => None,
        });
    let state_part = match &view.status {
        Status::Running => {
            let elapsed = view.in_progress.as_ref().and_then(|run| match run {
                InProgress::Locked(in_flight) => in_flight
                    .holder
                    .map(|info| now.duration_since(info.started_at).as_secs().max(0) as u64),
                InProgress::Run { since, .. } => {
                    Some(now.duration_since(*since).as_secs().max(0) as u64)
                }
            });
            match (elapsed, view.entry.timeout.as_deref()) {
                (Some(secs), Some(timeout)) => Some(format!(
                    "running {} of {timeout} timeout",
                    ui::age_label(secs)
                )),
                (Some(secs), None) => Some(format!("running {}", ui::age_label(secs))),
                (None, Some(timeout)) => Some(format!("running (timeout {timeout})")),
                (None, None) => Some("running".to_owned()),
            }
        }
        Status::Paused { until } => Some(format!("resumes {}", ui::rel_until(*until, now))),
        Status::Off
        | Status::NotEnabled
        | Status::Disabled { .. }
        | Status::NeedsTrust(_)
        | Status::NeedsFix(_)
        | Status::NoRoom(_)
        | Status::Invalid(_)
        | Status::CheckoutGone(_)
        | Status::PrClosed(_)
        | Status::NoForge(_) => Some("will not fire".to_owned()),
        Status::Late { missed, capped, .. } if gone_blocker.is_some() => {
            Some(late_slots_phrase(*missed, *capped, parsed_schedule))
        }
        Status::Late { .. }
        | Status::Ok
        | Status::Waiting
        | Status::Failing(_)
        | Status::Asking(_)
        | Status::Lost(_) => match view.timing.state() {
            schedule::TaskTimingState::Due(_) => Some("due".to_owned()),
            schedule::TaskTimingState::Upcoming(next) => {
                let until = ui::rel_until(next, now);
                Some(if until == "due" {
                    until
                } else {
                    format!("next {until}")
                })
            }
            state @ (schedule::TaskTimingState::Holding { .. }
            | schedule::TaskTimingState::Fired)
                if !view.entry.each_worktree =>
            {
                state.condition_label()
            }
            _ => None,
        },
    };
    if let Some(part) = state_part {
        meta.push(part);
    }
    if let Some(LastStart { at, took, checkout }) = show_last_started(view) {
        let verb = if matches!(view.status, Status::Running) {
            "previous"
        } else {
            "last"
        };
        let mut last = format!("{verb} {}", ui::rel_age(at, now));
        if view.entry.each_worktree
            && let Some(wt) = checkout
                .filter(|path| *path != view.entry.resolved_root().as_path())
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy())
        {
            last.push_str(&format!(" in {wt}"));
        }
        if let Some(took) = took {
            last.push_str(&format!(", took {took}"));
        }
        meta.push(last);
    }
    if !view.entry.each_worktree
        && let Some(worktree) = list::worktree_name(&view.entry, &view.entry.run_dir())
    {
        meta.push(format!("in {worktree}"));
    }
    write_indented_line(out, &meta.join(" · "), view.width, None)?;

    let prefix = crate::cli::workflow_view::resolve::rimz_prefix(view.other_root.as_deref());
    let name = quote_shell_arg(&view.name);
    let status_notes = match &view.status {
        Status::Ok | Status::Paused { .. } => StatusNotes::default(),
        Status::Waiting => StatusNotes {
            cause: (!view.entry.each_worktree)
                .then(|| {
                    view.capacity
                        .values()
                        .min_by_key(|wait| wait.since)
                        .map(|wait| format!("{} · {}", wait.text(now), wait.reason()))
                })
                .flatten(),
            ..Default::default()
        },
        Status::Running => StatusNotes {
            fix: Some(FixLine::Single(format!(
                "stop it: {prefix} loop stop {name}"
            ))),
            ..Default::default()
        },
        Status::Off => StatusNotes {
            fix: Some(FixLine::Single(format!("{prefix} loop enable {name}"))),
            ..Default::default()
        },
        Status::NotEnabled => StatusNotes {
            cause: Some("repo task, not enabled here".to_owned()),
            fix: Some(FixLine::Single(format!(
                "enable here: {prefix} loop enable {name}"
            ))),
            ..Default::default()
        },
        Status::Disabled { strikes, .. } => {
            let noun = if *strikes == 1 { "failure" } else { "failures" };
            StatusNotes {
                cause: Some(format!("disabled after {strikes} {noun}")),
                fix: Some(FixLine::Pair {
                    first: format!("{prefix} loop enable {name}"),
                    second: format!("why: {prefix} loop logs {name}"),
                }),
                printed_logs_link: true,
                showed_failure_output: false,
            }
        }
        Status::NeedsTrust(reason) => {
            let review = format!("review: {prefix} trust status");
            let fix = if let Some(refusal) = &view.held {
                let grant_raw = refusal.grant_command();
                let grant = grant_raw
                    .strip_prefix("rimz ")
                    .map_or(grant_raw.clone(), |rest| format!("{prefix} {rest}"));
                let second = if refusal.state() == rimz::trust::ItemState::Unreadable {
                    format!("fix readability, then: {grant}")
                } else {
                    format!("then: {grant}")
                };
                FixLine::Pair {
                    first: review,
                    second,
                }
            } else {
                FixLine::Single(review)
            };
            StatusNotes {
                cause: Some(rimz::packs::one_line(reason)),
                fix: Some(fix),
                ..Default::default()
            }
        }
        Status::Late { missed, capped, .. } => match gone_blocker {
            Some(blocker) => StatusNotes {
                cause: Some(format!(
                    "each fire waits on run {}, which is gone",
                    short_run_id(blocker)
                )),
                ..Default::default()
            },
            None => StatusNotes {
                cause: Some(late_slots_phrase(*missed, *capped, parsed_schedule)),
                fix: (!view.entry.each_worktree)
                    .then(|| FixLine::Single(format!("run it now: {prefix} loop fire {name}"))),
                ..Default::default()
            },
        },
        Status::Failing(reason) => {
            let (cause, showed_failure_output) = failing_cause(view, reason);
            StatusNotes {
                cause: Some(cause),
                fix: Some(FixLine::Single(format!("{prefix} loop logs {name}"))),
                printed_logs_link: true,
                showed_failure_output,
            }
        }
        Status::NoRoom(kind) => StatusNotes {
            cause: Some(kind.reason().to_owned()),
            fix: Some(FixLine::Single(
                match kind {
                    NoRoomKind::Clock => "open the room, or: rimz loop timer install",
                    NoRoomKind::Forge => "open the room so its sidebar probes the forge",
                }
                .to_owned(),
            )),
            ..Default::default()
        },
        Status::NeedsFix(reason) => StatusNotes {
            cause: Some(rimz::packs::one_line(reason)),
            fix: Some(FixLine::Single(format!("{prefix} doctor"))),
            ..Default::default()
        },
        Status::Invalid(reason) | Status::NoForge(reason) => StatusNotes {
            cause: Some(rimz::packs::one_line(reason)),
            ..Default::default()
        },
        Status::Asking(reason) => StatusNotes {
            cause: Some(rimz::packs::one_line(reason)),
            fix: view
                .workflow_runs
                .iter()
                .find(|row| row.live && row.reason == Some("asking"))
                .and_then(|row| row.command.as_deref())
                .map(|command| FixLine::Single(command.to_owned())),
            ..Default::default()
        },
        Status::CheckoutGone(reason) | Status::PrClosed(reason) => StatusNotes {
            cause: Some(rimz::packs::one_line(reason)),
            fix: Some(FixLine::Single(format!(
                "remove it: {prefix} loop remove {name}"
            ))),
            ..Default::default()
        },
        Status::Lost(reason) => StatusNotes {
            cause: Some(rimz::packs::one_line(reason)),
            fix: Some(FixLine::Single(format!("{prefix} loop logs {name}"))),
            printed_logs_link: true,
            showed_failure_output: false,
        },
    };

    if let Some(cause) = &status_notes.cause {
        write_indented_line(
            out,
            &format!("{} {cause}", cell.glyph),
            view.width,
            Some(cell.style),
        )?;
    }
    match &status_notes.fix {
        Some(FixLine::Single(line)) => {
            write_indented_line(out, &format!("→ {line}"), None, None)?;
        }
        Some(FixLine::Pair { first, second }) => {
            write_pair_or_split(out, first, second, " · ", view.width)?;
        }
        None => {}
    }

    if !status_notes.showed_failure_output
        && let Some(output) = show_last_output_line(view)
    {
        write_indented_line(out, &format!("last output: {output}"), view.width, None)?;
    }

    Ok(status_notes.printed_logs_link)
}

fn workflow_state_cell(state: &str) -> ui::Cell {
    let (glyph, style) = match state {
        "done" => ("✓", ui::palette::good()),
        "failed" => ("✗", ui::palette::alarm()),
        "running" => ("▸", ui::palette::cool()),
        "canceled" => ("○", ui::palette::warn()),
        _ => ("○", ui::palette::muted()),
    };
    ui::cell(format!("{glyph} {state}")).fg(style)
}

fn history_status_cell(
    record: &LoopRunRecord,
    count: usize,
    wf: Option<&list::WorkflowRunRow>,
) -> ui::Cell {
    if record.result == LoopRunResult::Launched
        && let Some(wf) = wf
    {
        return workflow_state_cell(wf.state);
    }
    let (glyph, mut label, style) = match (&record.watch, record.result) {
        (None, LoopRunResult::Completed) => ("✓", "ok".to_owned(), ui::palette::good()),
        (None, LoopRunResult::Failed) => {
            let label = record
                .exit_detail()
                .unwrap_or_else(|| record.result.label().to_owned());
            ("✗", label, ui::palette::alarm())
        }
        _ => {
            let status = run_status(record);
            (status.glyph, status.label, status.style)
        }
    };
    if count > 1 || (record.result == LoopRunResult::TakeoverBlocked && record.checkout.is_some()) {
        label.push_str(&format!(" ×{count}"));
    }
    ui::cell(format!("{glyph} {label}")).fg(style)
}

fn history_fire_note(
    row: &CollapsedRunRow<'_>,
    wf: Option<&list::WorkflowRunRow>,
    view: &ShowView,
    took_has_duration: bool,
    now: Timestamp,
) -> Option<String> {
    let mut parts = Vec::new();
    let record = row.latest;
    if row.key.result == LoopRunResult::TakeoverBlocked
        && let Some(checkout) = row.key.checkout
    {
        parts.push(format!(
            "{} · {} · since {}",
            checkout.file_name().unwrap_or_default().to_string_lossy(),
            record.error.as_deref().unwrap_or_default(),
            ui::rel_age(row.oldest, now)
        ));
    } else if row.kind == RunRowKind::Trailing {
        if let Some(blocker) = &record.blocking_run {
            let state = blocker_state(view, blocker);
            parts.push(format!("waited on run {}, {state}", short_run_id(blocker)));
        } else if let Some(holder) = record.holder {
            parts.push(format!("waited on pid {}", holder.pid));
        } else if let Some(error) = record
            .error
            .as_deref()
            .map(first_line)
            .filter(|line| !line.is_empty())
        {
            parts.push(error.to_owned());
        }
    } else {
        if let Some(checkout) = record
            .checkout
            .as_deref()
            .filter(|path| {
                view.entry.each_worktree || *path != view.entry.resolved_root().as_path()
            })
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
        {
            parts.push(checkout.into_owned());
        }
        if took_has_duration && let Some(span) = row.span_note() {
            parts.push(span);
        }
        if let Some(late) = late_note(record) {
            parts.push(late);
        }
        if let Some(waited) = record.throttle_wait_ms {
            parts.push(format!("queued {}", format_duration_ms(waited)));
        }
        if record.result == LoopRunResult::Launched
            && let Some(wf) = wf
        {
            parts.push(short_run_id(&wf.id));
            if wf.live && !wf.step.is_empty() {
                parts.push(wf.step.clone());
            }
            if !wf.detail.is_empty() {
                parts.push(wf.detail.clone());
            }
        } else {
            let detail = check_failure_line(record)
                .or_else(|| {
                    record
                        .error
                        .as_deref()
                        .map(first_line)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                })
                .or_else(|| {
                    wf.filter(|w| !w.detail.is_empty() && w.state == "failed")
                        .map(|w| w.detail.clone())
                })
                .or_else(|| {
                    record
                        .last_message
                        .as_deref()
                        .map(first_line)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                })
                .or_else(|| {
                    record
                        .target
                        .as_deref()
                        .map(first_line)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                });
            if let Some(detail) = detail {
                parts.push(rimz::packs::one_line(&detail));
            } else if let Some(wf) = wf {
                parts.push(short_run_id(&wf.id));
            }
        }
    }
    parts.extend(row.fire_notes());
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn history_workflow_note(wf: &list::WorkflowRunRow, view: &ShowView) -> String {
    let mut parts = Vec::new();
    if (view.entry.each_worktree || wf.checkout != view.entry.resolved_root())
        && let Some(checkout) = wf.checkout.file_name().map(|name| name.to_string_lossy())
    {
        parts.push(checkout.into_owned());
    }
    parts.push(short_run_id(&wf.id));
    if wf.live && !wf.step.is_empty() {
        parts.push(wf.step.clone());
    }
    if !wf.detail.is_empty() {
        parts.push(wf.detail.clone());
    }
    parts.join(" · ")
}

struct HistoryRow<'a> {
    at: Timestamp,
    live: bool,
    mode: Option<LoopRunMode>,
    status: ui::Cell,
    took: Option<String>,
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    note: Option<String>,
    warn_note: bool,
    workflow_command: Option<&'a str>,
}

fn write_history(
    out: &mut impl Write,
    view: &ShowView,
    limit: usize,
    now: Timestamp,
) -> std::io::Result<()> {
    let attribution = refused_fire_attribution(&view.records);
    let collapsed = collapsed_run_rows(&view.records, &attribution, true);
    let wf_by_id: BTreeMap<&str, &list::WorkflowRunRow> = view
        .workflow_runs
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    let mut seen_wf = std::collections::BTreeSet::<&str>::new();
    let mut entries = Vec::<HistoryRow<'_>>::new();

    for row in &collapsed {
        let wf = row
            .latest
            .run_id
            .as_deref()
            .and_then(|id| wf_by_id.get(id).copied());
        if let Some(wf) = wf {
            seen_wf.insert(wf.id.as_str());
        }
        let running_wf = wf.is_some_and(|w| w.live)
            || (row.latest.result == LoopRunResult::Launched && row.latest.run_id.is_some());
        let duration = (row.kind != RunRowKind::Trailing && !running_wf)
            .then(|| {
                row.took()
                    .or_else(|| wf.and_then(|w| w.duration_ms).map(format_duration_ms))
            })
            .flatten();
        let took_has_duration = duration.is_some();
        let took = duration.or_else(|| row.span_note());
        let note = history_fire_note(row, wf, view, took_has_duration, now);
        entries.push(HistoryRow {
            at: row.latest.at,
            live: wf.is_some_and(|w| w.live),
            mode: row.key.mode,
            status: history_status_cell(row.latest, row.count, wf),
            took,
            cost_usd: row.cost_usd,
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            note,
            warn_note: matches!(
                row.latest.result,
                LoopRunResult::ThrottleSkipped | LoopRunResult::LaunchRefused
            ),
            workflow_command: wf.and_then(|w| w.command.as_deref()),
        });
    }

    let quiet_run_id = view
        .quiet
        .as_ref()
        .and_then(|quiet| quiet.last.run_id.as_deref());
    let is_shell = schedule::TaskShape::compile(&view.name, &view.entry)
        .action()
        .is_ok_and(|action| action.kind() == TaskActionKind::Shell);
    for wf in &view.workflow_runs {
        if wf.child || seen_wf.contains(wf.id.as_str()) {
            continue;
        }
        if !wf.has_record
            && (quiet_run_id == Some(wf.id.as_str())
                || (is_shell && wf.state == "done" && view.quiet.is_some()))
        {
            continue;
        }
        entries.push(HistoryRow {
            at: wf.finished_at().unwrap_or(wf.since),
            live: wf.live,
            mode: None,
            status: workflow_state_cell(wf.state),
            took: wf.duration_ms.map(format_duration_ms),
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            note: Some(history_workflow_note(wf, view)),
            warn_note: false,
            workflow_command: wf.command.as_deref(),
        });
    }

    if entries.is_empty() && view.quiet.is_none() {
        writeln!(out)?;
        return write_empty_history(
            out,
            &view.name,
            Some(&view.entry),
            matches!(view.status, Status::Ok | Status::Waiting),
        );
    }

    entries.sort_by(|a, b| b.live.cmp(&a.live).then_with(|| b.at.cmp(&a.at)));
    let total = entries.len();
    entries.truncate(limit);

    let heading = if entries.len() < total {
        format!(
            "HISTORY (newest first · {} of {} rows)",
            entries.len(),
            total
        )
    } else {
        "HISTORY (newest first)".to_owned()
    };
    writeln!(out)?;
    writeln!(out, "{}", ui::paint(ui::palette::header(), &heading))?;

    if let Some(quiet) = &view.quiet {
        let acting = run_log::acting_run(&view.records);
        let streak = quiet.streak_beside(acting.as_ref());
        let quiet_line = match acting {
            Some(acting)
                if acting.polarity == run_log::RunPolarity::Failure
                    && acting.record.at < quiet.last.at
                    && streak > 0 =>
            {
                format!(
                    "quiet successes: {streak} since the failure {}, newest {}",
                    ui::rel_age(acting.record.at, now),
                    ui::rel_age(quiet.last.at, now)
                )
            }
            _ => format!(
                "quiet successes: {}, newest {}",
                quiet.count,
                ui::rel_age(quiet.last.at, now)
            ),
        };
        write_indented_line(out, &quiet_line, view.width, Some(ui::palette::muted()))?;
    }

    if entries.is_empty() {
        return Ok(());
    }

    let mut modes = entries.iter().filter_map(|row| row.mode);
    let first_mode = modes.next();
    let show_mode = modes.any(|mode| Some(mode) != first_mode);
    let show_cost = entries.iter().any(|row| row.cost_usd.is_some());
    let show_tokens = entries
        .iter()
        .any(|row| row.input_tokens.is_some() || row.output_tokens.is_some());
    let show_note = entries.iter().any(|row| row.note.is_some());

    let mut headers = vec!["WHEN"];
    if show_mode {
        headers.push("MODE");
    }
    headers.extend(["STATUS", "TOOK"]);
    let cost_column = headers.len();
    if show_cost {
        headers.push("COST");
    }
    if show_tokens {
        headers.push("TOKENS");
    }
    if show_note {
        headers.push("NOTE");
    }
    let mut table = ui::Table::new(headers).without_headers().indent(2);
    if show_cost {
        table = table.right(&[cost_column]);
    }
    if let Some(width) = view.width {
        table = table.max_width(width);
    }
    let newest_workflow_command = entries.iter().find_map(|row| row.workflow_command);
    for row in entries {
        let mut cells = vec![ui::cell(ui::rel_age(row.at, now))];
        if show_mode {
            cells.push(ui::cell(row.mode.map_or("-", LoopRunMode::label)).dash());
        }
        cells.push(row.status);
        cells.push(ui::cell(row.took.as_deref().unwrap_or("-")).dash());
        if show_cost {
            cells.push(ui::cell(row.cost_usd.map(run_cost).as_deref().unwrap_or("-")).dash());
        }
        if show_tokens {
            cells.push(
                ui::cell(
                    token_segments(row.input_tokens, row.output_tokens)
                        .unwrap_or_else(|| "-".to_owned()),
                )
                .dash(),
            );
        }
        if show_note {
            let mut note = ui::cell(row.note.as_deref().unwrap_or("-")).dash();
            if row.warn_note {
                note = note.fg(ui::palette::warn());
            }
            cells.push(note);
        }
        table.row(cells);
    }
    table.render(out)?;
    if let Some(command) = newest_workflow_command {
        write_indented_line(out, &format!("→ {command}"), None, None)?;
    }
    Ok(())
}

fn write_footer_path_line(
    out: &mut impl Write,
    prefix: &str,
    path: &str,
    suffix: &str,
    width: Option<usize>,
) -> std::io::Result<()> {
    let line = match width {
        Some(width) if 2 + prefix.width() + path.width() + suffix.width() > width => {
            let fixed = 2 + prefix.width() + suffix.width();
            if width > fixed + 4 {
                format!(
                    "{prefix}{}{suffix}",
                    ui::truncate_left_width(path, width - fixed)
                )
            } else {
                ui::clip_to_width(&format!("{prefix}{path}{suffix}"), width.saturating_sub(2))
            }
        }
        _ => format!("{prefix}{path}{suffix}"),
    };
    writeln!(out, "  {}", ui::paint(ui::palette::muted(), &line))
}

fn write_show_footer(
    out: &mut impl Write,
    view: &ShowView,
    printed_logs_link: bool,
) -> std::io::Result<()> {
    writeln!(out)?;
    let entry = &view.entry;
    let root = entry.resolved_root();
    let src = display_path(&source_path(view.source, entry));
    let mut suffix_parts = Vec::new();
    if let Some(timeout) = entry.timeout.as_deref() {
        let label = if entry.watch.is_some() || entry.wait_meta.is_some() {
            "check-in"
        } else {
            "timeout"
        };
        suffix_parts.push(format!("{label} {timeout}"));
    }
    if view.timing.arm_state() == ArmState::Live
        && view.strike_count > 0
        && let Some(max) = strikes::threshold(entry)
    {
        suffix_parts.push(format!("strikes {}/{max}", view.strike_count));
    }
    let suffix = if suffix_parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", suffix_parts.join(" · "))
    };
    let booker_seg = view.booker.as_deref().map(|b| format!("booked by {b}"));
    if let Some(booker) = &booker_seg {
        let combined = format!("from {src}{suffix} · {booker}");
        if view.width.is_none_or(|w| 2 + combined.width() <= w) {
            write_indented_line(out, &combined, view.width, Some(ui::palette::muted()))?;
        } else {
            write_footer_path_line(out, "from ", &src, &suffix, view.width)?;
            write_indented_line(out, booker, view.width, Some(ui::palette::muted()))?;
        }
    } else {
        write_footer_path_line(out, "from ", &src, &suffix, view.width)?;
    }

    let room_state = if view.room_is_open {
        "room open"
    } else if view.timer_active {
        "room closed · loop timer on"
    } else {
        "room closed · loop timer off"
    };
    write_footer_path_line(
        out,
        "in ",
        &display_path(&root),
        &format!(" · {room_state}"),
        view.width,
    )?;

    if let Some(dir) = entry.dir.as_deref().filter(|dir| *dir != root.as_path()) {
        write_footer_path_line(out, "dir ", &display_path(dir), "", view.width)?;
    }
    if let Some(label) = entry.label.as_deref() {
        write_indented_line(
            out,
            &format!("label: {label}"),
            view.width,
            Some(ui::palette::muted()),
        )?;
    }
    if let Some(spend) = spend_label(&view.records, &view.now_zoned) {
        write_indented_line(
            out,
            &format!("spend: {spend}"),
            view.width,
            Some(ui::palette::muted()),
        )?;
    }
    if !printed_logs_link && (!view.records.is_empty() || view.quiet.is_some()) {
        let prefix = crate::cli::workflow_view::resolve::rimz_prefix(view.other_root.as_deref());
        let name = quote_shell_arg(&view.name);
        write_indented_line(
            out,
            &format!("full output: {prefix} loop logs {name}"),
            None,
            Some(ui::palette::muted()),
        )?;
    }
    Ok(())
}

fn render_show(out: &mut impl Write, view: &ShowView, runs: usize) -> Result<()> {
    let now = view.now_zoned.timestamp();
    let printed_logs_link = write_show_header(out, view, now)?;
    let expr = worktree_expr(view);
    let rows = if view.entry.each_worktree {
        worktree_rows(view, expr)
    } else {
        Vec::new()
    };
    write_attention(out, view, &rows)?;
    if !view.entry.each_worktree && !matches!(view.status, Status::Waiting) {
        for (checkout, wait) in &view.capacity {
            let line = format!(
                "{} · {} · {}",
                display_path(checkout),
                wait.text(now),
                wait.reason()
            );
            write_indented_line(out, &line, view.width, None)?;
        }
    }
    if let Some(backlog) = &view.backlog
        && !backlog.triggers.is_empty()
    {
        let mut text = if view.entry.overlap == Some(rimz::config::OverlapPolicy::Queue) {
            format!(
                "{} queued (limit {}) · each runs in turn when the active run ends",
                fires(backlog.triggers.len()),
                view.entry.overlap_limit.unwrap_or(10)
            )
        } else {
            let absorbed = backlog
                .triggers
                .front()
                .map_or(0, |trigger| trigger.absorbed);
            let count = usize::try_from(absorbed)
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            format!(
                "{} waiting · one run follows when the active run ends",
                fires(count)
            )
        };
        if let Some(mark) = &backlog.stopping
            && mark.cause == schedule::backlog::StopCause::Replace
        {
            text.push_str(&format!(" · stopping pid {}", mark.pid));
        }
        write_indented_line(out, &text, view.width, Some(ui::palette::muted()))?;
    }
    if let Some(heard) = &view.heard
        && heard.count > 0
    {
        let family = heard.latest.family();
        let plural = if heard.count == 1 { "" } else { "s" };
        let since = if heard.since.is_some() { " since" } else { "" };
        let text = format!(
            "heard {} other {family}.* signal{plural}{since}, latest {} {}",
            heard.count,
            heard.latest,
            ui::rel_age(heard.latest_at, now)
        );
        write_indented_line(out, &text, view.width, Some(ui::palette::muted()))?;
    }
    if view.entry.each_worktree {
        write_worktrees(out, view, expr, rows)?;
    } else {
        write!(out, "{}", view.condition)?;
    }
    write_history(out, view, runs, now)?;
    if !view.entry.each_worktree {
        write_subscriptions(out, &view.subscriptions, view.width)?;
    }
    write_launches(out, &view.launches, view.width)?;
    write_show_footer(out, view, printed_logs_link)?;
    Ok(())
}

enum ShowTarget {
    Task(Box<LoadedTask>),
    Rowless(Box<RowlessShow>),
    Owner(Vec<(PathBuf, Vec<SubscriptionView>)>),
}

struct RowlessShow {
    root: PathBuf,
    /// The consumed task's id, while its retired record is kept.
    id: Option<TaskId>,
    history: run_log::TaskHistory,
    in_flight: Option<InFlightRun>,
}

fn show_room(
    name: &str,
    roots: Vec<&Path>,
    caller: Option<&Path>,
    json: bool,
) -> Result<Option<PathBuf>> {
    if let Some(root) = roots.iter().find(|root| Some(**root) == caller) {
        return Ok(Some(root.to_path_buf()));
    }
    match roots.as_slice() {
        [] => Ok(None),
        [root] => Ok(Some(root.to_path_buf())),
        _ => {
            let mut commands = Vec::new();
            for root in roots {
                commands.push(shlex::try_join([
                    "rimz",
                    "--root",
                    root.to_string_lossy().as_ref(),
                    "loop",
                    "show",
                    name,
                ])?);
            }
            if json {
                bail!("ambiguous loop task {name}:\n{}", commands.join("\n"));
            }
            writeln!(ui::out(), "{}", commands.join("\n"))?;
            Err(ui::AlreadyReported.into())
        }
    }
}

fn owns_subscription(entry: &TaskEntry, name: &str) -> bool {
    entry.loop_task.as_deref() == Some(name)
        || entry.team.as_ref().is_some_and(|team| {
            let team = team.to_string();
            team == name || team.split_once('#').is_some_and(|(team, _)| team == name)
        })
}

fn resolve_show(args: &mut ShowArgs, caller: Option<&Path>) -> Result<ShowTarget> {
    let machine = TaskCatalog::load(None)?;
    let mut catalogs = Vec::new();
    let mut machine_fallback = None;
    for root in list::room_roots(caller)? {
        match TaskCatalog::load_room(&root) {
            Ok(catalog) => catalogs.push((root, catalog)),
            Err(error) if Some(root.as_path()) == caller => return Err(error),
            Err(error) => {
                tracing::warn!("cannot load loop tasks in {}: {error:#}", root.display());
                if let Some(task) = machine.visible().get(&args.name)
                    && task.entry().resolved_root() == root
                {
                    machine_fallback = Some((root, task.clone()));
                }
            }
        }
    }
    let mut exact: Vec<_> = catalogs
        .iter()
        .filter(|(_, catalog)| catalog.visible().contains_key(&args.name))
        .map(|(root, _)| root.as_path())
        .collect();
    if let Some((root, _)) = &machine_fallback {
        exact.push(root.as_path());
    }
    if let Some(root) = show_room(&args.name, exact, caller, args.json)? {
        let task = catalogs
            .iter()
            .find(|(candidate, _)| *candidate == root)
            .and_then(|(_, catalog)| catalog.visible().get(&args.name))
            .or_else(|| {
                machine_fallback
                    .as_ref()
                    .filter(|(candidate, _)| *candidate == root)
                    .map(|(_, task)| task)
            })
            .cloned();
        if let Some(task) = task {
            return Ok(ShowTarget::Task(Box::new(task)));
        }
    }
    if let Some(warning) = MachineConfig::load_lenient()
        .notices
        .skipped_loop_tasks
        .get(&args.name)
    {
        bail!("{warning}");
    }
    let mut rowless = catalogs
        .iter()
        .map(|(root, _)| {
            let id = task_id(&args.name, None, Some(root));
            RowlessShow {
                root: root.clone(),
                history: run_log::task_history(
                    &rimz::disk::paths::logs_dir(),
                    id.as_ref(),
                    Some(root),
                    None,
                ),
                id,
                in_flight: displayed_in_flight(&args.name, in_flight_run(&args.name, root)),
            }
        })
        .collect::<Vec<_>>();
    let roots = rowless
        .iter()
        .filter(|view| {
            view.in_flight.is_some()
                || view.history.is_retired_one_off()
                || view.id.as_ref().is_some_and(|id| {
                    alive_launches(id, &view.root).is_ok_and(|(alive, _)| !alive.is_empty())
                })
        })
        .map(|view| view.root.as_path())
        .collect::<Vec<_>>();
    if !roots.is_empty() {
        if args.json {
            return Err(missing_show_task(&args.name, &rowless, caller)?);
        }
        if let Some(root) = show_room(&args.name, roots, caller, args.json)?
            && let Some(index) = rowless.iter().position(|view| view.root == root)
        {
            return Ok(ShowTarget::Rowless(Box::new(rowless.swap_remove(index))));
        }
    }
    let mut matches = Vec::new();
    let mut wakes = 0;
    for (_, catalog) in &catalogs {
        for (name, task) in catalog.visible() {
            let entry = task.entry();
            if list::worktree_name(entry, &entry.run_dir()).as_deref() != Some(args.name.as_str()) {
                continue;
            }
            if task.kind() == schedule::TaskKind::WakeUp {
                wakes += 1;
            } else {
                matches.push((name, task));
            }
        }
    }
    if let [(name, task)] = matches.as_slice() {
        if !args.json {
            writeln!(ui::out(), "worktree {} → {name}", args.name)?;
        }
        args.name = (*name).clone();
        return Ok(ShowTarget::Task(Box::new((*task).clone())));
    }
    if !matches.is_empty() {
        let mut lines = Vec::new();
        for (name, task) in matches {
            let trigger = task
                .trigger()
                .as_ref()
                .map(|trigger| trigger.describe())
                .unwrap_or_else(|error| format!("invalid: {error}"));
            let root = task.entry().resolved_root();
            let command = if Some(root.as_path()) == caller {
                shlex::try_join(["rimz", "loop", "show", name])?
            } else {
                shlex::try_join([
                    "rimz",
                    "--root",
                    root.to_string_lossy().as_ref(),
                    "loop",
                    "show",
                    name,
                ])?
            };
            lines.push(format!("{name} · {trigger} · {command}"));
        }
        if wakes > 0 {
            lines.push(format!("+ {wakes} wake-ups"));
        }
        if args.json {
            bail!("ambiguous worktree {}:\n{}", args.name, lines.join("\n"));
        }
        writeln!(ui::out(), "{}", lines.join("\n"))?;
        return Err(ui::AlreadyReported.into());
    }
    let now = Timestamp::now().to_zoned_datetime(MachineConfig::load_lenient().time_zone());
    let mut owners = Vec::new();
    for (root, catalog) in &catalogs {
        if catalog
            .visible()
            .values()
            .any(|task| owns_subscription(task.entry(), &args.name))
        {
            owners.push((
                root.clone(),
                load_subscriptions(root, &now, |entry| owns_subscription(entry, &args.name))?,
            ));
        }
    }
    if !owners.is_empty() {
        return Ok(ShowTarget::Owner(owners));
    }
    Err(missing_show_task(&args.name, &rowless, caller)?)
}

fn missing_show_task(
    name: &str,
    rowless: &[RowlessShow],
    caller: Option<&Path>,
) -> Result<anyhow::Error> {
    let mut message = format!("no loop task named `{name}`; see `rimz loop list`");
    let here = rowless
        .iter()
        .find(|view| Some(view.root.as_path()) == caller && !view.history.fires.is_empty());
    let now = Timestamp::now();
    for view in rowless {
        if here.is_some_and(|here| here.root != view.root) {
            continue;
        }
        let Some(latest) = view.history.fires.iter().map(|record| record.at).max() else {
            continue;
        };
        let command = if Some(view.root.as_path()) == caller {
            shlex::try_join(["rimz", "loop", "logs", name])?
        } else {
            shlex::try_join([
                "rimz",
                "--root",
                view.root.to_string_lossy().as_ref(),
                "loop",
                "logs",
                name,
            ])?
        };
        let count = view.history.fires.len();
        let noun = if count == 1 { "run" } else { "runs" };
        message.push_str(&format!(
            "\n{} retained {noun}, last {}: `{command}`",
            rimz::theme::fmt::group_thousands(count as u64),
            ui::rel_age(latest, now)
        ));
    }
    Ok(anyhow::anyhow!(message))
}

fn write_show_room(root: &Path, caller: Option<&Path>) -> Result<()> {
    if Some(root) != caller {
        writeln!(
            ui::out(),
            "room {} · other commands need {}",
            display_path(root),
            shlex::try_join(["--root", root.to_string_lossy().as_ref()])?
        )?;
    }
    Ok(())
}

pub(super) fn show(mut args: ShowArgs, globals: &GlobalFlags) -> Result<()> {
    let caller = WorkspaceResolver::resolve_participant(".", globals.root.clone())
        .ok()
        .map(|workspace| workspace.project_root);
    let task = match resolve_show(&mut args, caller.as_deref())? {
        ShowTarget::Task(task) => task,
        ShowTarget::Rowless(view) => {
            write_show_room(&view.root, caller.as_deref())?;
            if let Some(in_flight) = &view.in_flight {
                return show_in_flight(&args, &view.root, in_flight);
            }
            let (paths, records) = workflow_records(&view.root)?;
            let acting_at = view.history.acting().map(|acting| acting.record.at);
            let running = attention::run_in_progress(None, &records, view.id.as_ref(), acting_at)
                .and_then(|run| in_progress_text(&run, Timestamp::now()));
            let runs = workflow_log_runs(&paths, &view.root, &view.history.fires, globals);
            let launches = launch_views(view.id.as_ref(), &view.root, Timestamp::now())
                .unwrap_or_else(|error| {
                    let _ = writeln!(
                        ui::err(),
                        "{} cannot read what `{}`'s fires launched, so none is listed: {error:#}",
                        ui::paint(ui::palette::warn().bold(), "warning:"),
                        args.name
                    );
                    Vec::new()
                });
            let state = match &running {
                Some(running) => ui::paint(ui::palette::cool(), running),
                None if offers_stop(&launches) => "launched".to_owned(),
                None => runs
                    .iter()
                    .filter(|run| run.live)
                    .max_by_key(|run| run.since)
                    .map_or("finished", |run| run.state)
                    .to_owned(),
            };
            let mut out = ui::out();
            writeln!(
                out,
                "{} — one-shot fired · {state}",
                ui::paint(ui::palette::header(), &args.name)
            )?;
            if running.is_some() || offers_stop(&launches) {
                writeln!(out, "  stop with `rimz loop stop {}`", args.name)?;
            }
            write_launches(&mut out, &launches, None)?;
            writeln!(out)?;
            let attribution = refused_fire_attribution(&view.history.fires);
            write_log_records(
                &mut out,
                None,
                &view.history.fires,
                &attribution,
                None,
                Some(&runs),
                None,
                args.runs,
                false,
            )?;
            return Ok(());
        }
        ShowTarget::Owner(owners) => {
            if args.json {
                bail!("subscription owners are text-only; use rimz loop list --json");
            }
            for (root, subscriptions) in owners {
                write_show_room(&root, caller.as_deref())?;
                write_subscriptions(&mut ui::out(), &subscriptions, None)?;
            }
            return Ok(());
        }
    };
    let entry = task.entry();
    let root = entry.resolved_root();
    if task.source() == TaskSource::Project {
        for notice in rimz::config::project_key_notices(&root) {
            if notice.task_name() == Some(args.name.as_str()) {
                writeln!(
                    ui::err(),
                    "{} {notice}",
                    ui::paint(ui::palette::warn().bold(), "warning:")
                )?;
            }
        }
    }
    if !args.json {
        write_show_room(&root, caller.as_deref())?;
    }
    let runtime = runtime_for_root(&root);
    let config = MachineConfig::load_lenient();
    let now = Timestamp::now();
    let key = task.key(&args.name);
    let task_records = task_record::load()?;
    let bound = task_records.named(&key);
    let id = bound.map(|(id, _)| id);
    let now_zoned = now.to_zoned_datetime(config.time_zone());
    let room_is_open = room_open(&root);
    let timer_active = !args.json && !room_is_open && timer::active();
    let state_paths = StatePaths::for_project_root(&root).ok();
    let room_stats = run_log::room_stats(&rimz::disk::paths::logs_dir(), &now_zoned, Some(&root));
    let reader = attention::RoomReader::new(
        &root,
        state_paths.as_ref(),
        runtime.as_ref(),
        &task_records,
        room_is_open,
        &now_zoned,
    )
    .with_timer_active(timer_active)
    .with_rotated_floor(room_stats.rotated_floor);
    let in_flight = displayed_in_flight(&args.name, in_flight_run(&args.name, &root));
    let reading = reader.evaluate(
        &args.name,
        &task,
        attention::TaskInput {
            stats: room_stats.tasks.get(&args.name),
            lock: in_flight,
        },
    );
    let history = run_log::task_history(
        &rimz::disk::paths::logs_dir(),
        id,
        Some(&root),
        entry.wait_meta.as_ref().map(|meta| meta.armed_at),
    );
    let backlog = if entry.overlap.unwrap_or_default().retains_triggers() {
        let mut backlog = schedule::backlog::load(&StatePaths::for_project_root(&root)?)?;
        Some(
            id.and_then(|id| backlog.tasks.remove(id.as_str()))
                .or_else(|| backlog.tasks.remove(&args.name))
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let worktrees = if entry.each_worktree {
        runtime
            .as_ref()
            .context("runtime paths unavailable")
            .and_then(|runtime| {
                let ci_source = room_is_open.then(|| rimz::harness::when::CiSource::read(runtime));
                schedule::fanout::inspect(
                    &args.name,
                    &task,
                    runtime,
                    &task_records,
                    ci_source.as_ref(),
                    now,
                )
            })
    } else {
        Ok(Vec::new())
    };
    let (worktrees, worktrees_error) = match worktrees {
        Ok(rows) => (rows, None),
        Err(error) => (Vec::new(), Some(format!("{error:#}"))),
    };
    let mut condition = Vec::new();
    if !args.json && !entry.each_worktree {
        condition::write_show(
            &mut condition,
            &args.name,
            entry,
            &reading.timing,
            now_zoned.time_zone(),
        )?;
    }
    let subscriptions = if !args.json || entry.each_worktree {
        load_subscriptions(&root, &now_zoned, |entry| {
            entry.loop_task.as_deref() == Some(&args.name)
        })
    } else {
        Ok(Vec::new())
    };
    let (subscriptions, subscriptions_error) = match subscriptions {
        Ok(rows) => (rows, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let reads_rows = entry.wait.is_some() || !entry.booked_by.is_empty();
    let workspace = if (!args.json || entry.each_worktree) && reads_rows {
        WorkspaceResolver::resolve(&root, Some(root.clone())).ok()
    } else {
        None
    };
    let store = workspace
        .as_ref()
        .and_then(|workspace| super::super::open_existing_store(workspace).ok().flatten());
    let you = store
        .as_ref()
        .and_then(|store| {
            let caller = super::super::send::resolve_caller(store).ok().flatten()?;
            let projection = store.runtime_projection(rimz::RuntimeScope::Audit).ok()?;
            let agent = rimz::harness::ancestry::resolve_launch_caller(&projection.agents, &caller)
                .ok()
                .filter(|agent| agent.ended_at.is_none())
                .cloned()?;
            Some((agent, projection.agents))
        })
        .zip(entry.wait.as_ref())
        .is_some_and(|((agent, agents), target)| {
            let rows = agents.iter().collect::<Vec<_>>();
            rimz::harness::schedule::pending::wait_of(&rows, target, &agent)
        });
    let booker = entry
        .booked_by
        .first()
        .filter(|_| !args.json)
        .map(|link| booker_label(store.as_ref(), link));
    let runs_workflows = runs_workflows(&task);
    let (workflow_runs, capacity) = if runs_workflows {
        let paths = StatePaths::for_project_root(&root)?;
        let records = task_runs(&paths, bound)?;
        let capacity = list::capacity_waits(&records, id)
            .map(|(checkout, wait)| (checkout.to_path_buf(), wait))
            .collect();
        let agents = step_agents_for(&paths, &records);
        let mut rows = list::WorkflowRunRow::for_show(
            &records,
            bound,
            &agents.step_agents(),
            now_zoned.timestamp(),
        );
        name_workflow_runs(&mut rows, &root, globals);
        (rows, capacity)
    } else {
        (Vec::new(), BTreeMap::new())
    };
    let blocker_states = history
        .fires
        .iter()
        .filter_map(|fire| fire.blocking_run.as_ref())
        .filter_map(|run_id| {
            reader
                .workflows()
                .iter()
                .find(|rec| &rec.id == run_id)
                .map(|rec| (run_id.clone(), rec.state()))
        })
        .collect::<BTreeMap<_, _>>();
    let shell_root = WorkspaceResolver::resolve_participant(".", None)
        .ok()
        .map(|workspace| workspace.project_root);
    let other_root = (shell_root.as_deref() != Some(root.as_path())).then(|| root.clone());
    let launches = launch_views(id, &root, now).unwrap_or_else(|error| {
        let _ = writeln!(
            ui::err(),
            "{} cannot read what `{}`'s fires launched, so none is listed: {error:#}",
            ui::paint(ui::palette::warn().bold(), "warning:"),
            args.name
        );
        Vec::new()
    });
    let view = ShowView {
        capacity,
        strike_count: reading.strikes,
        room_is_open,
        name: args.name,
        kind: task.kind(),
        entry: entry.clone(),
        source: task.source(),
        held: task.held().cloned(),
        timing: reading.timing,
        status: reading.status,
        theme: config.theme.clone(),
        timer_active,
        other_root,
        width: list_width_for_stdout(),
        blocker_states,
        now_zoned,
        records: history.fires,
        heard: history.heard,
        quiet: history.quiet,
        launch: reading.launch,
        in_progress: reading.in_progress,
        backlog,
        condition: String::from_utf8(condition)?,
        subscriptions,
        you,
        booker,
        worktrees,
        worktrees_error,
        workflow_runs,
        launches,
        all: args.all,
    };
    if args.json {
        let running = view.in_progress.as_ref().and_then(|run| match run {
            InProgress::Locked(in_flight) => Some(serde_json::json!({
                "pid": in_flight.holder.map(|info| info.pid),
                "started_at": in_flight.holder.map(|info| info.started_at),
                "run_id": in_flight.run.as_ref().map(|run| &run.run_id),
            })),
            InProgress::Run {
                since,
                executing: true,
            } => Some(serde_json::json!({ "pid": null, "started_at": since, "run_id": null })),
            InProgress::Run { .. } => None,
        });
        let backlog = view.backlog.as_ref().map(|backlog| {
            serde_json::json!({
                "policy": view.entry.overlap.unwrap_or_default(),
                "limit": (view.entry.overlap == Some(rimz::config::OverlapPolicy::Queue))
                    .then(|| view.entry.overlap_limit.unwrap_or(10)),
                "triggers": backlog.triggers,
                "stopping": backlog.stopping,
            })
        });
        #[derive(serde::Serialize)]
        struct ShowJson<'a> {
            #[serde(flatten)]
            facts: serde_json::Value,
            source: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            held: Option<list::HeldTaskView>,
            worktrees: Vec<WorktreeJson<'a>>,
            capacity_wait: Option<list::CapacityWaitView>,
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            booked_by: &'a [rimz::agents::LaunchedBy],
            launches: &'a [LaunchView],
        }
        let json = ShowJson {
            facts: serde_json::json!({ "task": view.name, "kind": view.kind, "entry": view.entry, "runs": view.records, "quiet": view.quiet, "heard": view.heard, "running": running, "workflow_runs": view.workflow_runs, "backlog": backlog }),
            source: view.source.label(),
            held: view.held.as_ref().map(list::HeldTaskView::from),
            worktrees: worktrees_json(&view),
            capacity_wait: (!view.entry.each_worktree)
                .then(|| {
                    view.capacity
                        .values()
                        .min_by_key(|wait| wait.since)
                        .cloned()
                })
                .flatten(),
            booked_by: &view.entry.booked_by,
            launches: &view.launches,
        };
        writeln!(ui::out(), "{}", serde_json::to_string_pretty(&json)?)?;
    } else {
        render_show(&mut ui::out(), &view, args.runs)?;
    }
    subscriptions_error.map_or(Ok(()), Err)
}

fn load_subscriptions(
    root: &Path,
    now: &jiff::ZonedDateTime,
    owns: impl Fn(&TaskEntry) -> bool,
) -> Result<Vec<SubscriptionView>> {
    let catalog = TaskCatalog::load_room(root)?;
    let subscriptions = catalog
        .visible()
        .iter()
        .filter(|(_, task)| owns(task.entry()))
        .collect::<Vec<_>>();
    if subscriptions.is_empty() {
        return Ok(Vec::new());
    }
    let stats = run_log::stats(&rimz::disk::paths::logs_dir(), now, Some(root));
    Ok(subscriptions
        .into_iter()
        .map(|(name, task)| {
            let entry = task.entry();
            let history = stats.get(name);
            SubscriptionView {
                name: name.clone(),
                checkout: entry.run_dir(),
                target: entry.wait.clone(),
                signal: entry.signal.clone(),
                last: list::TaskRow::subscription_last(task, history, now),
                last_style: history
                    .and_then(|stats| stats.acting.as_ref())
                    .map_or_else(ui::palette::muted, |acting| {
                        run_status(&acting.record).style
                    }),
            }
        })
        .collect())
}

fn write_subscriptions(
    out: &mut impl Write,
    subscriptions: &[SubscriptionView],
    width: Option<usize>,
) -> Result<()> {
    if subscriptions.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nSUBSCRIPTIONS")?;
    let mut table = ui::Table::new(["NAME", "CHECKOUT", "TARGET", "SIGNAL", "LAST"]).indent(2);
    if let Some(width) = width {
        table = table.max_width(width);
    }
    for subscription in subscriptions {
        let target = subscription.target.as_ref().map_or_else(
            || ui::cell("-").dash(),
            |target| ui::cell(&target.handle).fg(ui::palette::identity(target.kind.as_str())),
        );
        table.row([
            ui::cell(&subscription.name),
            ui::cell(display_path(&subscription.checkout)),
            target,
            ui::cell(subscription.signal.as_deref().unwrap_or("-")).dash(),
            ui::cell(&subscription.last).fg(subscription.last_style),
        ]);
    }
    table.render(out)?;
    Ok(())
}

fn is_overlap(record: &LoopRunRecord) -> bool {
    record.result == LoopRunResult::Overlapped
}

fn is_at_lock_fire(record: &LoopRunRecord) -> bool {
    matches!(
        record.result,
        LoopRunResult::Overlapped | LoopRunResult::Deferred
    )
}

fn fires(count: usize) -> String {
    if count == 1 {
        "1 fire".to_owned()
    } else {
        format!("{count} fires")
    }
}

/// A fire a gate refused before anything ran: no run answers it, and it is no run itself.
fn is_refused_fire(record: &LoopRunRecord) -> bool {
    matches!(
        record.result,
        LoopRunResult::Overlapped
            | LoopRunResult::Deferred
            | LoopRunResult::WorkflowSkipped
            | LoopRunResult::BudgetSkipped
            | LoopRunResult::AccountSkipped
            | LoopRunResult::ThrottleSkipped
            | LoopRunResult::CapacityHeld
            | LoopRunResult::SurplusSkipped
            | LoopRunResult::LaunchRefused
    )
}

/// Where a refused at-lock fire is counted: on a row, nowhere because later evidence answers it
/// (`Spent`), or as a fire nothing has answered (`Trailing`).
#[derive(Clone, Copy)]
enum FireAttribution {
    Trailing,
    Recorded(usize),
    Spent,
}

/// Exact tenure joins span the window. A fire without a holder joins the row of the run its
/// `blocking_run` names; with no such row it is spent once a later run of its checkout exists.
/// A fire with neither falls back to its checkout's next run. Unmatched holders use
/// checkout-local evidence within legacy record boundaries, so a later tenure cannot reach back
/// past an unstamped run, and a holder that evidence proves gone leaves its fires spent.
/// At-lock records with matched fires take their own row, not another record's fire count.
/// Records are in append order; a run appends its terminal record before releasing its lock,
/// so a fire refused in that gap follows its holder's record.
fn refused_fire_attribution(records: &[LoopRunRecord]) -> Vec<FireAttribution> {
    let mut recorded_by_lock = BTreeMap::new();
    let mut row_by_run = BTreeMap::new();
    let mut newest_by_checkout = BTreeMap::new();
    let mut newest_at_record = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let checkout = record.checkout.as_deref();
        if let Some(info) = record.run_lock {
            recorded_by_lock.insert((info.pid, info.started_at), index);
        }
        if let Some(run) = record
            .run_id
            .as_deref()
            .filter(|_| !is_refused_fire(record))
        {
            row_by_run.insert(run, index);
        }
        if let Some(info) = record
            .run_lock
            .or(record.holder.filter(|_| is_at_lock_fire(record)))
        {
            let newest = newest_by_checkout
                .entry(checkout)
                .or_insert(info.started_at);
            *newest = (*newest).max(info.started_at);
        }
        newest_at_record.push(newest_by_checkout.get(&checkout).copied());
        if record.run_lock.is_none() && !is_refused_fire(record) {
            // A legacy record can account for the preceding tenure, bounding the next gap.
            newest_by_checkout.remove(&checkout);
        }
    }

    let mut attribution = vec![FireAttribution::Trailing; records.len()];
    let mut next_run_by_checkout = BTreeMap::new();
    let mut next_legacy_by_checkout = BTreeMap::new();
    for (index, record) in records.iter().enumerate().rev() {
        let checkout = record.checkout.as_deref();
        if !is_refused_fire(record) {
            next_run_by_checkout.insert(checkout, index);
            if record.run_lock.is_none() {
                next_legacy_by_checkout.insert(checkout, index);
            }
        }
        if !is_at_lock_fire(record) {
            continue;
        }
        let Some(holder) = record.holder else {
            let next_run = next_run_by_checkout.get(&checkout).copied();
            attribution[index] = match &record.blocking_run {
                Some(run) => match row_by_run.get(run.as_str()) {
                    Some(&run_index) => FireAttribution::Recorded(run_index),
                    None if next_run.is_some() => FireAttribution::Spent,
                    None => FireAttribution::Trailing,
                },
                None => next_run.map_or(FireAttribution::Trailing, FireAttribution::Recorded),
            };
            continue;
        };
        let key = (holder.pid, holder.started_at);
        if let Some(&run_index) = recorded_by_lock.get(&key) {
            attribution[index] = FireAttribution::Recorded(run_index);
            continue;
        }
        let fallback = next_legacy_by_checkout.get(&checkout).copied();
        let newest = match fallback {
            Some(run_index) => newest_at_record[run_index],
            None => newest_by_checkout.get(&checkout).copied(),
        };
        if newest.is_some_and(|started_at| started_at > holder.started_at) {
            attribution[index] = FireAttribution::Spent;
        } else if let Some(run_index) = fallback {
            attribution[index] = FireAttribution::Recorded(run_index);
        }
    }
    let recorded_rows = attribution
        .iter()
        .filter_map(|destination| match *destination {
            FireAttribution::Recorded(index) if is_at_lock_fire(&records[index]) => Some(index),
            _ => None,
        })
        .collect::<Vec<_>>();
    for index in recorded_rows {
        attribution[index] = FireAttribution::Trailing;
    }
    attribution
}

const QUIET_FIRE_NOTE: &str = "command exited 0 · no row of its own kept";

/// `show` for a fired one-shot whose run consumed its row: the run is all there is.
fn show_in_flight(args: &ShowArgs, root: &Path, in_flight: &InFlightRun) -> Result<()> {
    let mut out = ui::out();
    writeln!(
        out,
        "{} — one-shot fired · {}",
        ui::paint(ui::palette::header(), &args.name),
        ui::paint(
            ui::palette::cool(),
            &running_text_full(in_flight, Timestamp::now())
        )
    )?;
    if let Some(run) = &in_flight.run {
        let agent = match &run.agent_name {
            Some(name) => format!("{} {name}", run.kind.as_str()),
            None => run.kind.as_str().to_owned(),
        };
        let mut kv = ui::KeyVals::new().indent(2);
        kv.push("agent", ui::cell(agent));
        kv.render(&mut out)?;
    }
    writeln!(out, "  stop with `rimz loop stop {}`", args.name)?;
    let id = task_id(&args.name, None, Some(root));
    let records = run_log::task_history(
        &rimz::disk::paths::logs_dir(),
        id.as_ref(),
        Some(root),
        None,
    )
    .fires;
    if !records.is_empty() && args.runs > 0 {
        writeln!(out)?;
        let attribution = refused_fire_attribution(&records);
        write_log_records(
            &mut out,
            None,
            &records,
            &attribution,
            None,
            None,
            None,
            args.runs,
            false,
        )?;
    }
    Ok(())
}

pub(super) fn logs(args: LogsArgs, globals: &GlobalFlags) -> Result<()> {
    let task = load_task(&args.name, globals)?;
    let entry = task.as_ref().map(|task| task.entry());
    let root = entry
        .map(TaskEntry::resolved_root)
        .or_else(|| project_root_for_globals(globals));
    let id = task_id(&args.name, task.as_ref(), root.as_deref());
    let history = run_log::task_history(
        &rimz::disk::paths::logs_dir(),
        id.as_ref(),
        root.as_deref(),
        entry
            .and_then(|entry| entry.wait_meta.as_ref())
            .map(|meta| meta.armed_at),
    );
    let lookup = match entry {
        Some(entry) => in_flight_run(&args.name, &entry.resolved_root()),
        None => in_flight_without_row(&args.name, globals)
            .map(|found| found.map(|(_, in_flight)| in_flight)),
    };
    let in_flight = displayed_in_flight(&args.name, lookup);
    if entry.is_none() && history.records.is_empty() && in_flight.is_none() {
        anyhow::bail!("no loop task named `{}`; see `rimz loop list`", args.name);
    }
    // Every row reads the room's runs, as `loop list` does; only a workflow row, or a task
    // with no row, joins them to its history.
    let joins_runs = task.as_ref().is_none_or(runs_workflows);
    let records = match root.as_deref() {
        Some(root) if joins_runs => Some(workflow_records(root)?),
        Some(root) => workflow_records(root).ok(),
        None => None,
    };
    let acting_at = history.acting().map(|acting| acting.record.at);
    let running = attention::run_in_progress(
        in_flight,
        records.as_ref().map_or(&[][..], |(_, records)| records),
        id.as_ref(),
        acting_at,
    )
    .filter(|_| !args.failed)
    .and_then(|run| in_progress_text(&run, Timestamp::now()));
    let workflow_runs = records
        .zip(root.as_deref())
        .filter(|_| joins_runs)
        .map(|((paths, _), root)| workflow_log_runs(&paths, root, &history.fires, globals));
    let mut out = ui::out();
    let attribution = refused_fire_attribution(&history.fires);
    let shown = write_log_records(
        &mut out,
        entry,
        &history.fires,
        &attribution,
        args.heard.then_some(history.records.as_slice()),
        workflow_runs.as_deref(),
        history.quiet.as_ref(),
        args.runs,
        args.failed,
    )?;
    if shown == 0 && running.is_none() {
        if args.failed {
            writeln!(out, "no failed runs recorded")?;
        } else if entry.is_none() && !history.records.is_empty() {
            writeln!(
                out,
                "no fires recorded, only heard signals; see `rimz loop logs {} --heard`",
                args.name
            )?;
        } else {
            write_empty_history(&mut out, &args.name, entry, true)?;
        }
        return Ok(());
    }
    if let Some(running) = &running {
        if shown > 0 {
            writeln!(out)?;
        }
        writeln!(out, "{}", ui::paint(ui::palette::cool(), running))?;
    }
    Ok(())
}

/// Whether a task's fires start workflow runs: a shell row's command run, or a workflow
/// row's run of its workflow.
fn runs_workflows(task: &LoadedTask) -> bool {
    task.action().is_ok_and(|action| {
        matches!(
            action.kind(),
            TaskActionKind::Shell | TaskActionKind::Workflow
        )
    })
}

fn launched_run_failed(record: &LoopRunRecord, runs: &[list::WorkflowRunRow]) -> bool {
    record.result == LoopRunResult::Launched
        && runs
            .iter()
            .any(|run| record.run_id.as_deref() == Some(run.id.as_str()) && run.state == "failed")
}

/// Names each row as `rimz workflow show` selects it: by its id, with `--root` outside the
/// caller's room.
fn name_workflow_runs(rows: &mut [list::WorkflowRunRow], root: &Path, globals: &GlobalFlags) {
    if rows.is_empty() {
        return;
    }
    let mut context = globals.clone();
    context.root = None;
    let home = crate::cli::workflow_view::resolve::caller(&context);
    for row in rows {
        if !row.has_record {
            continue;
        }
        let command = crate::cli::workflow_view::resolve::show_command(
            row.id.as_str(),
            (home.as_ref().map(|home| home.project_root.as_path()) != Some(root)).then_some(root),
        );
        row.named(command);
    }
}

/// The room's runs a fire of the task started, or that its record marks.
fn task_runs(
    paths: &StatePaths,
    task: Option<(&TaskId, &task_record::TaskRecord)>,
) -> Result<Vec<rimz::store::workflow_run::Record>> {
    let remembered = task
        .into_iter()
        .flat_map(|(_, record)| record.marks.values())
        .filter_map(|mark| mark.run.clone())
        .collect::<std::collections::BTreeSet<_>>();
    Ok(rimz::store::workflow_run::list(paths)?
        .into_iter()
        .filter(|record| {
            task.is_some_and(|(id, _)| attention::started_by(record, id))
                || remembered.contains(&record.id)
        })
        .collect())
}

/// The workflow runs a task's history names, found by the run ids its fires recorded, whichever
/// task started them; a run whose home is gone keeps its history row without this enrichment.
fn workflow_log_runs(
    paths: &StatePaths,
    root: &Path,
    fires: &[LoopRunRecord],
    globals: &GlobalFlags,
) -> Vec<list::WorkflowRunRow> {
    let blockers = fires
        .iter()
        .filter_map(|fire| fire.blocking_run.as_ref())
        .map(rimz::ids::WorkflowRunId::as_str);
    let named = fires
        .iter()
        .filter_map(|fire| fire.run_id.as_deref())
        .chain(blockers)
        .collect::<std::collections::BTreeSet<_>>();
    let records = rimz::store::workflow_run::list(paths)
        .unwrap_or_default()
        .into_iter()
        .filter(|record| named.contains(record.id.as_str()))
        .collect::<Vec<_>>();
    let agents = step_agents_for(paths, &records);
    let step_agents = agents.step_agents();
    let now = Timestamp::now();
    let mut rows = records
        .iter()
        .map(|record| list::WorkflowRunRow::of_record(record, &step_agents, now))
        .collect::<Vec<_>>();
    name_workflow_runs(&mut rows, root, globals);
    rows
}

fn step_agents_for(
    paths: &StatePaths,
    records: &[rimz::store::workflow_run::Record],
) -> attention::RoomStepAgents {
    if records.iter().any(|record| record.ended.is_none()) {
        attention::RoomStepAgents::read(paths)
    } else {
        attention::RoomStepAgents::default()
    }
}

/// The workflow runs of the room at `root`, listed once for every reader of the command.
fn workflow_records(root: &Path) -> Result<(StatePaths, Vec<rimz::store::workflow_run::Record>)> {
    let paths = StatePaths::for_project_root(root)?;
    let records = rimz::store::workflow_run::list(&paths)?;
    Ok((paths, records))
}

/// History blocks oldest first, limited from the newest after folding and filtering.
#[expect(
    clippy::too_many_arguments,
    reason = "the history, its two optional joins (heard signals, workflow runs), and the screen's flags"
)]
fn write_log_records(
    out: &mut impl Write,
    entry: Option<&TaskEntry>,
    records: &[LoopRunRecord],
    attribution: &[FireAttribution],
    heard: Option<&[LoopRunRecord]>,
    workflow_runs: Option<&[list::WorkflowRunRow]>,
    quiet: Option<&run_log::QuietFires>,
    limit: usize,
    failed: bool,
) -> Result<usize> {
    let quiet = quiet.filter(|_| !failed && limit > 0);
    let mut rows = collapsed_run_rows(records, attribution, false);
    if let Some(history) = heard {
        let mut folded = rows.into_iter().peekable();
        let mut fire_index = 0;
        rows = history
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                if record.result == LoopRunResult::SignalSkipped {
                    return Some(CollapsedRunRow::new(record, index, 0, 0));
                }
                let row = folded.next_if(|row| row.last_index == fire_index);
                fire_index += 1;
                row
            })
            .collect();
    }
    let shown = rows
        .iter()
        .filter(|row| {
            !failed
                || record_is_failure(row.latest)
                || launched_run_failed(row.latest, workflow_runs.unwrap_or_default())
        })
        .collect::<Vec<_>>();
    // The quiet block takes part in the newest-`limit` choice at its last fire's time.
    let newer = quiet.map_or(0, |quiet| {
        shown
            .iter()
            .rev()
            .take_while(|row| row.latest.at > quiet.last.at)
            .count()
    });
    let quiet = quiet.filter(|_| newer < limit);
    let visible = shown
        .into_iter()
        .rev()
        .take(limit - usize::from(quiet.is_some()))
        .collect::<Vec<_>>();
    let now = Timestamp::now();
    let prose = ui::prose::Prose::for_stdout();
    let mut quiet_pending = quiet;
    for (idx, row) in visible.iter().rev().enumerate() {
        if let Some(quiet) = quiet_pending.take_if(|quiet| row.latest.at > quiet.last.at) {
            if idx > 0 {
                writeln!(out)?;
            }
            write_quiet_block(out, entry, quiet, now, prose)?;
        }
        if idx > 0 || quiet_pending.is_none() && quiet.is_some() {
            writeln!(out)?;
        }
        let record = row.latest;
        let status = run_status(record);
        let mut label = format!("{} {}", status.glyph, status.label);
        if row.count > 1 {
            label.push_str(&format!(" ×{}", row.count));
        }
        write!(
            out,
            "{} · {}",
            ui::paint(status.style, &label),
            ui::rel_age(record.at, now)
        )?;
        if let Some(span) = row.span_note() {
            write!(out, " · {span}")?;
        }
        write!(out, " · {}", fire_cause(record))?;
        if let Some(exit) = run_report::detail_exit_segment(record) {
            write!(out, " · {exit}")?;
        }
        if let Some(late) = late_note(record) {
            write!(out, " · {late}")?;
        }
        for note in row.fire_notes() {
            write!(out, " · {note}")?;
        }
        writeln!(out)?;
        let detail = match record.holder {
            Some(holder) if row.count > 1 => run_report::Forensics::Folded {
                holder,
                count: row.count,
            },
            _ => run_report::Forensics::Full,
        };
        run_report::write_record_forensics(out, entry, record, workflow_runs, prose, detail)?;
    }
    if let Some(quiet) = quiet_pending {
        if !visible.is_empty() {
            writeln!(out)?;
        }
        write_quiet_block(out, entry, quiet, now, prose)?;
    }
    Ok(visible.len() + usize::from(quiet.is_some()))
}

fn fire_cause(record: &LoopRunRecord) -> String {
    if record.mode == Some(LoopRunMode::Manual) {
        "manual".to_owned()
    } else if let Some(signal) = &record.signal {
        format!("signal {}", signal.name)
    } else {
        "scheduled".to_owned()
    }
}

/// The one block a task's quiet fires take: their count and streak, and the stored output of the
/// last one.
fn write_quiet_block(
    out: &mut impl Write,
    entry: Option<&TaskEntry>,
    quiet: &run_log::QuietFires,
    now: Timestamp,
    prose: ui::prose::Prose,
) -> std::io::Result<()> {
    let mut last = quiet.last.clone();
    last.run_id = None;
    let status = run_status(&last);
    write!(
        out,
        "{} · {} · {} · {}",
        ui::paint(status.style, &format!("{} {}", status.glyph, status.label)),
        ui::rel_age(last.at, now),
        quiet.summary(),
        fire_cause(&last)
    )?;
    if let Some(exit) = run_report::detail_exit_segment(&last) {
        write!(out, " · {exit}")?;
    }
    writeln!(out)?;
    run_report::write_record_forensics(
        out,
        entry,
        &last,
        None,
        prose,
        run_report::Forensics::Full,
    )?;
    writeln!(
        out,
        "  {}",
        ui::paint(ui::palette::muted(), QUIET_FIRE_NOTE)
    )
}

/// The in-flight lookup as `show` and `logs` use it: the active run is
/// enrichment there, so a failed lookup warns and costs only the running state.
fn displayed_in_flight<T>(name: &str, lookup: Result<Option<T>>) -> Option<T> {
    lookup.unwrap_or_else(|error| {
        warn_run_lock(name, &error);
        None
    })
}

fn warn_run_lock(name: &str, error: &anyhow::Error) {
    let _ = writeln!(
        ui::err(),
        "{} cannot read the loop run lock of `{name}`, so no active run is shown: {error:#}",
        ui::paint(ui::palette::warn().bold(), "warning:")
    );
}

/// The one wording of a held run lock, as `list` and `watch` print it. The
/// elapsed time needs the holder, which a held lock may lack.
pub(super) fn running_text(since: Option<Timestamp>, now: Timestamp) -> String {
    match since {
        Some(since) => {
            let elapsed = now.duration_since(since).as_secs().max(0) as u64;
            format!("▸ running {}", ui::age_label(elapsed))
        }
        None => "▸ running".to_owned(),
    }
}

/// List/watch NEXT: count self-clearing starts beside a running checkout. `since` is
/// when the running run started: the holder's, or a lock-free run's.
pub(super) fn in_flight_text(since: Option<Timestamp>, count: usize, now: Timestamp) -> String {
    let running = running_text(since, now);
    if count > 0 {
        format!("{running} · ○ {count} held")
    } else {
        running
    }
}

/// The running state with the holder's pid and the run's id, for `show` and `logs`.
fn running_text_full(in_flight: &InFlightRun, now: Timestamp) -> String {
    let pid = in_flight
        .holder
        .map(|info| format!(" · pid {}", info.pid))
        .unwrap_or_default();
    let run = in_flight
        .run
        .as_ref()
        .map(|run| format!(" · run {}", run.run_id))
        .unwrap_or_default();
    let state = running_text(in_flight.holder.map(|info| info.started_at), now);
    format!("{state}{pid}{run}")
}

/// The running state of a run in progress, for `show` and `logs`: the held lock's wording, or
/// an executing lock-free run's age from its creation; `None` for a run that only waits.
fn in_progress_text(in_progress: &InProgress<InFlightRun>, now: Timestamp) -> Option<String> {
    match in_progress {
        InProgress::Locked(in_flight) => Some(running_text_full(in_flight, now)),
        InProgress::Run {
            since,
            executing: true,
        } => Some(running_text(Some(*since), now)),
        InProgress::Run { .. } => None,
    }
}

fn booker_label(store: Option<&rimz::Store>, link: &rimz::agents::LaunchedBy) -> String {
    store
        .and_then(|store| store.runtime_projection(rimz::RuntimeScope::Audit).ok())
        .and_then(|rows| {
            let peers = rows
                .agents
                .iter()
                .filter(|agent| agent.ended_at.is_none())
                .collect::<Vec<_>>();
            rimz::address::launch_row(&rows.agents, &link.kind, &link.agent_id)
                .map(|agent| rimz::address::named_handle(agent, &peers, true))
        })
        .unwrap_or_else(|| link.agent_id.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RunExit {
    Process(ProcessExit),
    WatchRunning,
    WatchMet,
    WatchNotMet,
    WatchExited(Option<i32>),
    WatchTimedOut,
    WatchLost,
}

impl RunExit {
    fn of(record: &LoopRunRecord) -> Option<Self> {
        use rimz::harness::signal::WatchVerdict;
        if let Some(watch) = &record.watch {
            return Some(match watch {
                WatchVerdict::Running { .. } => Self::WatchRunning,
                WatchVerdict::Met { .. } => Self::WatchMet,
                WatchVerdict::NotMet { .. } => Self::WatchNotMet,
                WatchVerdict::Exited { code, .. } => Self::WatchExited(*code),
                WatchVerdict::TimedOut { .. } => Self::WatchTimedOut,
                WatchVerdict::Lost { .. } => Self::WatchLost,
            });
        }
        ProcessExit::of(record).map(Self::Process)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckSkipOutcome {
    JudgePassed,
    JudgeDeclined,
    CheckPassed,
    CheckFailed,
    CheckTimedOut,
}

impl CheckSkipOutcome {
    fn of(record: &LoopRunRecord) -> Self {
        match record.stages().last() {
            Some(RunStage::Judge(judge)) if judge.verdict == Some(true) => Self::JudgePassed,
            Some(RunStage::Judge(_)) => Self::JudgeDeclined,
            Some(RunStage::Check(check)) if check.timed_out => Self::CheckTimedOut,
            _ if record.last_verdict() == Some(true) => Self::CheckPassed,
            _ => Self::CheckFailed,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::JudgePassed => "judge passed",
            Self::JudgeDeclined => "judge declined",
            Self::CheckPassed => "check passed",
            Self::CheckFailed => "check failed",
            Self::CheckTimedOut => "check timed out",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RunRowKey<'a> {
    mode: Option<LoopRunMode>,
    result: LoopRunResult,
    outcome: Option<CheckSkipOutcome>,
    exit: Option<RunExit>,
    checkout: Option<&'a Path>,
    run_id: Option<&'a str>,
    target: Option<&'a str>,
    skipped: bool,
    waited: bool,
    late_ms: Option<u64>,
}

impl<'a> RunRowKey<'a> {
    fn new(record: &'a LoopRunRecord, skipped: usize, waited: usize) -> Self {
        Self {
            mode: record.mode,
            result: record.result,
            outcome: (record.result == LoopRunResult::CheckSkipped && record.watch.is_none())
                .then(|| CheckSkipOutcome::of(record)),
            exit: RunExit::of(record),
            checkout: record.checkout.as_deref(),
            run_id: record.run_id.as_deref(),
            target: record.target.as_deref(),
            skipped: skipped > 0,
            waited: waited > 0,
            late_ms: record.late_ms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunRowKind {
    Recorded,
    Trailing,
}

#[derive(Clone, Debug, PartialEq)]
struct CollapsedRunRow<'a> {
    key: RunRowKey<'a>,
    latest: &'a LoopRunRecord,
    last_index: usize,
    kind: RunRowKind,
    count: usize,
    oldest: Timestamp,
    duration: Option<(u64, u64)>,
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    /// Overlapped fires attributed to the runs in this row.
    skipped: usize,
    waited: usize,
}

impl<'a> CollapsedRunRow<'a> {
    fn new(record: &'a LoopRunRecord, last_index: usize, skipped: usize, waited: usize) -> Self {
        Self {
            key: RunRowKey::new(record, skipped, waited),
            latest: record,
            last_index,
            kind: RunRowKind::Recorded,
            count: 1,
            oldest: record.at,
            duration: record
                .watch
                .as_ref()
                .map(|watch| watch.elapsed_ms())
                .or(record.duration_ms)
                .map(|duration| (duration, duration)),
            cost_usd: valid_cost(record),
            input_tokens: record.input_tokens,
            output_tokens: record.output_tokens,
            skipped,
            waited,
        }
    }

    fn merge(&mut self, previous: Self) {
        self.count += previous.count;
        self.skipped += previous.skipped;
        self.waited += previous.waited;
        self.last_index = self.last_index.max(previous.last_index);
        self.oldest = self.oldest.min(previous.oldest);
        if previous.latest.at > self.latest.at {
            self.latest = previous.latest;
        }
        self.duration = match (self.duration, previous.duration) {
            (Some((min, max)), Some((older_min, older_max))) => {
                Some((min.min(older_min), max.max(older_max)))
            }
            (duration, None) | (None, duration) => duration,
        };
        self.cost_usd = self
            .cost_usd
            .into_iter()
            .chain(previous.cost_usd)
            .reduce(|a, b| a + b);
        self.input_tokens = self
            .input_tokens
            .into_iter()
            .chain(previous.input_tokens)
            .reduce(u64::saturating_add);
        self.output_tokens = self
            .output_tokens
            .into_iter()
            .chain(previous.output_tokens)
            .reduce(u64::saturating_add);
        self.key.skipped = self.skipped > 0;
        self.key.waited = self.waited > 0;
    }

    fn took(&self) -> Option<String> {
        let (min, max) = self.duration?;
        Some(ui::range_label(
            format_duration_ms(min),
            format_duration_ms(max),
        ))
    }

    fn span_note(&self) -> Option<String> {
        (self.count > 1)
            .then(|| ui::folded_span(self.oldest, self.latest.at))
            .flatten()
    }

    fn fire_notes(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if self.waited > 0 {
            parts.push(format!("{} waited on it", fires(self.waited)));
        }
        if self.skipped > 0 {
            parts.push(format!(
                "{} skipped, run already active",
                fires(self.skipped)
            ));
        }
        parts
    }
}

fn collapsed_run_rows<'a>(
    records: &'a [LoopRunRecord],
    attribution: &[FireAttribution],
    for_show: bool,
) -> Vec<CollapsedRunRow<'a>> {
    let mut folded = vec![(0, 0); records.len()];
    for (record, destination) in records.iter().zip(attribution) {
        let FireAttribution::Recorded(index) = *destination else {
            continue;
        };
        let (skipped, waited) = &mut folded[index];
        if is_overlap(record) {
            *skipped += 1;
        } else {
            *waited += 1;
        }
    }
    let mut rows = Vec::<Option<CollapsedRunRow<'_>>>::new();
    let mut by_checkout = BTreeMap::<&Path, usize>::new();
    for (index, record) in records.iter().enumerate() {
        if record.result != LoopRunResult::TakeoverBlocked
            && let Some(checkout) = record.checkout.as_deref()
        {
            by_checkout.remove(checkout);
        }
        let (skipped, waited) = folded[index];
        let mut row = CollapsedRunRow::new(record, index, skipped, waited);
        if is_at_lock_fire(record) {
            if skipped > 0 || waited > 0 {
                rows.push(Some(row));
                continue;
            }
            if matches!(attribution[index], FireAttribution::Recorded(_)) {
                continue;
            }
            row.kind = RunRowKind::Trailing;
        }
        if record.result == LoopRunResult::TakeoverBlocked
            && let Some(checkout) = record.checkout.as_deref()
        {
            let previous = by_checkout
                .insert(checkout, rows.len())
                .and_then(|index| rows[index].take());
            if let Some(previous) = previous {
                row.merge(previous);
            }
        } else if (for_show || is_refused_fire(record))
            && let Some(previous) = rows.last_mut().and_then(Option::as_mut).filter(|previous| {
                previous.key == row.key
                    && previous.kind == row.kind
                    && (row.kind != RunRowKind::Trailing
                        || (previous.latest.holder == record.holder
                            && (!for_show || previous.latest.blocking_run == record.blocking_run)))
            })
        {
            let older = std::mem::replace(previous, row);
            previous.merge(older);
            continue;
        }
        rows.push(Some(row));
    }
    rows.into_iter().flatten().collect()
}

pub(super) struct RunStatusDisplay {
    pub(super) glyph: &'static str,
    pub(super) label: String,
    pub(super) style: anstyle::Style,
}

pub(super) fn run_status(record: &LoopRunRecord) -> RunStatusDisplay {
    let label = match (&record.watch, record.result) {
        (
            Some(verdict),
            LoopRunResult::Failed
            | LoopRunResult::VerifyFailed
            | LoopRunResult::TimedOut
            | LoopRunResult::BudgetExceeded
            | LoopRunResult::Errored
            | LoopRunResult::StartFailed
            | LoopRunResult::Replaced,
        ) => {
            format!("{} ({})", record.result.label(), verdict.label())
        }
        (Some(_), LoopRunResult::CheckSkipped) => record.result.label().to_owned(),
        (_, result) => match result {
            LoopRunResult::Failed => {
                let mut label = record.result.label().to_owned();
                if let Some(exit) = record.exit_detail() {
                    label.push_str(" (");
                    label.push_str(&exit);
                    label.push(')');
                }
                label
            }
            LoopRunResult::CheckSkipped => check_skipped_label(record).to_owned(),
            LoopRunResult::SignalSkipped => "heard".to_owned(),
            result => result.label().to_owned(),
        },
    };
    let mark = match record.result {
        LoopRunResult::CheckSkipped => {
            let (glyph, style) = check_skip_display(record);
            ResultMark { glyph, style }
        }
        result => loop_result_mark(result),
    };
    RunStatusDisplay {
        glyph: mark.glyph,
        label,
        style: mark.style,
    }
}

pub(super) fn check_skip_display(record: &LoopRunRecord) -> (&'static str, anstyle::Style) {
    match record.stages().last() {
        Some(RunStage::Check(check)) if check.timed_out => ("○", ui::palette::warn()),
        _ if record.last_verdict() == Some(true) => ("✓", ui::palette::good()),
        _ => ("○", ui::palette::muted()),
    }
}

fn check_skipped_label(record: &LoopRunRecord) -> &'static str {
    CheckSkipOutcome::of(record).label()
}

#[derive(Clone, Copy)]
pub(super) struct ResultMark {
    pub(super) glyph: &'static str,
    pub(super) style: anstyle::Style,
}

pub(super) fn loop_result_mark(result: LoopRunResult) -> ResultMark {
    let (glyph, style) = match result {
        LoopRunResult::Completed
        | LoopRunResult::Delivered
        | LoopRunResult::Joined
        | LoopRunResult::Launched => ("✓", ui::palette::good()),
        LoopRunResult::Failed
        | LoopRunResult::VerifyFailed
        | LoopRunResult::TimedOut
        | LoopRunResult::BudgetExceeded
        | LoopRunResult::Errored
        | LoopRunResult::StartFailed
        | LoopRunResult::Replaced => ("✗", ui::palette::alarm()),
        LoopRunResult::Expired
        | LoopRunResult::Canceled
        | LoopRunResult::TargetGone
        | LoopRunResult::Overlapped
        | LoopRunResult::TakeoverBlocked
        | LoopRunResult::BudgetSkipped
        | LoopRunResult::AccountSkipped
        | LoopRunResult::ThrottleSkipped
        | LoopRunResult::CapacityHeld
        | LoopRunResult::LaunchRefused => ("○", ui::palette::warn()),
        LoopRunResult::CheckSkipped
        | LoopRunResult::Deferred
        | LoopRunResult::SignalSkipped
        | LoopRunResult::WorkflowSkipped
        | LoopRunResult::SurplusSkipped => ("○", ui::palette::muted()),
    };
    ResultMark { glyph, style }
}

pub(super) fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 10_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else if ms < 60_000 {
        format!("{}s", ms / 1_000)
    } else {
        format!("{}m", ms / 60_000)
    }
}

fn run_duration_label(record: &LoopRunRecord) -> Option<String> {
    record
        .duration_ms
        .filter(|_| record.watch.is_none())
        .map(format_duration_ms)
}

fn valid_cost(record: &LoopRunRecord) -> Option<f64> {
    record
        .cost_usd
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

pub(super) fn run_cost(cost: f64) -> String {
    if cost > 0.0 && cost < 0.005 {
        "<$0.01".to_owned()
    } else {
        format!("${cost:.2}")
    }
}

pub(super) fn record_exit(record: &LoopRunRecord) -> Option<String> {
    record.exit_label()
}

/// `fired 2d 3h late` for a one-shot no clock saw at its instant.
pub(super) fn late_note(record: &LoopRunRecord) -> Option<String> {
    let late = record.late_ms?;
    let minutes = late / 60_000;
    let label = match (minutes / 1_440, minutes / 60 % 24, minutes % 60) {
        (0, 0, _) => format_duration_ms(late),
        (0, hours, 0) => format!("{hours}h"),
        (0, hours, minutes) => format!("{hours}h {minutes}m"),
        (days, 0, _) => format!("{days}d"),
        (days, hours, _) => format!("{days}d {hours}h"),
    };
    Some(format!("fired {label} late"))
}

fn check_failure_line(record: &LoopRunRecord) -> Option<String> {
    if record.last_verdict() == Some(true) {
        return None;
    }
    let stage = record.stages().last()?;
    let output = match &stage {
        RunStage::Check(check) => check.output.as_str(),
        RunStage::Judge(judge) => judge.reason.as_deref().or(judge.error.as_deref())?,
    };
    output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(str::to_owned)
}

pub(super) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

pub(super) fn record_is_failure(record: &LoopRunRecord) -> bool {
    record.polarity() == Some(run_log::RunPolarity::Failure)
}

pub(super) fn spend_segments(
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
) -> Option<String> {
    let mut segments = cost_usd.map(run_cost).into_iter().collect::<Vec<_>>();
    if let Some(tokens) = token_segments(input_tokens, output_tokens) {
        segments.push(tokens);
    }
    (!segments.is_empty()).then(|| segments.join(" · "))
}

fn token_segments(input_tokens: Option<u64>, output_tokens: Option<u64>) -> Option<String> {
    let mut tokens = Vec::new();
    if let Some(input) = input_tokens {
        tokens.push(format!("↘ {}", ui::compact_count(input)));
    }
    if let Some(output) = output_tokens {
        tokens.push(format!("↗ {}", ui::compact_count(output)));
    }
    (!tokens.is_empty()).then(|| tokens.join(" "))
}

#[cfg(test)]
mod tests;
