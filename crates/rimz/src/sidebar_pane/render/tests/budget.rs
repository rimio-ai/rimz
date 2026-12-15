//! Perf guard for frame composition at fleet scale (see
//! docs/internals/performance.md → frame redraw). The render thread paints by
//! recomposing the whole frame from the cached snapshot, so its cost must stay
//! linear in the row count — an accidental per-row full-snapshot scan (O(rows²))
//! is exactly the regression a tens-of-agents fleet would feel as a stuttering
//! spinner. The bound is relative (big-vs-small ratio), never a tight wall-clock
//! budget that flakes on a busy CI box.

use std::io;
use std::time::{Duration, Instant};

use crate::agents::RateLimitWindow;
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::sidebar_pane::render::render_fixed;
use crate::store::snapshot::{
    AgentCard, RowCard, SidebarProviderPanel, SidebarRow, SidebarSnapshot, SidebarStatusCount,
    SidebarSubAgent, SidebarWorktreeGroup, SidebarWorktreeKind,
};
use crate::{SpendTally, SpendWindow};

pub(super) fn sub_agent(parent: &str, index: usize) -> SidebarSubAgent {
    let now = super::fixed_now();
    SidebarSubAgent {
        pane: None,
        first_prompt: None,
        finished_at: None,
        rested_at: None,
        turn_error_label: None,
        id: format!("{parent}-sub-{index}"),
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        prior_turn: false,
        reopenable: false,
        name: "Explore".to_owned(),
        petname: None,
        provider_native: true,
        outcome: None,
        fast: false,
        stalled: false,
        compacting: false,
        status: crate::agents::AgentStatus::Running,
        phase: crate::agents::TurnPhase::Acting,
        task: None,
        profile: None,
        lane: None,
        model: Some("claude-opus-4-8".to_owned()),
        effort: Some("high".to_owned()),
        description: Some(format!("scan module {index} for callers")),
        tokens: Some(crate::store::snapshot::SubAgentTokens::Window(
            40_000 + (index as u64) * 7_321,
        )),
        context_window: None,
        compaction_count: 0,
        cost_usd: None,
        elapsed_secs: Some(90 + index as i64),
        started_at: Some(now),
        last_activity: now,
        quiet_since: None,
        registered_at: Some(now),
    }
}

fn agent_row(group: usize, index: usize) -> SidebarRow {
    let id = format!("agent-{group}-{index}");
    let sub_agents = (0..3).map(|sub| sub_agent(&id, sub)).collect::<Vec<_>>();
    SidebarRow {
        checkout: None,
        id: id.clone(),
        name: "claude".to_owned(),
        pane: Some(crate::pane::PaneRef {
            pane_id: PaneId::from_parts(MuxName::Zellij, format!("terminal_{group}_{index}")),
            session_name: "rimz-perf".to_owned(),
            view_id: Some(format!("tab_{group}")),
            view_kind: Some(crate::ids::ViewKind::Tab),
            view_name: None,
            title: None,
            is_floating: false,
            command: Some("node".to_owned()),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: Some(format!("/repo/wt{group}")),
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        }),
        worktree_path: Some(format!("/repo/wt{group}")),
        worktree_branch: Some(format!("feature-{group}")),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: super::fixed_now(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard {
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: Some(format!("refactor module {index} of worktree {group}")),
            model: Some("Opus".to_owned()),
            effort: Some("high".to_owned()),
            usage: crate::agents::AgentUsageSummary::from_reading(
                crate::agents::context::reading::ContextReading::occupancy_only(
                    crate::agents::context::reading::Occupancy::tokens(
                        10_000 + (index as u64) * 991,
                    ),
                    crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                    super::fixed_now(),
                )
                .with_companion_percent(f64::from(((index * 13) % 100) as u8)),
            )
            .with_context_window(Some(200_000)),
            context_severity: Some(crate::agents::ContextSeverity::Yellow),
            // Row 0 is the default selection, so its card expands these in every
            // composed frame — the sub-agent loop stays inside the measured work.
            sub_agents,
            ..AgentCard::default()
        })),
    }
}

