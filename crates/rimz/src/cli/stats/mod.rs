//! `rimz stats` — account-global spend, local-day activity, and model,
//! provider, solo-profile, team, and subagent-profile breakdowns, readable in or out
//! of a room or project.
//! The held dashboard adds per-range model spend charts and a forecast.
//! Internals: `docs/internals/stats.md`.
//!
//! Account-global: it reads the producer's published provider aggregate when
//! available. A standalone first launch takes the same shared spending election
//! as the sidebar producer, publishes the same provider-spending rollups, and
//! then subsequent runs return from a cache aggregated for the same day in its
//! published history zone.
//!
//! Windows cover 1, 7, 30, and 364 local calendar days, including today. The heatmap
//! summary follows its drawn grid, with the full-history streak. `--window` scopes breakdowns
//! in every mode, defaulting to today. It sets the held dashboard's initial tab.
//! `--refresh` recomputes on a background thread, retries an unavailable first
//! frame after five seconds, then repaints in place every minute and re-centres
//! promptly after a terminal resize.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use clap::Args;
use jiff::Timestamp;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde::Serialize;
use unicode_width::UnicodeWidthChar;

use super::GlobalFlags;
use crate::cli::render;
use crate::cli::spinner::Spinner;
use rimz::RuntimePaths;
use rimz::agents::spending::{
    DaySpend, EffortWindow, ModelTally, ProviderSpendingCache, RoleTally, SpendProgress,
    SpendTally, SpendWindow, Spending, read_provider_spending_cache,
    refresh_global_spending_direct, unix_secs_now, utc_date,
};
use rimz::config::{GlyphRole, MachineConfig, ThemeConfig};
use rimz::disk::paths::logs_dir;
use rimz::tui::{MouseCapture, Screen, TerminalModeGuard};

const DAY_SECS: i64 = 86_400;
/// The density ramp: `·` marks no usage; the four shades climb through active days.
const RAMP: [char; 5] = ['·', '░', '▒', '▓', '█'];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
/// Widest heatmap span — about a year, GitHub's contribution window.
const MAX_WEEKS: usize = 52;
const MIN_WEEKS: usize = 4;
/// Left weekday-label column width (`"  Wed "`).
const GUTTER: usize = 6;
const SPINNER_MIN_AGE: Duration = Duration::from_millis(150);
const PROGRESS_BAR_WIDTH: usize = 20;
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const EMPTY_REFRESH_RETRY: Duration = Duration::from_secs(5);
const REFRESH_POLL_TICK: Duration = Duration::from_millis(100);
/// Floor shared by one-shot and held views so float subtraction noise does not
/// surface a spurious no-owner remainder.
const NO_OWNER_MIN_USD: f64 = 0.01;

/// The wordmark, spaced for a monospace terminal (the README carries a variant
/// retuned for proportional HTML rendering).
const WORDMARK: &str = r#"██████╗ ██╗███╗   ███╗  ███████╗
██╔══██╗██║████╗ ████║  ╚══███╔╝
██████╔╝██║██╔████╔██║    ███╔╝
██╔══██╗██║██║╚██╔╝██║   ███╔╝
██║  ██║██║██║ ╚═╝ ██║  ███████╗
╚═╝  ╚═╝╚═╝╚═╝     ╚═╝  ╚══════╝"#;
const TAGLINE: &str = "The control room for your coding agents";