fn spend_window(usd: f64) -> SpendWindow {
    SpendWindow {
        usd,
        tokens: (usd * 100_000.0) as u64,
        input: (usd * 80_000.0) as u64,
        output: (usd * 20_000.0) as u64,
        cache_read: (usd * 400_000.0) as u64,
        cache_write: (usd * 50_000.0) as u64,
        sessions: 4,
        ..Default::default()
    }
}

fn provider_panel(index: usize) -> SidebarProviderPanel {
    SidebarProviderPanel {
        account: Default::default(),
        kind: format!("provider{index}"),
        sub_provider: None,
        account_scope: Default::default(),
        entitlement: Default::default(),
        account_key: None,
        product_name: format!("Provider {index}"),
        art: vec!["▐███▌".to_owned(), "▝▜█▛▘".to_owned(), " ▘▝ ".to_owned()],
        art_tints: Vec::new(),
        color: 100 + index as u8,
        color_rgb: None,
        color_role: None,
        version: Some("1.2.3".to_owned()),
        plan: Some(crate::store::snapshot::ProviderPlan {
            tier: "max".to_owned(),
            name: None,
        }),
        metered: true,
        undecided: false,
        logged_in: false,
        alternates: Vec::new(),
        remote_control: Default::default(),
        active_sessions: 0,
        spending: Some(
            SpendTally {
                headline: spend_window(4.2 + index as f64),
                week: spend_window(31.0 + index as f64),
                month: spend_window(118.0 + index as f64),
                year: spend_window(960.0 + index as f64),
                ..Default::default()
            }
            .into(),
        ),
        day_budget: None,
        month_budget: None,
        extra_credits: None,
        reset_credits: None,
        balance: None,
        redeem_forecast: None,
        window_placeholders: Vec::new(),
        // Two budget windows per panel so the mana bars and the fleet store's
        // W/M columns pay their real per-window cost at provider scale.
        windows: vec![
            RateLimitWindow {
                used_percentage: Some(((index * 17) % 100) as u8),
                resets_at: Some(super::fixed_now()),
                duration_mins: Some(300),
                ..Default::default()
            },
            RateLimitWindow {
                used_percentage: Some(((index * 7) % 100) as u8),
                resets_at: Some(super::fixed_now()),
                duration_mins: Some(10_080),
                ..Default::default()
            },
        ],
    }
}