#[derive(Debug, Args)]
pub struct StatsArgs {
    /// Rebuild saved UTC spend days from the transcripts currently on disk.
    #[arg(
        long,
        conflicts_with_all = [
            "json", "refresh", "assists", "agents", "teams", "subagents", "dollars", "window",
            "limit", "all"
        ]
    )]
    rebuild: bool,
    #[arg(long, hide = true, requires = "rebuild")]
    unattended: bool,
    /// Scale the heatmap by dollars spent instead of tokens used.
    #[arg(long)]
    pub dollars: bool,
    /// Emit the stats as JSON instead of the panel.
    #[arg(long)]
    pub json: bool,
    /// Window for model, provider, and profile breakdowns (the Spend row always shows all four).
    #[arg(long, value_enum, default_value = "today", conflicts_with = "assists")]
    window: Window,
    /// Print effective system assists, newest first.
    #[arg(long, conflicts_with_all = ["subagents", "refresh"])]
    pub assists: bool,
    /// Show every solo agent profile's spend and recorded effort in the selected window.
    #[arg(long, conflicts_with_all = ["subagents", "refresh", "assists"])]
    agents: bool,
    /// Show every team's spend and recorded effort in the selected window.
    #[arg(long, conflicts_with_all = ["agents", "subagents", "refresh", "assists"])]
    teams: bool,
    /// Show every subagent profile's spend and recorded effort in the selected window.
    #[arg(long, conflicts_with = "refresh")]
    pub subagents: bool,
    /// Timeline lines to show (events with --json); 0 shows all retained.
    #[arg(short = 'n', default_value_t = 50, requires = "assists")]
    pub limit: usize,
    /// Include held and undelivered attempts and steps that changed nothing.
    #[arg(long, requires = "assists")]
    pub all: bool,
    /// Open the held view, refreshing every 60s and re-centring on resize.
    #[arg(long, conflicts_with = "json")]
    pub refresh: bool,
    /// Keep the refreshing panel alive through Ctrl-C in the rimzd daemon view.
    /// Set only by the view.
    #[arg(long, hide = true, requires = "refresh")]
    pub hold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoleView {
    Agents,
    Teams,
    Subagents,
}

impl RoleView {
    fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Teams => "Teams",
            Self::Subagents => "Subagents",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Teams => "teams",
            Self::Subagents => "subagents",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Agents => "agent",
            Self::Teams => "team",
            Self::Subagents => "subagent",
        }
    }

    fn rows(self, stats: &Stats, active: Window) -> BTreeMap<String, RoleWindow> {
        let tallies = match self {
            Self::Agents => &stats.agents,
            Self::Subagents => &stats.subagents,
            Self::Teams => {
                return stats
                    .teams
                    .iter()
                    .map(|(team, roles)| {
                        let mut total = RoleWindow::default();
                        for tally in roles.values() {
                            total.merge(&active.select_role(tally));
                        }
                        (team.clone(), total)
                    })
                    .collect();
            }
        };
        tallies
            .iter()
            .map(|(profile, tally)| (profile.clone(), active.select_role(tally)))
            .collect()
    }
}

#[derive(Default)]
struct RoleWindow {
    spend: SpendWindow,
    effort: EffortWindow,
}

impl RoleWindow {
    fn merge(&mut self, other: &Self) {
        self.spend.merge(&other.spend);
        self.effort.merge(other.effort);
    }

    fn has_effort(&self) -> bool {
        self.effort != EffortWindow::default()
    }

    fn has_usage(&self) -> bool {
        self.spend.usd > 0.0 || self.spend.tokens > 0 || self.has_effort()
    }

    fn messages(&self) -> u64 {
        self.effort
            .from_user
            .saturating_add(self.effort.from_teammates)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Window {
    Today,
    Week,
    Month,
    Year,
}

impl Window {
    const TABS: [Self; 4] = [Self::Today, Self::Week, Self::Month, Self::Year];

    fn next(self) -> Self {
        let index = Self::TABS
            .iter()
            .position(|window| *window == self)
            .unwrap_or(0);
        Self::TABS[(index + 1) % Self::TABS.len()]
    }

    fn prev(self) -> Self {
        let index = Self::TABS
            .iter()
            .position(|window| *window == self)
            .unwrap_or(0);
        Self::TABS[(index + Self::TABS.len() - 1) % Self::TABS.len()]
    }

    fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Week => "7 days",
            Self::Month => "30 days",
            Self::Year => "52 weeks",
        }
    }

    fn scope(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Week => "last 7 days",
            Self::Month => "last 30 days",
            Self::Year => "last 52 weeks",
        }
    }

    fn select(self, tally: &SpendTally) -> SpendWindow {
        match self {
            Self::Today => tally.day.clone(),
            Self::Year => tally.year.clone(),
            Self::Week => tally.week.clone(),
            Self::Month => tally.month.clone(),
        }
    }

    fn span_days(self) -> u32 {
        match self {
            Self::Today => 1,
            Self::Week => 7,
            Self::Month => 30,
            Self::Year => 364,
        }
    }

    fn select_role(self, tally: &RoleTally) -> RoleWindow {
        RoleWindow {
            spend: self.select(&tally.tally),
            effort: match self {
                Self::Today => tally.effort.day,
                Self::Week => tally.effort.week,
                Self::Month => tally.effort.month,
                Self::Year => tally.effort.year,
            },
        }
    }
}