/// `groups` worktree groups of `per_group` agent cards plus `providers`
/// dashboard blocks — the synthetic fleet the guard scales. Every card carries
/// sub-agents and every panel carries spend figures and budget windows, so the
/// loop-heavy compose paths (the selected card's sub-agent expansion, the
/// dashboard's mana bars, the fleet store's per-window columns) sit inside the
/// measured work rather than short-circuiting on empty fixtures.
fn fleet(groups: usize, per_group: usize, providers: usize) -> SidebarSnapshot {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let now = super::fixed_now();
    SidebarSnapshot {
        snapshot_version: crate::store::snapshot::SNAPSHOT_VERSION,
        workspace_id,
        display_name: "query-engine".to_owned(),
        generated_at: now,
        skipped_settings: None,
        panes_produced_at_ms: None,
        panes_observed_at_ms: None,
        focused_pane: None,
        viewed_panes: Vec::new(),
        client_views: Vec::new(),
        typing_until: Default::default(),
        client_modes: Vec::new(),
        pane_session_name: None,
        presence: None,
        truth_degraded: None,
        hook_drainer_outage: None,
        hook_drain_lag: None,
        now,
        worktree_groups: (0..groups)
            .map(|group| SidebarWorktreeGroup {
                stalled_since: None,
                pr_stack: Default::default(),
                key: format!("/repo/wt{group}"),
                label: format!("feature-{group}"),
                label_qualifier: None,
                branch: None,
                kind: SidebarWorktreeKind::Worktree,
                team: None,
                cohort_effort: None,
                pipeline: None,
                workflows: Vec::new(),
                status_counts: vec![SidebarStatusCount {
                    status: crate::agents::AgentStatus::Running,
                    count: per_group,
                }],
                rows: (0..per_group)
                    .map(|index| agent_row(group, index))
                    .collect::<Vec<_>>()
                    .into(),
                diff_added: Some(120),
                diff_removed: Some(40),
                commits_ahead: Some(3),
                commits_behind: Some(1),
                trunk: Some("main".to_owned()),
                place: None,
                root_lane: false,
                inactive: None,
                clean: None,
                landed: None,
                trunk_sync: None,
                pr_state: None,
                pr_queue: None,
                pr_conflicting: false,
                ci: None,
                pr_number: None,
                pr_url: None,
            })
            .collect::<Vec<_>>()
            .into(),
        agents: Default::default(),
        wired_kinds: Vec::new(),
        wired_default_models: std::collections::BTreeMap::new(),
        untracked_kinds: std::collections::BTreeMap::new(),
        own_lanes: std::collections::BTreeMap::new(),
        agent_panes: Vec::new().into(),
        own_view: None,
        only_daemon_view_remains: false,
        project_root: Some(std::path::PathBuf::from("/repo")),
        worktree_roots: Vec::new(),
        worktree_channels: Default::default(),
        worktree_home: None,
        root_class: crate::workspace::RootClass::Repo,
        sidebar: crate::config::SidebarConfig::default(),
        theme: crate::config::ThemeConfig::default(),
        keys: Default::default(),
        attention: crate::config::AttentionConfig::default(),
        providers: (0..providers).map(provider_panel).collect(),
        value_tally: None,
        workspace_value_tally: None,
        today_spend_live_usd: None,
        today_spend_epoch_secs: None,
        fleet_day_spend_usd: None,
        fleet_day_spend_epoch_secs: None,
        fleet_budget: None,
        link: None,
        upload: None,
        stall: Vec::new(),
        reflects_log: None,
        fenced_sessions: Default::default(),
        resume_outcomes: Some(Default::default()),
        throttle_notices: Vec::new(),
    }
}

fn render_n(snapshot: &SidebarSnapshot, rounds: u32) -> Duration {
    let start = Instant::now();
    for _ in 0..rounds {
        render_fixed(io::sink(), snapshot, 54, 200).expect("render");
    }
    start.elapsed()
}

/// Proves the fixture loads the loop-heavy paths it claims to: the selected
/// card's sub-agent expansion and the per-window mana bars must appear in the
/// composed frame, or the budget below measures a short-circuit instead of the
/// real work.
#[test]
fn the_synthetic_fleet_pays_the_loop_heavy_paths() {
    let mut out = Vec::new();
    render_fixed(&mut out, &fleet(10, 5, 8), 54, 200).expect("render");
    let frame = String::from_utf8_lossy(&out);
    assert!(
        frame.contains("subagents (3)"),
        "the default-selected card no longer expands its sub-agents"
    );
    assert!(
        frame.contains("5h"),
        "the provider panels no longer paint their budget windows"
    );
}

/// The linearity work-proxy: a 10-worktree / 50-agent / 8-provider fleet holds
/// roughly 10× the content of the small room, so its compose may cost roughly
/// 10× — generous slack included. What this catches is a superlinear regression
/// (a per-row scan of the whole snapshot, an O(rows²) sort) that would multiply
/// the ratio far past the slack, while staying immune to absolute machine speed.
#[test]
fn compose_scales_linearly_with_fleet_size() {
    const ROUNDS: u32 = 60;
    let small = fleet(1, 5, 1);
    let big = fleet(10, 5, 8);

    // Warm both paths once so lazy init (palette OnceLock, allocator warmup)
    // lands outside the measured rounds.
    render_n(&small, 5);
    render_n(&big, 5);

    let small_elapsed = render_n(&small, ROUNDS).max(Duration::from_micros(1));
    let big_elapsed = render_n(&big, ROUNDS);

    let ratio = big_elapsed.as_secs_f64() / small_elapsed.as_secs_f64();
    assert!(
        ratio < 60.0,
        "big/small compose ratio {ratio:.1}× suggests a superlinear regression \
         (content ratio is ~10×; big {big_elapsed:?}, small {small_elapsed:?})"
    );
}