pub fn run(args: StatsArgs, _globals: &GlobalFlags) -> Result<()> {
    if args.rebuild {
        return rebuild::run(args.unattended);
    }
    if args.assists {
        let assists = AssistStats::from_records(
            "all retained",
            rimz::harness::assist_log::recent(&logs_dir(), None),
        );
        return render_full(&assists, args.limit, args.all, args.json);
    }
    if args.refresh {
        return run_refresh(args.dollars, args.hold, args.window);
    }
    let stats = load_stats(!args.json)?;
    let today_day = stats.today_day(unix_secs_now());
    let role = if args.agents {
        Some(RoleView::Agents)
    } else if args.teams {
        Some(RoleView::Teams)
    } else if args.subagents {
        Some(RoleView::Subagents)
    } else {
        None
    };
    if args.json {
        if let Some(role) = role {
            return json::emit_roles(&stats, args.window, role);
        }
        let assists =
            AssistStats::load(&logs_dir(), args.window, Timestamp::now(), &stats.timezone);
        return emit_json(&stats, &assists, today_day, args.dollars, args.window);
    }
    panel::render_spend(
        &mut render::out(),
        &stats,
        today_day,
        args.dollars,
        role,
        args.window,
        "\n",
    )
}

mod assists;
mod dashboard;
mod fmt;
mod hold;
mod json;
mod panel;
mod rebuild;

use assists::{AssistStats, render_full};
use hold::{load_cold_stats_with_spinner, run_refresh, should_animate_cold_stats};
use json::emit_json;
#[cfg(test)]
use {assists::*, fmt::*, hold::*, panel::*};
/// The deduplicated account-global history `rimz stats` renders: per-day buckets,
/// the model, provider, and profile breakdowns, and producer-priced local-day windows.
struct Stats {
    timezone: String,
    refreshed_at_ms: u64,
    agents: BTreeMap<String, RoleTally>,
    teams: BTreeMap<String, BTreeMap<String, RoleTally>>,
    subagents: BTreeMap<String, RoleTally>,
    ownerless_subagents: SpendTally,
    recorded_since_secs: Option<u64>,
    effort_since_secs: Option<u64>,
    by_day: BTreeMap<i64, DaySpend>,
    chart: rimz::agents::spending::ChartSpend,
    by_model: BTreeMap<String, ModelTally>,
    by_provider: BTreeMap<String, SpendTally>,
    total: SpendTally,
}

impl Stats {
    fn from_provider(cache: ProviderSpendingCache) -> Self {
        let ProviderSpendingCache {
            days,
            models,
            spending,
            timezone,
            refreshed_at_ms,
            roles,
            chart,
            ..
        } = cache;
        let Spending {
            total, by_provider, ..
        } = spending;
        let (by_model, chart) = fold_models_for_display(models, chart);
        Stats {
            timezone,
            refreshed_at_ms,
            agents: roles.agents,
            teams: roles.teams,
            subagents: roles.subagents,
            ownerless_subagents: roles.ownerless_subagents,
            recorded_since_secs: roles.recorded_since_secs,
            effort_since_secs: roles.effort_since_secs,
            by_day: days,
            chart,
            by_model,
            by_provider,
            total,
        }
    }

    fn today_day(&self, now_secs: u64) -> i64 {
        rimz::agents::spending::local_day_index(now_secs, Some(&self.timezone)).unwrap_or(0)
    }

    fn as_of(&self) -> jiff::ZonedDateTime {
        Timestamp::from_millisecond(self.refreshed_at_ms as i64)
            .unwrap_or(Timestamp::UNIX_EPOCH)
            .to_zoned_datetime(
                jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC),
            )
    }

    fn no_owner(&self, active: Window) -> f64 {
        let owned: f64 = self
            .agents
            .values()
            .chain(self.teams.values().flat_map(|roles| roles.values()))
            .map(|row| active.select(&row.tally).usd)
            .sum();
        (active.select(&self.total).usd - owned).max(0.0)
    }

    fn visible_no_owner(&self, active: Window) -> Option<f64> {
        let usd = self.no_owner(active);
        (usd >= NO_OWNER_MIN_USD).then_some(usd)
    }

    fn recorded_since(&self) -> Option<jiff::ZonedDateTime> {
        self.local_time(self.recorded_since_secs)
    }

    fn effort_since(&self) -> Option<jiff::ZonedDateTime> {
        self.local_time(self.effort_since_secs)
    }

    fn local_time(&self, secs: Option<u64>) -> Option<jiff::ZonedDateTime> {
        Some(
            Timestamp::from_second(i64::try_from(secs?).ok()?)
                .ok()?
                .to_zoned_datetime(
                    jiff::tz::TimeZone::get(&self.timezone).unwrap_or(jiff::tz::TimeZone::UTC),
                ),
        )
    }
}

fn model_display_key(id: &str) -> String {
    if id.is_empty() {
        String::new()
    } else {
        rimz::agents::model_display::display_model(id)
    }
}

fn compare_tally_spend(
    a_id: &str,
    a: &SpendTally,
    b_id: &str,
    b: &SpendTally,
) -> std::cmp::Ordering {
    a.year
        .usd
        .total_cmp(&b.year.usd)
        .then_with(|| a.month.usd.total_cmp(&b.month.usd))
        .then_with(|| a.week.usd.total_cmp(&b.week.usd))
        .then_with(|| a.day.usd.total_cmp(&b.day.usd))
        .then_with(|| a.headline.usd.total_cmp(&b.headline.usd))
        .then_with(|| a.year.tokens.cmp(&b.year.tokens))
        .then_with(|| a.month.tokens.cmp(&b.month.tokens))
        .then_with(|| a.week.tokens.cmp(&b.week.tokens))
        .then_with(|| a.day.tokens.cmp(&b.day.tokens))
        .then_with(|| a.headline.tokens.cmp(&b.headline.tokens))
        .then_with(|| b_id.cmp(a_id))
}

fn merge_spend_tally(dst: &mut SpendTally, src: &SpendTally) {
    dst.headline.merge(&src.headline);
    dst.day.merge(&src.day);
    dst.week.merge(&src.week);
    dst.month.merge(&src.month);
    dst.year.merge(&src.year);
}

fn fold_chart_buckets(
    buckets: BTreeMap<i64, BTreeMap<String, f64>>,
    canonical_by_display: &mut BTreeMap<String, String>,
) -> BTreeMap<i64, BTreeMap<String, f64>> {
    buckets
        .into_iter()
        .map(|(bucket, cells)| {
            let mut folded = BTreeMap::new();
            for (raw_id, usd) in cells {
                let display = model_display_key(&raw_id);
                let canonical = canonical_by_display
                    .entry(display)
                    .or_insert_with(|| raw_id.clone());
                *folded.entry(canonical.clone()).or_insert(0.0) += usd;
            }
            (bucket, folded)
        })
        .collect()
}

/// Fold per-model tallies and chart series that render to the same displayed
/// name into one row keyed by its highest-spend member's raw id, keeping the
/// published spend cache raw on disk.
fn fold_models_for_display(
    models: BTreeMap<String, ModelTally>,
    mut chart: rimz::agents::spending::ChartSpend,
) -> (
    BTreeMap<String, ModelTally>,
    rimz::agents::spending::ChartSpend,
) {
    let mut grouped: BTreeMap<String, Vec<(String, ModelTally)>> = BTreeMap::new();
    for (id, tally) in models {
        grouped
            .entry(model_display_key(&id))
            .or_default()
            .push((id, tally));
    }

    let mut folded_models = BTreeMap::new();
    let mut canonical_by_display = BTreeMap::new();
    for (display, members) in grouped {
        let Some((canonical_id, _)) = members
            .iter()
            .max_by(|(a_id, a), (b_id, b)| compare_tally_spend(a_id, &a.tally, b_id, &b.tally))
        else {
            continue;
        };
        let canonical_id = canonical_id.clone();

        let mut merged = SpendTally::default();
        let mut by_kind: BTreeMap<String, SpendTally> = BTreeMap::new();
        for (_, member) in &members {
            merge_spend_tally(&mut merged, &member.tally);
            let kind_tally = by_kind.entry(member.kind.clone()).or_default();
            merge_spend_tally(kind_tally, &member.tally);
        }
        let top_kind = by_kind
            .into_iter()
            .max_by(|(a_kind, a), (b_kind, b)| compare_tally_spend(a_kind, a, b_kind, b))
            .map(|(kind, _)| kind)
            .unwrap_or_default();

        canonical_by_display.insert(display, canonical_id.clone());
        folded_models.insert(
            canonical_id,
            ModelTally {
                tally: merged,
                kind: top_kind,
            },
        );
    }

    chart.hours = fold_chart_buckets(chart.hours, &mut canonical_by_display);
    chart.days = fold_chart_buckets(chart.days, &mut canonical_by_display);
    chart.weeks = fold_chart_buckets(chart.weeks, &mut canonical_by_display);
    (folded_models, chart)
}

fn load_stats(human: bool) -> Result<Stats> {
    let paths = RuntimePaths::shared();
    load_stats_from_paths(&paths, human)
}

fn load_stats_from_paths(paths: &RuntimePaths, human: bool) -> Result<Stats> {
    ensure_shared_runtime(paths)?;
    if let Some(stats) = load_today_stats(paths) {
        return Ok(stats);
    }

    if should_animate_cold_stats(
        human,
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    ) {
        return load_cold_stats_with_spinner(paths);
    }

    load_or_refresh_stats(paths, None)
}

fn load_today_stats(paths: &RuntimePaths) -> Option<Stats> {
    today_stats(read_provider_spending_cache(
        &paths.shared_provider_spending_path(),
    ))
}

fn today_stats(cache: ProviderSpendingCache) -> Option<Stats> {
    (cache.is_current_version() && cache.is_from_today(unix_secs_now()))
        .then(|| Stats::from_provider(cache))
}

fn load_published_stats(paths: &RuntimePaths) -> Option<Stats> {
    let cache = read_provider_spending_cache(&paths.shared_provider_spending_path());
    cache
        .is_current_version()
        .then(|| Stats::from_provider(cache))
}

fn load_or_refresh_stats(
    paths: &RuntimePaths,
    progress: Option<&mut dyn FnMut(SpendProgress)>,
) -> Result<Stats> {
    if let Some(stats) = load_today_stats(paths) {
        return Ok(stats);
    }
    let spec = MachineConfig::load_lenient().headline_spec();
    let provider = if let Some(progress) = progress {
        refresh_global_spending_direct(paths, &spec, progress)
    } else {
        refresh_global_spending_direct(paths, &spec, &mut |_| {})
    };
    today_stats(provider).ok_or_else(|| {
        anyhow::anyhow!(
            "Spending refresh unavailable: could not read today's figures from session files; check their availability and retry"
        )
    })
}

fn load_or_refresh_stats_via_service(paths: &RuntimePaths) -> Result<Stats> {
    let request = rimz::agents::spending::service::SpendingServiceRequest::global(
        paths,
        MachineConfig::load_lenient().headline_spec(),
    );
    let caches = rimz::agents::spending::service::request(
        paths,
        request,
        rimz::agents::spending::service::SpendingServiceStartup::HostEligible,
    );
    match caches {
        Ok(caches) => Ok(Stats::from_provider(std::sync::Arc::unwrap_or_clone(
            caches.provider,
        ))),
        Err(error) => load_published_stats(paths).ok_or_else(|| error.into()),
    }
}

/// Bounded one-shot fallback used by the cold stats spinner. Long-lived held
/// refreshes use the elected service and therefore keep no local walker.
fn load_direct_stats_with_progress(
    paths: &RuntimePaths,
    progress: &mut dyn FnMut(SpendProgress),
) -> Result<Stats> {
    load_or_refresh_stats(paths, Some(progress))
}

fn ensure_shared_runtime(paths: &RuntimePaths) -> Result<()> {
    paths.ensure_shared_dirs()?;
    Ok(())
}

#[cfg(test)]
mod tests;
