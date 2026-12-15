//! Deterministic sidebar scenes for scripted playback and screenshots.
//!
//! Scenes carry explicit fixture clocks. Live folds resolve per-agent cache lifetimes from
//! observations, settings and provider defaults, including the configurable fallback.

use super::Preset;
use super::{AgentSpec, Field, Verb};
use crate::ids::LinkTier;
use crate::ids::WorkspaceId;
use crate::store::snapshot::{
    AgentCard, ProcessCard, ProcessState, RedeemForecast, RemoteControlBadge, RowCard,
    SNAPSHOT_VERSION, SidebarLinkFreshness, SidebarLinkHealth, SidebarProviderPanel, SidebarRow,
    SidebarSnapshot, SidebarStatusCount, SidebarSubAgent, SidebarWorktreeGroup,
    SidebarWorktreeKind, SubAgentTokens, WorktreeCi, WorktreePrState, WorktreeTrunkSync,
};
use std::path::PathBuf;

pub(super) fn snapshot(state: Preset) -> SidebarSnapshot {
    let now = epoch();
    // This fixed identity has the canonical workspace prefix and digest length.
    let workspace_id = "ws_0123456789abcdef01234567"
        .parse::<WorkspaceId>()
        .expect("constant workspace identity is valid");
    let mut snapshot = SidebarSnapshot {
        snapshot_version: SNAPSHOT_VERSION,
        workspace_id,
        display_name: "query-engine".to_owned(),
        generated_at: now,
        skipped_settings: None,
        panes_produced_at_ms: Some(1_781_009_600_000),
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
        worktree_groups: Vec::new().into(),
        agents: Default::default(),
        wired_kinds: vec!["codex".to_owned()],
        untracked_kinds: std::collections::BTreeMap::new(),
        wired_default_models: std::collections::BTreeMap::new(),
        own_lanes: std::collections::BTreeMap::new(),
        agent_panes: Vec::new().into(),
        own_view: None,
        only_daemon_view_remains: false,
        project_root: Some(PathBuf::from("/srv/code/query-engine")),
        worktree_roots: vec![PathBuf::from("/srv/code/query-engine")],
        worktree_channels: Default::default(),
        worktree_home: None,
        root_class: crate::workspace::RootClass::Repo,
        sidebar: crate::config::SidebarConfig::default(),
        theme: crate::config::ThemeConfig::default(),
        keys: Default::default(),
        attention: crate::config::AttentionConfig::default(),
        providers: Vec::new(),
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
    };
    snapshot.theme.scheme = Some("TokyoNight Night".to_owned());

    match state {
        Preset::Empty => {}
        Preset::Dashboard => add_dashboard_fixture(&mut snapshot, now),
        Preset::Fleet | Preset::Provider => {
            add_fleet_fixture(&mut snapshot, now);
        }
        Preset::Cockpit => add_cockpit_fixture(&mut snapshot, now),
        Preset::Focus => add_focus_fixture(&mut snapshot, now),
        Preset::Economy => add_economy_fixture(&mut snapshot, now),
        Preset::Workflow => add_workflow_fixture(&mut snapshot, now),
        Preset::NotTracked => add_not_tracked_fixture(&mut snapshot, now),
        Preset::Reach => add_reach_fixture(&mut snapshot, now),
        Preset::Redeem => add_redeem_fixture(&mut snapshot, now),
        Preset::Clocks | Preset::ClocksDone => {
            add_clock_fixture(&mut snapshot, now, state);
        }
    }
    snapshot.sort_groups_for_presentation();
    for group in std::sync::Arc::make_mut(&mut snapshot.worktree_groups) {
        move_fixture_overflow_to_tail(std::sync::Arc::make_mut(&mut group.rows));
        group.status_counts = status_counts_from_rows(&group.rows);
    }
    if matches!(state, Preset::Provider) {
        add_provider_fixture(&mut snapshot, now);
    }
    snapshot
}

pub(super) fn epoch() -> jiff::Timestamp {
    // The checked-in epoch is a valid, constant RFC 3339 timestamp.
    "2026-06-09T12:00:00Z"
        .parse()
        .expect("constant scenario epoch is valid")
}

fn add_workflow_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    use crate::store::snapshot::{SidebarWorkflow, SidebarWorkflowStep};

    let mut group = worktree_group(WorktreeGroupSpec {
        key: "/srv/code/query-engine/.rimz/worktrees/merge-lane",
        label: "merge-lane",
        pr_state: Some(WorktreePrState::Open),
        ci: Some(WorktreeCi::Passing),
        pr_number: Some(91),
        trunk_sync: Some(WorktreeTrunkSync::Diverged),
        ..WorktreeGroupSpec::default()
    });
    group.pr_queue = Some(crate::store::snapshot::WorktreePrQueue::Queued);
    group.workflows = vec![SidebarWorkflow {
        run: "wf_0123456789abcdef0123456789abcdef"
            .parse()
            .expect("constant run id"),
        workflow: "land".to_owned(),
        scope_path: group.key.clone(),
        step: Some(SidebarWorkflowStep {
            summary: "merge queue".to_owned(),
            word: "watching".to_owned(),
            asking: false,
            opened: now - std::time::Duration::from_secs(23 * 60),
        }),
        open: 1,
        created_at: now - std::time::Duration::from_secs(25 * 60),
        agent: None,
    }];
    snapshot.worktree_groups = vec![group].into();
}

fn add_clock_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp, state: Preset) {
    use crate::agents::{AgentStatus, TurnPhase};

    let done = matches!(state, Preset::ClocksDone);
    let sub_agents = [
        (
            "healthy",
            AgentStatus::Running,
            "making progress",
            7_200,
            0,
            206_000,
            1.02,
        ),
        (
            "quiet",
            AgentStatus::Running,
            "quiet for eight minutes",
            7_200,
            480,
            206_000,
            1.02,
        ),
        (
            "silent",
            AgentStatus::Failed,
            "stalled native child",
            600,
            1_801,
            109_000,
            0.46,
        ),
        (
            "serve",
            AgentStatus::Success,
            "map sidebar serve supervisor",
            540,
            60,
            109_000,
            0.46,
        ),
        (
            "cli",
            AgentStatus::Success,
            "map cli entry and gates",
            960,
            90,
            206_000,
            1.02,
        ),
        (
            "perf",
            AgentStatus::Success,
            "map perf and live harness",
            780,
            120,
            163_000,
            0.74,
        ),
    ]
    .into_iter()
    .filter(|(_, status, _, _, _, _, _)| !done || *status == AgentStatus::Success)
    .map(
        |(id, status, description, elapsed_secs, quiet_secs, tokens, cost_usd)| {
            let mut child = sub_agent(
                SubAgentSpec {
                    id,
                    kind: if id == "healthy" { "codex" } else { "claude" },
                    name: "explorer",
                    status,
                    phase: if status == AgentStatus::Running {
                        TurnPhase::Reasoning
                    } else {
                        TurnPhase::Idle
                    },
                    task: None,
                    model: Some("GPT 6.1 Sol"),
                    description: Some(description),
                    tokens: Some(SubAgentTokens::Total(tokens)),
                    context_window: None,
                    cost_usd: Some(cost_usd),
                    elapsed_secs: Some(elapsed_secs),
                    quiet_secs,
                },
                now,
            );
            if id == "healthy" {
                child.provider_native = false;
                child.profile = Some("explorer".to_owned());
                child.pane = Some(crate::PaneId::from_parts(
                    crate::MuxName::Zellij,
                    "terminal_1",
                ));
                child.compaction_count = 2;
            }
            if id == "silent" {
                child.stalled = true;
                child.turn_error_label = Some("silent 30m".to_owned());
            }
            child
        },
    )
    .collect();
    let mut row = agent_row(
        AgentRowSpec {
            id: "clock-parent",
            name: "claude",
            pane: "terminal_0",
            cwd: "/srv/code/query-engine",
            branch: "sidebar-clocks",
            status: if done {
                AgentStatus::Success
            } else {
                AgentStatus::Running
            },
            phase: if done {
                TurnPhase::Idle
            } else {
                TurnPhase::Reasoning
            },
            task: "Agents exec wrapper mapping",
            model: "Opus 5.5",
            context: Some((227_000, 5.31)),
            handle: Some("scout".to_owned()),
            age_secs: Some(4 * 3_600),
            sub_agents: Some(sub_agents),
            ..AgentRowSpec::default()
        },
        now,
    );
    if let Some(card) = row.as_agent_mut() {
        card.own_last_activity = Some(now - std::time::Duration::from_secs(4 * 3_600));
        card.team = Some("recon".to_owned());
    }
    row.last_activity = row
        .sub_agents()
        .iter()
        .map(|child| child.last_activity)
        .fold(row.last_activity, std::cmp::max);
    let mut group = worktree_group(WorktreeGroupSpec {
        key: "/srv/code/query-engine",
        label: crate::ids::LaneName::TRUNK,
        branch: Some("sidebar-clocks"),
        root_lane: true,
        rows: vec![row],
        ..WorktreeGroupSpec::default()
    });
    group.team = Some("recon".to_owned());
    group.pipeline = Some(crate::store::snapshot::SidebarPipeline {
        stages: ["Plan", "Explore", "Implement", "Review", "Fix", "Finish"]
            .map(str::to_owned)
            .to_vec(),
        stage: if done { "Done" } else { "Implement" }.to_owned(),
        owner: Some("scout".to_owned()),
        started_at: Some(now - std::time::Duration::from_secs(4 * 3_600 + 51 * 60)),
        stage_started_at: (!done)
            .then_some(now - std::time::Duration::from_secs(4 * 3_600 + 12 * 60)),
        stage_prior_secs: 0,
        visited: Default::default(),
        done_at: done.then_some(now),
    });
    snapshot.worktree_groups = vec![group].into();
    snapshot.wired_kinds = vec!["claude".to_owned()];
}

struct WorktreeGroupSpec {
    key: &'static str,
    label: &'static str,
    branch: Option<&'static str>,
    root_lane: bool,
    rows: Vec<SidebarRow>,
    diff_added: Option<u32>,
    diff_removed: Option<u32>,
    commits_ahead: Option<u32>,
    commits_behind: Option<u32>,
    clean: Option<bool>,
    landed: Option<bool>,
    trunk_sync: Option<WorktreeTrunkSync>,
    pr_state: Option<WorktreePrState>,
    ci: Option<WorktreeCi>,
    pr_number: Option<u64>,
}

impl Default for WorktreeGroupSpec {
    fn default() -> Self {
        Self {
            key: "",
            label: "",
            branch: None,
            root_lane: false,
            rows: Vec::new(),
            diff_added: None,
            diff_removed: None,
            commits_ahead: None,
            commits_behind: None,
            clean: Some(false),
            landed: Some(false),
            trunk_sync: None,
            pr_state: None,
            ci: None,
            pr_number: None,
        }
    }
}

fn worktree_group(spec: WorktreeGroupSpec) -> SidebarWorktreeGroup {
    SidebarWorktreeGroup {
        stalled_since: None,
        pr_stack: Default::default(),
        key: spec.key.to_owned(),
        label: spec.label.to_owned(),
        label_qualifier: None,
        branch: spec.branch.map(ToOwned::to_owned),
        kind: SidebarWorktreeKind::Worktree,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        status_counts: Vec::new(),
        rows: spec.rows.into(),
        diff_added: spec.diff_added,
        diff_removed: spec.diff_removed,
        commits_ahead: spec.commits_ahead,
        commits_behind: spec.commits_behind,
        trunk: Some("main".to_owned()),
        place: None,
        root_lane: spec.root_lane,
        inactive: None,
        clean: spec.clean,
        landed: spec.landed,
        trunk_sync: spec.trunk_sync,
        pr_state: spec.pr_state,
        pr_queue: None,
        pr_conflicting: false,
        ci: spec.ci,
        pr_number: spec.pr_number,
        pr_url: None,
    }
}

struct ProcessRowSpec {
    id: &'static str,
    name: &'static str,
    pane: &'static str,
    command: &'static str,
    cwd: &'static str,
    branch: &'static str,
    state: ProcessState,
    detail: Option<&'static str>,
    cpu_pct: Option<u16>,
    rss_kb: Option<u64>,
    io_bps: Option<u64>,
    last_activity: jiff::Timestamp,
}

fn process_row(spec: ProcessRowSpec) -> SidebarRow {
    SidebarRow {
        checkout: None,
        id: spec.id.to_owned(),
        name: spec.name.to_owned(),
        pane: Some(pane_ref(spec.pane, spec.command, spec.cwd, false)),
        worktree_path: Some(spec.cwd.to_owned()),
        worktree_branch: Some(spec.branch.to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: spec.last_activity,
        card: RowCard::Process(ProcessCard {
            state: spec.state,
            command_detail: spec.detail.map(ToOwned::to_owned),
            cpu_pct: spec.cpu_pct,
            rss_kb: spec.rss_kb,
            io_bps: spec.io_bps,
            ..ProcessCard::default()
        }),
    }
}

fn add_not_tracked_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    use crate::agents::{NotTracked, NotTrackedReason};

    let rows = [
        (
            "qoder",
            NotTrackedReason::HooksMissing,
            "rimz hooks install qoder, then restart",
        ),
        (
            "hermes",
            NotTrackedReason::HooksBlocked,
            "launch hermes in a terminal and answer y to each RimZ hook prompt, then restart",
        ),
        (
            "custom-agent",
            NotTrackedReason::ModeNotFollowed,
            "start in an interactive mode",
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (name, reason, fix))| {
        let mut row = process_row(ProcessRowSpec {
            id: name,
            name,
            pane: ["terminal_1", "terminal_2", "terminal_3"][index],
            command: name,
            cwd: "/srv/code/query-engine",
            branch: "main",
            state: ProcessState::Idle,
            detail: None,
            cpu_pct: None,
            rss_kb: None,
            io_bps: None,
            last_activity: now,
        });
        if let Some(process) = row.as_process_mut() {
            process.not_tracked = Some(NotTracked {
                reason,
                fix: fix.to_owned(),
            });
        }
        row
    })
    .collect();
    snapshot.worktree_groups = vec![worktree_group(WorktreeGroupSpec {
        key: "/srv/code/query-engine",
        label: crate::ids::LaneName::TRUNK,
        branch: Some("main"),
        root_lane: true,
        rows,
        ..Default::default()
    })]
    .into();
}

fn add_fleet_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    let claude = agent_row(
        AgentRowSpec {
            id: "agent:claude:auth",
            name: "claude",
            pane: "terminal_21",
            cwd: "/srv/code/query-engine",
            branch: "feature/auth-router",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "port auth watcher",
            model: "Opus 4.8",
            context: Some((341_700, 12.40)),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut codex = agent_row(
        AgentRowSpec {
            id: "agent:codex:pricing",
            name: "codex",
            pane: "terminal_22",
            cwd: "/srv/code/query-engine/.rimz/worktrees/pricing",
            branch: "pricing-refresh",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve pricing cache write",
            model: "GPT-5.5",
            context: Some((193_480, 4.36)),
            age_secs: Some(40 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    if let Some(card) = codex.as_agent_mut() {
        card.ask_detail = Some("Allow the pricing cache write?".to_owned());
        card.cache = Some(crate::store::snapshot::CacheClock {
            ceiling_secs: 1800,
            last_request_at: None,
            warm_until: None,
            rewarm_cost_usd: None,
            recorded: false,
            assumed: false,
        });
    }
    let pi = agent_row(
        AgentRowSpec {
            id: "agent:pi:mux",
            name: "pi",
            pane: "terminal_23",
            cwd: "/srv/code/query-engine/.rimz/worktrees/mux",
            branch: "zellij-health",
            status: crate::agents::AgentStatus::Failed,
            phase: crate::agents::TurnPhase::Idle,
            task: "debug zellij health probe",
            model: "GPT-5.5",
            context: Some((258_610, 2.18)),
            ..AgentRowSpec::default()
        },
        now,
    );
    let process = process_row(ProcessRowSpec {
        id: "process:cargo-nextest",
        name: "cargo nextest",
        pane: "terminal_24",
        command: "cargo nextest run",
        cwd: "/srv/code/query-engine",
        branch: "main",
        state: ProcessState::Busy,
        detail: Some("integration::backend::zellij"),
        cpu_pct: Some(37),
        rss_kb: Some(412_000),
        io_bps: None,
        last_activity: now,
    });

    snapshot.worktree_groups = vec![
        WorktreeGroupSpec {
            key: "/srv/code/query-engine",
            label: crate::ids::LaneName::TRUNK,
            branch: Some("main"),
            root_lane: true,
            rows: with_overflow(vec![claude, codex, process], 3, now),
            diff_added: Some(182),
            diff_removed: Some(47),
            commits_ahead: Some(3),
            commits_behind: Some(1),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/mux",
            label: "zellij-health",
            rows: vec![pi],
            diff_added: Some(14),
            diff_removed: Some(3),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            ..WorktreeGroupSpec::default()
        },
    ]
    .into_iter()
    .map(worktree_group)
    .collect::<Vec<_>>()
    .into();
    snapshot.value_tally = Some(spend_tally(9.42, 712_000, 8).into());
    snapshot.workspace_value_tally = Some(spend_tally(6.84, 481_000, 5).into());
    snapshot.today_spend_live_usd = Some(10.08);
}

fn add_cockpit_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    snapshot.display_name = "flightdeck".to_owned();
    snapshot.project_root = Some(PathBuf::from("/srv/code/flightdeck"));
    snapshot.worktree_roots = vec![PathBuf::from("/srv/code/flightdeck")];
    snapshot.theme.style = Some(crate::config::ThemeStyle::Modern);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let claude = agent_row(
        AgentRowSpec {
            id: "agent:claude:main",
            name: "claude",
            pane: "terminal_31",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "stabilize render diff",
            model: "Opus 4.8",
            context: Some((247_310, 8.64)),
            age_secs: Some(45),
            ..AgentRowSpec::default()
        },
        now,
    );
    let opencode = agent_row(
        AgentRowSpec {
            id: "agent:opencode:main",
            name: "opencode",
            pane: "terminal_32",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Reasoning,
            task: "trace tmux layout parity",
            model: "GPT-5.5",
            context: Some((103_970, 3.07)),
            age_secs: Some(4 * 60),
            compaction_count: 1,
            sub_agents: Some(Vec::new()),
            ..AgentRowSpec::default()
        },
        now,
    );
    let compacting = agent_row(
        AgentRowSpec {
            id: "agent:claude:compacting",
            name: "claude",
            pane: "terminal_38",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Reasoning,
            task: "compact provider trace",
            model: "Opus 4.8",
            context: Some((797_420, 28.90)),
            age_secs: Some(8 * 60),
            compacting: true,
            compaction_count: 3,
            sub_agents: Some(Vec::new()),
            ..AgentRowSpec::default()
        },
        now,
    );
    let idle = agent_row(
        AgentRowSpec {
            id: "agent:pi:idle",
            name: "pi",
            pane: "terminal_39",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "park sidebar notes",
            model: "GPT-5.5",
            context: None,
            age_secs: Some(65 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let process = process_row(ProcessRowSpec {
        id: "process:cargo-nextest",
        name: "cargo nextest",
        pane: "terminal_33",
        command: "cargo nextest run",
        cwd: "/srv/code/query-engine",
        branch: "main",
        state: ProcessState::Busy,
        detail: Some("integration::backend"),
        cpu_pct: Some(37),
        rss_kb: Some(412_000),
        io_bps: Some(8 * 1_048_576),
        last_activity: now,
    });
    let codex = agent_row(
        AgentRowSpec {
            id: "agent:codex:pricing",
            name: "codex",
            pane: "terminal_09",
            cwd: "/srv/code/query-engine/.rimz/worktrees/pricing-refresh",
            branch: "pricing-refresh",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve pricing cache write",
            model: "GPT-5.5",
            context: Some((158_210, 4.82)),
            age_secs: Some(18 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut pi = agent_row(
        AgentRowSpec {
            id: "agent:pi:zellij",
            name: "pi",
            handle: Some("pi-2".to_owned()),
            pane: "terminal_35",
            cwd: "/srv/code/query-engine/.rimz/worktrees/zellij-health",
            branch: "zellij-health",
            status: crate::agents::AgentStatus::Failed,
            phase: crate::agents::TurnPhase::Idle,
            task: "debug zellij health probe",
            model: "GPT-5.5",
            context: Some((228_540, 5.76)),
            age_secs: Some(42 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut success = agent_row(
        AgentRowSpec {
            id: "agent:claude:mux-merge",
            name: "claude",
            pane: "terminal_36",
            cwd: "/srv/code/query-engine/.rimz/worktrees/mux-merge",
            branch: "mux-merge",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "land tmux hook fix",
            model: "Opus 4.8",
            context: Some((132_770, 2.41)),
            age_secs: Some(2 * 60 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    success.unread = true;
    let mut paused = agent_row(
        AgentRowSpec {
            id: "agent:claude:mux-merge-paused",
            name: "claude",
            pane: "terminal_37",
            cwd: "/srv/code/query-engine/.rimz/worktrees/mux-merge",
            branch: "mux-merge",
            status: crate::agents::AgentStatus::Paused,
            phase: crate::agents::TurnPhase::Idle,
            task: "holding the tmux hook fix mid-land",
            model: "Opus 4.8",
            context: Some((469_180, 15.38)),
            age_secs: Some(75 * 60),
            turn_error_label: Some("API Error: Overloaded".to_owned()),
            ..AgentRowSpec::default()
        },
        now,
    );
    paused.unread = true;
    pi.unread = true;
    let mut opencode_theme = agent_row(
        AgentRowSpec {
            id: "agent:opencode:theme",
            name: "opencode",
            handle: Some("opencode-2".to_owned()),
            pane: "terminal_40",
            cwd: "/srv/code/query-engine/.rimz/worktrees/theme-tune",
            branch: "theme-tune",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "pick gallery color ramp",
            model: "GPT-5.5",
            context: Some((42_130, 0.68)),
            age_secs: Some(60 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let claude_theme = agent_row(
        AgentRowSpec {
            id: "agent:claude:theme",
            name: "claude",
            handle: Some("claude-5".to_owned()),
            pane: "terminal_46",
            cwd: "/srv/code/query-engine/.rimz/worktrees/theme-tune",
            branch: "theme-tune",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "verify 256-color fallback",
            model: "Opus 4.8",
            context: Some((314_260, 6.95)),
            age_secs: Some(6 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let pi_observer = agent_row(
        AgentRowSpec {
            id: "agent:claude:observer",
            name: "claude",
            pane: "terminal_47",
            cwd: "/srv/code/query-engine/.rimz/worktrees/observer-lag",
            branch: "observer-lag",
            status: crate::agents::AgentStatus::Paused,
            phase: crate::agents::TurnPhase::Idle,
            task: "frozen on the stale-pane triage",
            model: "Opus 4.8",
            context: Some((853_690, 29.84)),
            age_secs: Some(93 * 60),
            turn_error_label: Some("API Error: Overloaded".to_owned()),
            ..AgentRowSpec::default()
        },
        now,
    );
    opencode_theme.unread = true;
    let codex_observer = agent_row(
        AgentRowSpec {
            id: "agent:codex:observer",
            name: "codex",
            pane: "terminal_48",
            cwd: "/srv/code/query-engine/.rimz/worktrees/observer-lag",
            branch: "observer-lag",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "triage stale pane sample",
            model: "GPT-5.5",
            context: Some((185_730, 3.83)),
            age_secs: Some(54 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let claude_budget_idle = agent_row(
        AgentRowSpec {
            id: "agent:claude:budget-idle",
            name: "claude",
            pane: "terminal_49",
            cwd: "/srv/code/query-engine/.rimz/worktrees/observer-lag",
            branch: "observer-lag",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "hold perf notes",
            model: "Opus 4.8",
            context: None,
            age_secs: Some(3 * 60 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    snapshot.worktree_groups = vec![
        WorktreeGroupSpec {
            key: "/srv/code/query-engine",
            label: crate::ids::LaneName::TRUNK,
            branch: Some("main"),
            root_lane: true,
            rows: vec![claude, compacting, process],
            diff_added: Some(1840),
            diff_removed: Some(620),
            commits_ahead: Some(3),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/pricing-refresh",
            label: "pricing-refresh",
            rows: vec![codex],
            diff_added: Some(1180),
            diff_removed: Some(430),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Pending),
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/zellij-health",
            label: "zellij-health",
            rows: vec![pi],
            diff_added: Some(760),
            diff_removed: Some(210),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/mux-merge",
            label: "mux-merge",
            rows: vec![success, paused],
            diff_added: Some(0),
            diff_removed: Some(0),
            commits_ahead: Some(0),
            commits_behind: Some(0),
            clean: Some(true),
            landed: Some(true),
            trunk_sync: Some(WorktreeTrunkSync::Merged),
            pr_state: Some(WorktreePrState::Merged),
            ci: None,
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/theme-tune",
            label: "theme-tune",
            rows: vec![opencode_theme, claude_theme],
            diff_added: Some(1320),
            diff_removed: Some(540),
            commits_ahead: Some(2),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Reconciling),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Failing),
            pr_number: Some(94),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/observer-lag",
            label: "observer-lag",
            rows: vec![
                opencode,
                idle,
                pi_observer,
                codex_observer,
                claude_budget_idle,
            ],
            diff_added: Some(980),
            diff_removed: Some(360),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            ..WorktreeGroupSpec::default()
        },
    ]
    .into_iter()
    .map(worktree_group)
    .collect::<Vec<_>>()
    .into();
    let mut codex_panel = provider_panel(
        "codex",
        Some("0.135.0"),
        Some("pro"),
        true,
        true,
        budget_windows_timed(70, 90, 7_200, 423_360),
        spend_tally(428.0, 31_200_000, 24),
        now,
    );
    codex_panel.reset_credits = Some(crate::ResetCredits {
        count: 2,
        soonest_expiry: Some(now + std::time::Duration::from_secs(3 * 3_600)),
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    codex_panel.redeem_forecast = Some(RedeemForecast::Armed);
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            true,
            budget_windows(30, 50),
            spend_tally(612.0, 42_600_000, 28),
            now,
        ),
        codex_panel,
        provider_panel(
            "pi",
            Some("0.11.4"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows(21, 34),
            spend_tally(318.0, 18_400_000, 18),
            now,
        ),
        provider_panel(
            "opencode",
            Some("0.7.2"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows(18, 32),
            spend_tally(156.0, 9_800_000, 14),
            now,
        ),
    ];
    snapshot.value_tally = Some(spend_tally(1_425.0, 91_100_000, 96).into());
    snapshot.workspace_value_tally = Some(spend_tally(1_168.0, 68_100_000, 78).into());
    snapshot.today_spend_live_usd = Some(392.0);
}

fn add_focus_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    snapshot.display_name = "huddle".to_owned();
    snapshot.project_root = Some(PathBuf::from("/srv/code/huddle"));
    snapshot.worktree_roots = vec![PathBuf::from("/srv/code/huddle")];
    snapshot.theme.style = Some(crate::config::ThemeStyle::Modern);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let coder = agent_row(
        AgentRowSpec {
            id: "agent:codex:coder",
            name: "codex",
            pane: "terminal_41",
            cwd: "/srv/code/query-engine/.rimz/worktrees/auth-router",
            branch: "feature/auth-router",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "wire auth router migration",
            model: "GPT-5.5",
            context: Some((207_110, 11.84)),
            handle: Some("coder".to_owned()),
            launch_group: Some("auth-router-team".to_owned()),
            launch_ordinal: Some(1),
            sub_agents: Some(vec![
                sub_agent(
                    SubAgentSpec {
                        id: "child:general:test",
                        kind: "codex",
                        name: "general-purpose",
                        status: crate::agents::AgentStatus::Running,
                        phase: crate::agents::TurnPhase::Acting,
                        task: Some("run focused nextest"),
                        model: Some("Sonnet 4.6"),
                        description: None,
                        tokens: Some(SubAgentTokens::Total(23_500)),
                        context_window: None,
                        cost_usd: None,
                        elapsed_secs: Some(210),
                        quiet_secs: 0,
                    },
                    now,
                ),
                sub_agent(
                    SubAgentSpec {
                        id: "child:general:review",
                        kind: "codex",
                        name: "general-purpose",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("review migration contract"),
                        model: Some("Sonnet 4.6"),
                        description: None,
                        tokens: Some(SubAgentTokens::Window(14_800)),
                        context_window: Some(16_000),
                        cost_usd: None,
                        elapsed_secs: Some(260),
                        quiet_secs: 0,
                    },
                    now,
                ),
            ]),
            age_secs: Some(70),
            compaction_count: 2,
            ..AgentRowSpec::default()
        },
        now,
    );
    let planner = agent_row(
        AgentRowSpec {
            id: "agent:claude:planner",
            name: "claude",
            pane: "terminal_42",
            cwd: "/srv/code/query-engine/.rimz/worktrees/auth-router",
            branch: "feature/auth-router",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "plan router cutover",
            model: "Opus 4.8",
            context: Some((183_450, 14.72)),
            handle: Some("planner".to_owned()),
            launch_group: Some("auth-router-team".to_owned()),
            launch_ordinal: Some(0),
            age_secs: Some(22 * 60),
            sub_agents: Some(vec![
                sub_agent(
                    SubAgentSpec {
                        id: "child:explore:routes",
                        kind: "claude",
                        name: "Explore",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("map route ownership"),
                        model: Some("Haiku"),
                        description: Some("trace handler graph"),
                        tokens: Some(SubAgentTokens::Window(20_100)),
                        context_window: None,
                        cost_usd: Some(0.34),
                        elapsed_secs: Some(420),
                        quiet_secs: 0,
                    },
                    now,
                ),
                sub_agent(
                    SubAgentSpec {
                        id: "child:explore:middleware",
                        kind: "claude",
                        name: "Explore",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("prove middleware order"),
                        model: Some("Haiku"),
                        description: Some("exercise auth edge cases"),
                        tokens: Some(SubAgentTokens::Window(18_700)),
                        context_window: None,
                        cost_usd: Some(0.27),
                        elapsed_secs: Some(390),
                        quiet_secs: 0,
                    },
                    now,
                ),
                sub_agent(
                    SubAgentSpec {
                        id: "child:explore:docs",
                        kind: "claude",
                        name: "Explore",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("summarize docs drift"),
                        model: Some("Haiku"),
                        description: None,
                        tokens: Some(SubAgentTokens::Window(11_400)),
                        context_window: None,
                        cost_usd: Some(0.18),
                        elapsed_secs: Some(360),
                        quiet_secs: 0,
                    },
                    now,
                ),
                sub_agent(
                    SubAgentSpec {
                        id: "child:plan:rollout",
                        kind: "claude",
                        name: "Plan",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("sequence rollout guard"),
                        model: Some("Haiku"),
                        description: Some("write migration runbook"),
                        tokens: Some(SubAgentTokens::Window(9_900)),
                        context_window: None,
                        cost_usd: Some(0.14),
                        elapsed_secs: Some(300),
                        quiet_secs: 0,
                    },
                    now,
                ),
                sub_agent(
                    SubAgentSpec {
                        id: "child:plan:review",
                        kind: "claude",
                        name: "Plan",
                        status: crate::agents::AgentStatus::Success,
                        phase: crate::agents::TurnPhase::Idle,
                        task: Some("stage review gates"),
                        model: Some("Haiku"),
                        description: Some("split blocking checks"),
                        tokens: Some(SubAgentTokens::Window(8_700)),
                        context_window: None,
                        cost_usd: Some(0.12),
                        elapsed_secs: Some(240),
                        quiet_secs: 0,
                    },
                    now,
                ),
            ]),
            ..AgentRowSpec::default()
        },
        now,
    );
    let reviewer = agent_row(
        AgentRowSpec {
            id: "agent:pi:reviewer",
            name: "pi",
            pane: "terminal_43",
            cwd: "/srv/code/query-engine/.rimz/worktrees/auth-router",
            branch: "feature/auth-router",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "review auth router diff",
            model: "GPT-5.5",
            context: None,
            handle: Some("reviewer".to_owned()),
            launch_group: Some("auth-router-team".to_owned()),
            launch_ordinal: Some(2),
            age_secs: Some(9 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let rollout_coder = agent_row(
        AgentRowSpec {
            id: "agent:codex:rollout-coder",
            name: "codex",
            pane: "terminal_44",
            cwd: "/srv/code/query-engine/.rimz/worktrees/rollout-guard",
            branch: "rollout-guard",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "patch rollout smoke harness",
            model: "GPT-5.5",
            context: Some((142_260, 2.93)),
            handle: Some("coder-2".to_owned()),
            age_secs: Some(5 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut rollout_reviewer = agent_row(
        AgentRowSpec {
            id: "agent:claude:rollout-reviewer",
            name: "claude",
            pane: "terminal_45",
            cwd: "/srv/code/query-engine/.rimz/worktrees/rollout-guard",
            branch: "rollout-guard",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve staged migration",
            model: "Opus 4.8",
            context: Some((347_890, 9.04)),
            handle: Some("reviewer-2".to_owned()),
            age_secs: Some(52 * 60),
            compaction_count: 1,
            ..AgentRowSpec::default()
        },
        now,
    );
    rollout_reviewer.unread = true;
    let mut ci_failed = agent_row(
        AgentRowSpec {
            id: "agent:codex:ci",
            name: "codex",
            pane: "terminal_48",
            cwd: "/srv/code/query-engine/.rimz/worktrees/ci-retry",
            branch: "ci-retry",
            status: crate::agents::AgentStatus::Failed,
            phase: crate::agents::TurnPhase::Idle,
            task: "fix flaky hook replay",
            model: "GPT-5.5",
            context: Some((167_440, 4.58)),
            age_secs: Some(44 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    ci_failed.unread = true;
    let pi_paused = agent_row(
        AgentRowSpec {
            id: "agent:claude:ci-paused",
            name: "claude",
            pane: "terminal_49",
            cwd: "/srv/code/query-engine/.rimz/worktrees/ci-retry",
            branch: "ci-retry",
            status: crate::agents::AgentStatus::Paused,
            phase: crate::agents::TurnPhase::Idle,
            task: "parked mid hook-replay repair",
            model: "Opus 4.8",
            context: Some((823_560, 26.75)),
            age_secs: Some(86 * 60),
            turn_error_label: Some("API Error: Overloaded".to_owned()),
            ..AgentRowSpec::default()
        },
        now,
    );
    let architect_tokens = agent_row(
        AgentRowSpec {
            id: "agent:claude:token-budget",
            name: "claude",
            pane: "terminal_50",
            cwd: "/srv/code/query-engine/.rimz/worktrees/token-budget",
            branch: "token-budget",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "model OAuth token budget",
            model: "Opus 4.8",
            context: Some((74_330, 1.26)),
            handle: Some("architect".to_owned()),
            age_secs: Some(12 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let opencode_tokens = agent_row(
        AgentRowSpec {
            id: "agent:opencode:token-budget",
            name: "opencode",
            pane: "terminal_56",
            cwd: "/srv/code/query-engine/.rimz/worktrees/token-budget",
            branch: "token-budget",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "land budget doc example",
            model: "GPT-5.5",
            context: Some((33_210, 0.54)),
            handle: Some("developer".to_owned()),
            age_secs: Some(49 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let sre_tokens = agent_row(
        AgentRowSpec {
            id: "agent:codex:token-budget",
            name: "codex",
            pane: "terminal_57",
            cwd: "/srv/code/query-engine/.rimz/worktrees/token-budget",
            branch: "token-budget",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "wait for spend review",
            model: "GPT-5.5",
            context: None,
            handle: Some("sre".to_owned()),
            age_secs: Some(104 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    snapshot.worktree_groups = vec![
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/auth-router",
            label: "feature/auth-router",
            rows: vec![planner, coder, reviewer],
            diff_added: Some(1520),
            diff_removed: Some(470),
            commits_ahead: Some(2),
            commits_behind: Some(0),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/rollout-guard",
            label: "rollout-guard",
            rows: vec![rollout_coder, rollout_reviewer],
            diff_added: Some(1180),
            diff_removed: Some(390),
            commits_ahead: Some(2),
            commits_behind: Some(0),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Passing),
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/ci-retry",
            label: "ci-retry",
            rows: vec![ci_failed, pi_paused],
            diff_added: Some(880),
            diff_removed: Some(240),
            commits_ahead: Some(1),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Reconciling),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/token-budget",
            label: "token-budget",
            rows: vec![architect_tokens, opencode_tokens, sre_tokens],
            diff_added: Some(1420),
            diff_removed: Some(520),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Pending),
            pr_number: Some(94),
            ..WorktreeGroupSpec::default()
        },
    ]
    .into_iter()
    .map(worktree_group)
    .collect::<Vec<_>>()
    .into();
    let mut codex_panel = provider_panel(
        "codex",
        Some("0.135.0"),
        Some("pro"),
        true,
        true,
        budget_windows_timed(70, 90, 7_200, 423_360),
        spend_tally(401.0, 26_600_000, 21),
        now,
    );
    codex_panel.reset_credits = Some(crate::ResetCredits {
        count: 2,
        soonest_expiry: Some(now + std::time::Duration::from_secs(3 * 3_600)),
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    });
    codex_panel.redeem_forecast = Some(RedeemForecast::Armed);
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            true,
            budget_windows(30, 50),
            spend_tally(506.0, 38_200_000, 25),
            now,
        ),
        codex_panel,
        provider_panel(
            "pi",
            Some("0.11.4"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows(21, 34),
            spend_tally(318.0, 18_400_000, 18),
            now,
        ),
        provider_panel(
            "opencode",
            Some("0.7.2"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows(18, 32),
            spend_tally(156.0, 9_800_000, 14),
            now,
        ),
    ];
    snapshot.value_tally = Some(spend_tally(1_125.0, 76_200_000, 88).into());
    snapshot.workspace_value_tally = Some(spend_tally(1_125.0, 76_200_000, 88).into());
    snapshot.today_spend_live_usd = Some(268.0);
    snapshot.link = Some(SidebarLinkHealth {
        rtt_ms: Some(48),
        miss_pct: 2,
        tier: LinkTier::Good,
        freshness: SidebarLinkFreshness::Fresh,
        sampled_at_ms: now.as_millisecond() as u64,
    });
}

fn add_economy_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    snapshot.display_name = "abacus".to_owned();
    snapshot.project_root = Some(PathBuf::from("/srv/code/abacus"));
    snapshot.worktree_roots = vec![PathBuf::from("/srv/code/abacus")];
    snapshot.theme.style = Some(crate::config::ThemeStyle::Modern);
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let mut opencode = agent_row(
        AgentRowSpec {
            id: "agent:opencode:economy",
            name: "opencode",
            pane: "terminal_51",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "rebalance metered sessions",
            model: "GPT-5.5",
            context: Some((175_350, 7.44)),
            age_secs: Some(55),
            ..AgentRowSpec::default()
        },
        now,
    );
    opencode.unread = true;
    let mut claude = agent_row(
        AgentRowSpec {
            id: "agent:claude:economy",
            name: "claude",
            pane: "terminal_52",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Reasoning,
            task: "audit provider spend",
            model: "Opus 4.8",
            context: Some((296_430, 12.62)),
            age_secs: Some(6 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    claude.unread = true;
    let pnpm = process_row(ProcessRowSpec {
        id: "process:pnpm-serve",
        name: "pnpm serve",
        pane: "terminal_30",
        command: "pnpm serve",
        cwd: "/srv/code/query-engine",
        branch: "main",
        state: ProcessState::Busy,
        detail: Some("vite dev :5173"),
        cpu_pct: Some(12),
        rss_kb: Some(268_000),
        io_bps: Some(450 * 1_024),
        last_activity: now,
    });
    let codex = agent_row(
        AgentRowSpec {
            id: "agent:codex:economy",
            name: "codex",
            pane: "terminal_53",
            cwd: "/srv/code/query-engine/.rimz/worktrees/pricing-refresh",
            branch: "pricing-refresh",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve price snapshot",
            model: "GPT-5.5",
            context: Some((118_620, 3.29)),
            age_secs: Some(14 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut pi = agent_row(
        AgentRowSpec {
            id: "agent:pi:budget",
            name: "pi",
            pane: "terminal_54",
            cwd: "/srv/code/query-engine/.rimz/worktrees/cost-caps",
            branch: "cost-caps",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "publish budget notes",
            model: "GPT-5.5",
            context: Some((96_840, 1.74)),
            age_secs: Some(31 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    pi.unread = true;
    let codex_idle = agent_row(
        AgentRowSpec {
            id: "agent:codex:budget",
            name: "codex",
            pane: "terminal_55",
            cwd: "/srv/code/query-engine/.rimz/worktrees/cost-caps",
            branch: "cost-caps",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "hold weekly spend cap",
            model: "GPT-5.5",
            context: None,
            age_secs: Some(83 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let opencode_limit = agent_row(
        AgentRowSpec {
            id: "agent:opencode:limit",
            name: "opencode",
            handle: Some("opencode-2".to_owned()),
            pane: "terminal_56",
            cwd: "/srv/code/query-engine/.rimz/worktrees/usage-alerts",
            branch: "usage-alerts",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve burst throttle",
            model: "GPT-5.5",
            context: Some((216_700, 5.18)),
            age_secs: Some(19 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut pi_limit = agent_row(
        AgentRowSpec {
            id: "agent:claude:limit-paused",
            name: "claude",
            handle: Some("claude-2".to_owned()),
            pane: "terminal_57",
            cwd: "/srv/code/query-engine/.rimz/worktrees/usage-alerts",
            branch: "usage-alerts",
            status: crate::agents::AgentStatus::Paused,
            phase: crate::agents::TurnPhase::Idle,
            task: "staged the budget-alert fix, idling",
            model: "Opus 4.8",
            context: Some((856_120, 29.36)),
            age_secs: Some(2 * 60 * 60),
            turn_error_label: Some("API Error: rate limit exceeded".to_owned()),
            ..AgentRowSpec::default()
        },
        now,
    );
    pi_limit.unread = true;
    let claude_limit = agent_row(
        AgentRowSpec {
            id: "agent:claude:limit",
            name: "claude",
            handle: Some("claude-3".to_owned()),
            pane: "terminal_58",
            cwd: "/srv/code/query-engine/.rimz/worktrees/usage-alerts",
            branch: "usage-alerts",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "repair budget alert webhook",
            model: "Opus 4.8",
            context: Some((372_640, 8.91)),
            age_secs: Some(48 * 60),
            compacting: true,
            ..AgentRowSpec::default()
        },
        now,
    );
    let codex_credit = agent_row(
        AgentRowSpec {
            id: "agent:codex:credits",
            name: "codex",
            pane: "terminal_59",
            cwd: "/srv/code/query-engine/.rimz/worktrees/credit-store",
            branch: "credit-store",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "fold extra-credit API",
            model: "GPT-5.5",
            context: Some((158_930, 2.67)),
            age_secs: Some(7 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let opencode_credit = agent_row(
        AgentRowSpec {
            id: "agent:opencode:credits",
            name: "opencode",
            pane: "terminal_60",
            cwd: "/srv/code/query-engine/.rimz/worktrees/credit-store",
            branch: "credit-store",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "land credit store docs",
            model: "GPT-5.5",
            context: Some((29_250, 0.42)),
            age_secs: Some(55 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut claude_credit = agent_row(
        AgentRowSpec {
            id: "agent:claude:credits",
            name: "claude",
            pane: "terminal_66",
            cwd: "/srv/code/query-engine/.rimz/worktrees/credit-store",
            branch: "credit-store",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "summarize metered tradeoffs",
            model: "Opus 4.8",
            context: Some((165_880, 4.08)),
            age_secs: Some(71 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    claude_credit.unread = true;
    let pi_credit_idle = agent_row(
        AgentRowSpec {
            id: "agent:pi:credits",
            name: "pi",
            pane: "terminal_67",
            cwd: "/srv/code/query-engine/.rimz/worktrees/credit-store",
            branch: "credit-store",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "watch credit refill",
            model: "GPT-5.5",
            context: None,
            age_secs: Some(3 * 60 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    snapshot.worktree_groups = vec![
        WorktreeGroupSpec {
            key: "/srv/code/query-engine",
            label: crate::ids::LaneName::TRUNK,
            branch: Some("provider-store"),
            root_lane: true,
            rows: vec![opencode, claude, pnpm],
            diff_added: Some(1580),
            diff_removed: Some(520),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Passing),
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/pricing-refresh",
            label: "pricing-refresh",
            rows: vec![codex],
            diff_added: Some(700),
            diff_removed: Some(210),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/cost-caps",
            label: "cost-caps",
            rows: vec![pi, codex_idle],
            diff_added: Some(1120),
            diff_removed: Some(360),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Pending),
            pr_number: Some(94),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/usage-alerts",
            label: "usage-alerts",
            rows: vec![opencode_limit, pi_limit, claude_limit],
            diff_added: Some(1980),
            diff_removed: Some(740),
            commits_ahead: Some(2),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/credit-store",
            label: "credit-store",
            rows: vec![codex_credit, opencode_credit, claude_credit, pi_credit_idle],
            diff_added: Some(0),
            diff_removed: Some(0),
            commits_ahead: Some(0),
            commits_behind: Some(0),
            clean: Some(true),
            landed: Some(true),
            trunk_sync: Some(WorktreeTrunkSync::Merged),
            pr_state: Some(WorktreePrState::Merged),
            ci: None,
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
    ]
    .into_iter()
    .map(worktree_group)
    .collect::<Vec<_>>()
    .into();
    let mut codex_panel = provider_panel(
        "codex",
        Some("0.135.0"),
        Some("pro"),
        true,
        true,
        budget_windows_timed(15, 47, 4 * 60 * 60 + 30 * 60, 6 * 24 * 60 * 60),
        spend_tally(447.0, 32_200_000, 26),
        now,
    );
    codex_panel.extra_credits = Some(crate::ExtraCredits::known(
        Some(12.0),
        Some(38.0),
        Some(50.0),
    ));
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            true,
            budget_windows(18, 26),
            spend_tally(682.0, 44_600_000, 31),
            now,
        ),
        codex_panel,
        provider_panel(
            "pi",
            Some("0.11.4"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows_timed(100, 100, 60 * 60, 3 * 24 * 60 * 60),
            spend_tally(219.0, 13_200_000, 12),
            now,
        ),
        provider_panel(
            "opencode",
            Some("0.7.2"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows_timed(100, 100, 7_200, 345_600),
            spend_tally(516.0, 28_400_000, 29),
            now,
        ),
    ];
    snapshot.value_tally = Some(spend_tally(1_780.0, 118_000_000, 108).into());
    snapshot.workspace_value_tally = Some(spend_tally(1_416.0, 88_400_000, 83).into());
    snapshot.today_spend_live_usd = Some(486.0);
}

fn add_redeem_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    // One stacked block per reset-credit marker state, so a frame shows each.
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Never;
    let block = |kind, forecast, count, expiry_hours: u64| {
        let mut panel = provider_panel(
            kind,
            Some(if kind == "codex" {
                "0.135.0"
            } else {
                "2.1.158"
            }),
            Some(if kind == "codex" { "pro" } else { "max" }),
            true,
            false,
            Vec::new(),
            spend_tally(12.0, 640_000, 2),
            now,
        );
        let expiry = now + std::time::Duration::from_secs(expiry_hours * 3_600);
        // Claude's marker judges the selected grant alone; Codex reports none.
        let grants = if kind == "codex" {
            Vec::new()
        } else {
            vec![crate::agents::ResetGrant {
                count,
                expiry: Some(expiry),
                clears: vec!["five_hour".to_owned(), "seven_day".to_owned()],
                selected: true,
                usable_now: true,
                ..Default::default()
            }]
        };
        panel.reset_credits = Some(crate::ResetCredits {
            count,
            soonest_expiry: Some(expiry),
            expiries: Vec::new(),
            effect: if kind == "codex" {
                crate::agents::RedeemEffect::RestartsWindow
            } else {
                crate::agents::RedeemEffect::KeepsSchedule
            },
            grants,
        });
        panel.redeem_forecast = Some(forecast);
        panel
    };
    snapshot.providers = vec![
        block("codex", RedeemForecast::Armed, 2, 23 * 24),
        block("codex", RedeemForecast::Holding, 2, 2 * 24),
        block("claude", RedeemForecast::Manual, 2, 23 * 24),
        block("claude", RedeemForecast::Soon, 2, 3 * 24),
        block("claude", RedeemForecast::Now, 3, 20),
        block("claude", RedeemForecast::NowWaiting, 1, 5),
    ];
}

fn add_reach_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    snapshot.display_name = "farlink".to_owned();
    snapshot.project_root = Some(PathBuf::from("/srv/code/farlink"));
    snapshot.worktree_roots = vec![PathBuf::from("/srv/code/farlink")];
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    let mut claude = agent_row(
        AgentRowSpec {
            id: "agent:claude:reach",
            name: "claude",
            pane: "terminal_61",
            cwd: "/srv/code/query-engine",
            branch: "main",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "verify remote attach",
            model: "Opus 4.8",
            context: Some((333_710, 13.56)),
            age_secs: Some(35),
            compaction_count: 2,
            ..AgentRowSpec::default()
        },
        now,
    );
    claude.unread = true;
    let mut codex = agent_row(
        AgentRowSpec {
            id: "agent:codex:reach",
            name: "codex",
            pane: "terminal_62",
            cwd: "/srv/code/query-engine/.rimz/worktrees/remote-link",
            branch: "remote-link",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve SSH link retry",
            model: "GPT-5.5",
            context: Some((153_560, 3.71)),
            age_secs: Some(11 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    codex.unread = true;
    let pi = agent_row(
        AgentRowSpec {
            id: "agent:pi:reach",
            name: "pi",
            pane: "terminal_63",
            cwd: "/srv/code/query-engine/.rimz/worktrees/remote-link",
            branch: "remote-link",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Reasoning,
            task: "trace ControlMaster jitter",
            model: "GPT-5.5",
            context: Some((185_910, 4.44)),
            age_secs: Some(19 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut opencode = agent_row(
        AgentRowSpec {
            id: "agent:opencode:edge-cache",
            name: "opencode",
            pane: "terminal_67",
            cwd: "/srv/code/query-engine/.rimz/worktrees/edge-cache",
            branch: "edge-cache",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "land offline cache probe",
            model: "GPT-5.5",
            context: Some((61_170, 0.91)),
            age_secs: Some(46 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    opencode.unread = true;
    let claude_idle = agent_row(
        AgentRowSpec {
            id: "agent:claude:edge-cache",
            name: "claude",
            pane: "terminal_68",
            cwd: "/srv/code/query-engine/.rimz/worktrees/edge-cache",
            branch: "edge-cache",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "wait for laptop reconnect",
            model: "Opus 4.8",
            context: None,
            age_secs: Some(94 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let pi_netcheck = agent_row(
        AgentRowSpec {
            id: "agent:pi:netcheck",
            name: "pi",
            pane: "terminal_64",
            cwd: "/srv/code/query-engine/.rimz/worktrees/network-check",
            branch: "network-check",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "debug jump-host DNS",
            model: "GPT-5.5",
            context: Some((251_620, 6.24)),
            age_secs: Some(51 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let claude_netcheck_paused = agent_row(
        AgentRowSpec {
            id: "agent:claude:netcheck-paused",
            name: "claude",
            handle: Some("claude-2".to_owned()),
            pane: "terminal_65",
            cwd: "/srv/code/query-engine/.rimz/worktrees/network-check",
            branch: "network-check",
            status: crate::agents::AgentStatus::Paused,
            phase: crate::agents::TurnPhase::Idle,
            task: "halfway through the jump-host DNS fix",
            model: "Opus 4.8",
            context: Some((414_390, 10.76)),
            age_secs: Some(73 * 60),
            turn_error_label: Some("API Error: rate limit exceeded".to_owned()),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut claude_netcheck = agent_row(
        AgentRowSpec {
            id: "agent:claude:netcheck",
            name: "claude",
            handle: Some("claude-3".to_owned()),
            pane: "terminal_66",
            cwd: "/srv/code/query-engine/.rimz/worktrees/network-check",
            branch: "network-check",
            status: crate::agents::AgentStatus::Waiting,
            phase: crate::agents::TurnPhase::Idle,
            task: "approve firewall rule change",
            model: "Opus 4.8",
            context: Some((236_510, 6.88)),
            age_secs: Some(24 * 60),
            sub_agents: Some(default_sub_agents("claude", now)),
            ..AgentRowSpec::default()
        },
        now,
    );
    claude_netcheck.unread = true;
    let codex_web = agent_row(
        AgentRowSpec {
            id: "agent:codex:web",
            name: "codex",
            pane: "terminal_69",
            cwd: "/srv/code/query-engine/.rimz/worktrees/browser-reach",
            branch: "browser-reach",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Acting,
            task: "exercise browser handoff",
            model: "GPT-5.5",
            context: Some((129_080, 2.36)),
            age_secs: Some(8 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let mut pi_web = agent_row(
        AgentRowSpec {
            id: "agent:pi:web",
            name: "pi",
            pane: "terminal_70",
            cwd: "/srv/code/query-engine/.rimz/worktrees/browser-reach",
            branch: "browser-reach",
            status: crate::agents::AgentStatus::Success,
            phase: crate::agents::TurnPhase::Idle,
            task: "document OAuth browser path",
            model: "GPT-5.5",
            context: Some((50_190, 0.73)),
            age_secs: Some(64 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    pi_web.unread = true;
    let opencode_stats = agent_row(
        AgentRowSpec {
            id: "agent:opencode:stats",
            name: "opencode",
            pane: "terminal_71",
            cwd: "/srv/code/query-engine/.rimz/worktrees/stats-relay",
            branch: "stats-relay",
            status: crate::agents::AgentStatus::Running,
            phase: crate::agents::TurnPhase::Reasoning,
            task: "profile stats relay latency",
            model: "GPT-5.5",
            context: Some((85_470, 1.58)),
            age_secs: Some(13 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    let claude_stats_idle = agent_row(
        AgentRowSpec {
            id: "agent:claude:stats",
            name: "claude",
            pane: "terminal_72",
            cwd: "/srv/code/query-engine/.rimz/worktrees/stats-relay",
            branch: "stats-relay",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "hold remote stats notes",
            model: "Opus 4.8",
            context: None,
            age_secs: Some(2 * 60 * 60),
            ..AgentRowSpec::default()
        },
        now,
    );
    snapshot.worktree_groups = vec![
        WorktreeGroupSpec {
            key: "/srv/code/query-engine",
            label: crate::ids::LaneName::TRUNK,
            branch: Some("main"),
            root_lane: true,
            rows: vec![claude],
            diff_added: Some(720),
            diff_removed: Some(160),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/remote-link",
            label: "remote-link",
            rows: vec![codex, pi],
            diff_added: Some(1240),
            diff_removed: Some(380),
            commits_ahead: Some(1),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/edge-cache",
            label: "edge-cache",
            rows: vec![opencode, claude_idle],
            diff_added: Some(560),
            diff_removed: Some(140),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            pr_state: Some(WorktreePrState::Open),
            ci: Some(WorktreeCi::Passing),
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/network-check",
            label: "network-check",
            rows: vec![pi_netcheck, claude_netcheck_paused, claude_netcheck],
            diff_added: Some(1680),
            diff_removed: Some(610),
            commits_ahead: Some(1),
            commits_behind: Some(1),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/browser-reach",
            label: "browser-reach",
            rows: vec![codex_web, pi_web],
            diff_added: Some(940),
            diff_removed: Some(280),
            commits_ahead: Some(1),
            commits_behind: Some(0),
            trunk_sync: Some(WorktreeTrunkSync::Diverged),
            pr_state: Some(WorktreePrState::Closed),
            pr_number: Some(91),
            ..WorktreeGroupSpec::default()
        },
        WorktreeGroupSpec {
            key: "/srv/code/query-engine/.rimz/worktrees/stats-relay",
            label: "stats-relay",
            rows: vec![opencode_stats, claude_stats_idle],
            diff_added: Some(0),
            diff_removed: Some(0),
            commits_ahead: Some(0),
            commits_behind: Some(0),
            clean: Some(true),
            trunk_sync: Some(WorktreeTrunkSync::Pristine),
            ..WorktreeGroupSpec::default()
        },
    ]
    .into_iter()
    .map(worktree_group)
    .collect::<Vec<_>>()
    .into();
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            true,
            budget_windows(29, 45),
            spend_tally(438.0, 28_800_000, 22),
            now,
        ),
        provider_panel(
            "codex",
            Some("0.135.0"),
            Some("pro"),
            true,
            true,
            budget_windows(36, 54),
            spend_tally(286.0, 19_100_000, 16),
            now,
        ),
        provider_panel(
            "pi",
            Some("0.11.4"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows_timed(100, 76, 10_800, 172_800),
            spend_tally(144.0, 8_900_000, 9),
            now,
        ),
        provider_panel(
            "opencode",
            Some("0.7.2"),
            Some("OpenAI OAuth"),
            true,
            false,
            budget_windows(12, 21),
            spend_tally(112.0, 7_200_000, 8),
            now,
        ),
    ];
    snapshot.value_tally = Some(spend_tally(980.0, 63_800_000, 84).into());
    snapshot.workspace_value_tally = Some(spend_tally(724.0, 41_100_000, 64).into());
    snapshot.today_spend_live_usd = Some(204.0);
}

struct AgentRowSpec<'a> {
    id: &'a str,
    name: &'a str,
    pane: &'a str,
    cwd: &'a str,
    branch: &'a str,
    status: crate::agents::AgentStatus,
    phase: crate::agents::TurnPhase,
    task: &'a str,
    model: &'a str,
    /// Live context-window tokens for the bar/breakdown and cumulative session
    /// cost in USD. Fill is a snapshot; cost is independent lifetime spend.
    context: Option<(u64, f64)>,
    handle: Option<String>,
    launch_group: Option<String>,
    launch_ordinal: Option<u32>,
    sub_agents: Option<Vec<SidebarSubAgent>>,
    age_secs: Option<i64>,
    account_sub_provider: Option<&'static str>,
    turn_error_label: Option<String>,
    compacting: bool,
    compaction_count: u32,
}

impl Default for AgentRowSpec<'_> {
    fn default() -> Self {
        Self {
            id: "",
            name: "",
            pane: "",
            cwd: "",
            branch: "",
            status: crate::agents::AgentStatus::Idle,
            phase: crate::agents::TurnPhase::Idle,
            task: "",
            model: "",
            context: None,
            handle: None,
            launch_group: None,
            launch_ordinal: None,
            sub_agents: None,
            age_secs: None,
            account_sub_provider: None,
            turn_error_label: None,
            compacting: false,
            compaction_count: 0,
        }
    }
}

fn agent_row(spec: AgentRowSpec<'_>, now: jiff::Timestamp) -> SidebarRow {
    let is_idle = spec.status == crate::agents::AgentStatus::Idle;
    let (context_pct, context_window, total_tokens, cost_usd) = if is_idle {
        (None, None, None, None)
    } else {
        spec.context
            .map_or((None, None, None, None), |(total, cost)| {
                let window = context_window_for_kind(spec.name);
                let used = total.min(window - 1);
                let pct = used.saturating_mul(100).div_euclid(window).min(100) as u8;
                (Some(pct), Some(window), Some(used), Some(cost))
            })
    };
    let activity_at = spec.age_secs.map_or(now, |secs| {
        now - std::time::Duration::from_secs(secs.max(0) as u64)
    });
    let account_sub_provider = spec
        .account_sub_provider
        .or_else(|| openai_sub_provider(spec.name));
    // Cache-heavy, realistic split: the first three fields sum to the window fill,
    // with cache_read taking the remainder for an exact sum; output rides separately
    // and lands in the window next turn. Fresh input is a small slice of the cached
    // context. Only Claude reports explicit cache-creation tokens — GPT/Codex caching
    // is implicit, so those cards carry none.
    let split = total_tokens.map(|tokens| {
        let fresh_input = tokens / 25;
        let cache_write = if spec.name == "claude" {
            tokens / 10
        } else {
            0
        };
        let cache_read = tokens - cache_write - fresh_input;
        let output = tokens / 8;
        (cache_read, cache_write, fresh_input, output)
    });
    let mut usage = split
        .and_then(|(cache_read, cache_write, fresh_input, output)| {
            crate::agents::context::reading::CallSplit::new(
                Some(fresh_input),
                Some(cache_write),
                Some(cache_read),
                Some(output),
            )
        })
        .map(|call| {
            crate::agents::AgentUsageSummary::from_reading(
                crate::agents::context::reading::ContextReading::from_call(call, now),
            )
        })
        .unwrap_or_default();
    usage.context_window = context_window;
    let mut card = AgentCard {
        status: spec.status,
        phase: spec.phase,
        task: (!is_idle).then(|| spec.task.to_owned()),
        model: Some(spec.model.to_owned()),
        effort: Some("xhigh".to_owned()),
        handle: spec.handle,
        team: None,
        launch_group: spec.launch_group,
        launch_ordinal: spec.launch_ordinal,

        usage,
        context_severity: context_pct.map(|pct| {
            crate::agents::ContextSeverity::classify(
                pct,
                total_tokens,
                &crate::config::ContextMeterConfig::default(),
            )
        }),
        registered_at: Some(activity_at),
        compacting: spec.compacting,
        compaction_count: spec.compaction_count,
        ..AgentCard::default()
    };
    if !is_idle && (cost_usd.is_some() || account_sub_provider.is_some()) {
        card.context = Some(agent_context(
            spec.name,
            now,
            cost_usd,
            account_sub_provider,
        ));
    }
    card.turn_error_label = spec.turn_error_label.or_else(|| {
        (spec.status == crate::agents::AgentStatus::Failed).then(|| "API error".to_owned())
    });
    match spec.sub_agents {
        Some(sub_agents) => card.sub_agents = sub_agents,
        None if spec.status == crate::agents::AgentStatus::Running => {
            card.sub_agents = default_sub_agents(spec.name, now);
        }
        None => {}
    }

    SidebarRow {
        checkout: None,
        id: spec.id.to_owned(),
        name: spec.name.to_owned(),
        pane: Some(pane_ref(
            spec.pane,
            spec.name,
            spec.cwd,
            spec.status.is_attention(),
        )),
        worktree_path: Some(spec.cwd.to_owned()),
        worktree_branch: Some(spec.branch.to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: activity_at,
        card: RowCard::Agent(std::sync::Arc::new(card)),
    }
}

fn context_window_for_kind(kind: &str) -> u64 {
    if kind == "claude" { 1_000_000 } else { 272_000 }
}

fn openai_sub_provider(kind: &str) -> Option<&'static str> {
    matches!(kind, "pi" | "opencode").then_some("openai")
}

fn agent_context(
    source: &str,
    now: jiff::Timestamp,
    cost_usd: Option<f64>,
    sub_provider: Option<&str>,
) -> crate::agents::AgentContext {
    crate::agents::AgentContext {
        cost: cost_usd.map(|usd| crate::agents::AgentCost {
            total_cost_usd: Some(usd),
            ..crate::agents::AgentCost::default()
        }),
        account: sub_provider.map(|provider| crate::agents::AgentAccount {
            sub_provider: Some(provider.to_owned()),
            plan: Some("OpenAI OAuth".to_owned()),
            metered: Some(false),
            ..crate::agents::AgentAccount::default()
        }),
        ..crate::agents::AgentContext::new(source, now)
    }
}

fn default_sub_agents(kind: &str, now: jiff::Timestamp) -> Vec<SidebarSubAgent> {
    vec![
        sub_agent(
            SubAgentSpec {
                id: "child:explore",
                kind,
                name: "Explore",
                status: crate::agents::AgentStatus::Success,
                phase: crate::agents::TurnPhase::Idle,
                task: Some("check unsafe edges"),
                model: Some("Haiku"),
                description: Some("audit auth watcher changes"),
                tokens: Some(SubAgentTokens::Total(22_400)),
                context_window: None,
                cost_usd: (kind == "claude").then_some(0.34),
                elapsed_secs: Some(320),
                quiet_secs: 0,
            },
            now,
        ),
        sub_agent(
            SubAgentSpec {
                id: "child:plan",
                kind,
                name: "Plan",
                status: crate::agents::AgentStatus::Running,
                phase: crate::agents::TurnPhase::Reasoning,
                task: Some("run focused nextest"),
                model: Some("Haiku"),
                description: None,
                tokens: Some(SubAgentTokens::Window(18_900)),
                context_window: None,
                cost_usd: (kind == "claude").then_some(0.12),
                elapsed_secs: Some(180),
                quiet_secs: 0,
            },
            now,
        ),
    ]
}

struct SubAgentSpec<'a> {
    id: &'a str,
    kind: &'a str,
    name: &'a str,
    status: crate::agents::AgentStatus,
    phase: crate::agents::TurnPhase,
    task: Option<&'a str>,
    model: Option<&'a str>,
    description: Option<&'a str>,
    tokens: Option<SubAgentTokens>,
    context_window: Option<u64>,
    cost_usd: Option<f64>,
    elapsed_secs: Option<i64>,
    quiet_secs: u64,
}

fn sub_agent(spec: SubAgentSpec<'_>, now: jiff::Timestamp) -> SidebarSubAgent {
    let last_activity = now - std::time::Duration::from_secs(spec.quiet_secs);
    let until = if spec.status == crate::agents::AgentStatus::Running {
        now
    } else {
        last_activity
    };
    let registered_at = spec.elapsed_secs.map_or(now, |secs| {
        until - std::time::Duration::from_secs(secs.max(0) as u64)
    });
    SidebarSubAgent {
        pane: None,
        first_prompt: None,
        finished_at: None,
        turn_error_label: None,
        id: spec.id.to_owned(),
        kind: crate::ids::AgentKind::new_unchecked(spec.kind),
        name: spec.name.to_owned(),
        petname: None,
        provider_native: true,
        outcome: None,
        fast: false,
        stalled: false,
        compacting: false,
        prior_turn: false,
        reopenable: false,
        status: spec.status,
        phase: spec.phase,
        task: spec.task.map(ToOwned::to_owned),
        profile: None,
        lane: None,
        model: spec.model.map(ToOwned::to_owned),
        effort: Some("xhigh".to_owned()),
        description: spec.description.map(ToOwned::to_owned),
        tokens: spec.tokens,
        context_window: spec.context_window,
        compaction_count: 0,
        cost_usd: spec.cost_usd,
        elapsed_secs: spec.elapsed_secs,
        started_at: Some(registered_at),
        rested_at: None,
        last_activity,
        quiet_since: None,
        registered_at: Some(registered_at),
    }
}

fn pane_ref(raw: &str, command: &str, cwd: &str, focused: bool) -> crate::pane::PaneRef {
    let _ = focused;
    crate::pane::PaneRef {
        pane_id: crate::PaneId::from_parts(crate::MuxName::Zellij, raw),
        session_name: "rimz-fixture".to_owned(),
        view_id: Some("tab_0".to_owned()),
        view_kind: Some(crate::ViewKind::Tab),
        view_name: Some("main".to_owned()),
        title: None,
        is_floating: false,
        command: Some(command.to_owned()),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: Some(cwd.to_owned()),
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

fn with_overflow(
    mut rows: Vec<SidebarRow>,
    hidden: usize,
    now: jiff::Timestamp,
) -> Vec<SidebarRow> {
    let visible = crate::sidebar_pane::view::capped_visible_rows(&rows, None).len();
    let base_hidden = rows.len().saturating_sub(visible);
    let fillers_kept = crate::sidebar_pane::view::WORKTREE_ROW_CAP.saturating_sub(visible);
    let filler_count = hidden.saturating_sub(base_hidden) + fillers_kept;
    let path = rows
        .first()
        .and_then(|row| row.worktree_path.clone())
        .unwrap_or_else(|| "/srv/code/query-engine".to_owned());
    let branch = rows
        .first()
        .and_then(|row| row.worktree_branch.clone())
        .unwrap_or_else(|| "main".to_owned());
    let seed = rows
        .first()
        .map(|row| {
            row.id
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
                .collect::<String>()
        })
        .unwrap_or_else(|| "group".to_owned());
    rows.extend((0..filler_count).map(|index| {
        let mut row = agent_row(
            AgentRowSpec {
                id: &format!("agent:fixture-overflow:{seed}:{index}"),
                name: "codex",
                pane: &format!("overflow_{seed}_{index}"),
                cwd: &path,
                branch: &branch,
                status: crate::agents::AgentStatus::Idle,
                phase: crate::agents::TurnPhase::Idle,
                task: "queued background follow-up",
                model: "GPT-5.1-Codex",
                context: None,
                age_secs: Some(24 * 60 * 60 + i64::try_from(index).unwrap_or_default()),
                ..AgentRowSpec::default()
            },
            now,
        );
        row.inactive = true;
        row.archived = true;
        row
    }));
    rows
}

fn move_fixture_overflow_to_tail(rows: &mut Vec<SidebarRow>) {
    let mut overflow = Vec::new();
    let mut visible = Vec::new();
    for row in std::mem::take(rows) {
        if row.id.starts_with("agent:fixture-overflow:") {
            overflow.push(row);
        } else {
            visible.push(row);
        }
    }
    visible.extend(overflow);
    *rows = visible;
}

pub(super) fn status_counts_from_rows(rows: &[SidebarRow]) -> Vec<SidebarStatusCount> {
    [
        crate::agents::AgentStatus::Waiting,
        crate::agents::AgentStatus::Failed,
        crate::agents::AgentStatus::Paused,
        crate::agents::AgentStatus::Success,
        crate::agents::AgentStatus::Running,
        crate::agents::AgentStatus::Sleeping,
        crate::agents::AgentStatus::Idle,
    ]
    .into_iter()
    .filter_map(|status| {
        let count = rows
            .iter()
            .filter(|row| row.attention_status() == Some(status))
            .count();
        (count > 0).then_some(SidebarStatusCount { status, count })
    })
    .collect::<Vec<_>>()
}

fn add_dashboard_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            false,
            budget_windows_timed(
                34,
                48,
                2 * 3_600 + 20 * 60 + 45,
                2 * 86_400 + 14 * 3_600 + 45,
            ),
            spend_tally(6.84, 498_000, 4),
            now,
        ),
        provider_panel(
            "codex",
            Some("0.135.0"),
            Some("pro"),
            true,
            false,
            budget_windows_timed(
                52,
                68,
                3 * 3_600 + 15 * 60 + 45,
                3 * 86_400 + 8 * 3_600 + 45,
            ),
            spend_tally(3.24, 214_000, 5),
            now,
        ),
    ];
    snapshot.value_tally = Some(spend_tally(10.08, 712_000, 9).into());
    snapshot.workspace_value_tally = Some(spend_tally(10.08, 712_000, 9).into());
    snapshot.today_spend_live_usd = Some(10.08);
}

fn add_provider_fixture(snapshot: &mut SidebarSnapshot, now: jiff::Timestamp) {
    // Claude must win the real sort so its provider sub-cap tick stays visible.
    for row in std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut snapshot.worktree_groups)[0].rows,
    ) {
        if row.name == "claude" {
            apply_verb(
                row,
                &Verb::Asks("Allow the auth watcher write?".to_owned()),
                now,
            );
        }
        if row.name == "codex" && row.status() == Some(crate::agents::AgentStatus::Waiting) {
            apply_verb(row, &Verb::Answered, now);
        }
    }
    snapshot.theme.display.provider_tabs = crate::config::ProviderTabsMode::Always;
    snapshot.providers = vec![
        provider_panel(
            "claude",
            Some("2.1.158"),
            Some("max"),
            true,
            true,
            budget_windows(25, 37),
            spend_tally(6.84, 498_000, 4),
            now,
        ),
        provider_panel(
            "codex",
            Some("0.135.0"),
            Some("pro"),
            false,
            false,
            Vec::new(),
            spend_tally(3.24, 214_000, 5),
            now,
        ),
    ];
    let weekly_reset = snapshot.providers[0].windows[1].resets_at;
    snapshot.providers[0]
        .windows
        .push(crate::agents::RateLimitWindow {
            scope: Some(crate::agents::RateLimitWindowScope {
                id: "model:fable".to_owned(),
                label: "Fable".to_owned(),
            }),
            used_percentage: Some(58),
            resets_at: weekly_reset,
            duration_mins: Some(10080),
            source: crate::agents::context::WindowSource::Authoritative,
            ..Default::default()
        });
}

#[allow(clippy::too_many_arguments)]
fn provider_panel(
    kind: &str,
    version: Option<&str>,
    plan: Option<&str>,
    metered: bool,
    remote_control: bool,
    windows: Vec<ProviderWindowFixture>,
    spending: crate::SpendTally,
    now: jiff::Timestamp,
) -> SidebarProviderPanel {
    let windows = windows
        .into_iter()
        .map(|window| crate::agents::RateLimitWindow {
            used_percentage: Some(window.used),
            resets_at: Some(now + std::time::Duration::from_secs(window.resets_in_secs)),
            duration_mins: Some(window.duration_mins),
            ..Default::default()
        })
        .collect();
    let emblem = crate::agents::emblem_for(kind);
    let identity = crate::theme::resolve_provider_identity(kind, &Default::default());
    let product_name = identity.product_name;
    let color = identity.brand.indexed();
    let color_rgb = match identity.brand {
        crate::theme::BrandColor::Brand { rgb, .. } => Some(rgb),
        crate::theme::BrandColor::Rgb(red, green, blue) => Some((red, green, blue)),
        _ => None,
    };
    SidebarProviderPanel {
        account: Default::default(),
        kind: kind.to_owned(),
        sub_provider: None,
        account_scope: Default::default(),
        entitlement: Default::default(),
        account_key: None,
        product_name,
        art: emblem.lines,
        art_tints: emblem.tints,
        color,
        color_rgb,
        color_role: None,
        version: version.map(ToOwned::to_owned),
        plan: plan.map(|tier| crate::store::snapshot::ProviderPlan {
            tier: tier.to_owned(),
            name: None,
        }),
        metered,
        undecided: false,
        logged_in: false,
        alternates: Vec::new(),
        remote_control: if remote_control {
            RemoteControlBadge::Healthy
        } else {
            RemoteControlBadge::Hidden
        },
        active_sessions: spending.headline.sessions,
        spending: Some(spending.into()),
        day_budget: None,
        month_budget: None,
        extra_credits: matches!(kind, "pi" | "opencode").then_some(crate::ExtraCredits::Disabled),
        reset_credits: None,
        balance: None,
        redeem_forecast: None,
        window_placeholders: Vec::new(),
        windows,
    }
}

#[derive(Clone, Copy)]
struct ProviderWindowFixture {
    used: u8,
    duration_mins: u32,
    resets_in_secs: u64,
}

fn budget_windows(short_used: u8, long_used: u8) -> Vec<ProviderWindowFixture> {
    budget_windows_timed(short_used, long_used, 2 * 60 * 60, 2 * 24 * 60 * 60)
}

fn budget_windows_timed(
    short_used: u8,
    long_used: u8,
    short_resets_in_secs: u64,
    long_resets_in_secs: u64,
) -> Vec<ProviderWindowFixture> {
    vec![
        ProviderWindowFixture {
            used: short_used,
            duration_mins: 300,
            resets_in_secs: short_resets_in_secs,
        },
        ProviderWindowFixture {
            used: long_used,
            duration_mins: 7 * 24 * 60,
            resets_in_secs: long_resets_in_secs,
        },
    ]
}

fn spend_tally(usd: f64, tokens: u64, sessions: u32) -> crate::SpendTally {
    let window = |scale: f64| {
        let tokens = (tokens as f64 * scale) as u64;
        let sessions = ((sessions as f64 * scale).round() as u32).max(1);
        crate::SpendWindow {
            usd: usd * scale,
            tokens,
            input: tokens * 7 / 10,
            output: tokens * 2 / 10,
            cache_write: tokens / 20,
            cache_read: tokens / 10,
            sessions,
            ..Default::default()
        }
    };
    crate::SpendTally {
        headline: window(1.0),
        week: window(2.8),
        month: window(11.2),
        year: window(36.4),
        ..Default::default()
    }
}

pub(super) fn scenario_agent(spec: &AgentSpec, ordinal: u64, now: jiff::Timestamp) -> SidebarRow {
    let pane = format!("terminal_{ordinal}");
    let id = format!("scenario:{}", spec.handle);
    let branch = if spec.group == crate::ids::LaneName::TRUNK {
        "main"
    } else {
        spec.group.trim_start_matches('#')
    };
    let mut row = agent_row(
        AgentRowSpec {
            id: &id,
            name: spec.kind.as_str(),
            pane: &pane,
            cwd: "/srv/code/query-engine",
            branch,
            handle: Some(spec.handle.clone()),
            sub_agents: Some(Vec::new()),
            ..AgentRowSpec::default()
        },
        now,
    );
    row.channel = spec.group.strip_prefix('#').map(ToOwned::to_owned);
    row
}

pub(super) fn scenario_group(key: &str) -> SidebarWorktreeGroup {
    let mut group = worktree_group(WorktreeGroupSpec::default());
    group.key = key.to_owned();
    group.label = key.trim_start_matches('#').to_owned();
    if key == crate::ids::LaneName::TRUNK {
        group.root_lane = true;
        group.branch = Some("main".to_owned());
    } else if key.starts_with('#') {
        group.kind = SidebarWorktreeKind::Channel;
        group.clean = None;
        group.landed = None;
        group.trunk = None;
    }
    group
}

fn derived_window_for_percent(tokens: u64, pct: u8) -> Option<u64> {
    if tokens == 0 || pct == 0 {
        return None;
    }
    let scaled = u128::from(tokens) * 100;
    let window = u64::try_from(scaled / u128::from(pct))
        .ok()
        .filter(|&window| window > 0)?;
    let achieved = (scaled / u128::from(window)).min(100) as u8;
    (achieved == pct).then_some(window)
}

pub(super) fn apply_verb(row: &mut SidebarRow, verb: &Verb, now: jiff::Timestamp) {
    use crate::agents::{AgentStatus, PendingWait, PendingWaitTrigger, TurnPhase};
    if !matches!(verb, Verb::Set(_)) {
        row.last_activity = now;
    }
    let kind = row.name.clone();
    let Some(card) = row.as_agent_mut() else {
        return;
    };
    if let Verb::Set(field) = verb {
        match field {
            Field::Context(pct) => {
                let existing_tokens = card
                    .usage
                    .reading()
                    .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens);
                if let Some(window) =
                    existing_tokens.and_then(|tokens| derived_window_for_percent(tokens, *pct))
                {
                    card.usage.context_window = Some(window);
                } else {
                    card.usage.context_window = Some(context_window_for_kind(&kind));
                    if let Some(occupancy) =
                        crate::agents::context::reading::Occupancy::percent(f64::from(*pct))
                    {
                        card.usage.write_reading(
                            crate::agents::context::reading::ContextReading::occupancy_only(
                                occupancy,
                                crate::agents::context::reading::OccupancyMeasure::ProviderFigure,
                                now,
                            ),
                        );
                    }
                }
                let fill_tokens = card
                    .context_fill()
                    .and_then(crate::agents::context::reading::ContextFill::tokens);
                card.context_severity = Some(crate::agents::ContextSeverity::classify(
                    *pct,
                    fill_tokens,
                    &Default::default(),
                ));
            }
            Field::Tokens(tokens) => {
                use crate::agents::context::reading::{
                    ContextReading, Occupancy, OccupancyMeasure,
                };
                let existing = card.usage.reading();
                if let Some(pct) = existing
                    .and_then(ContextReading::occupancy_percent)
                    .filter(|pct| *pct > 0.0)
                    && *tokens > 0
                {
                    card.usage.context_window = derived_window_for_percent(*tokens, pct as u8)
                        .or_else(|| Some(((*tokens as f64) * 100.0 / pct).floor() as u64));
                }
                let occupancy = Occupancy::tokens(*tokens);
                let reading = match existing.and_then(ContextReading::call) {
                    Some(call) if *tokens > 0 => {
                        ContextReading::provider_and_call(occupancy, call, now)
                    }
                    _ => ContextReading::occupancy_only(
                        occupancy,
                        OccupancyMeasure::ProviderFigure,
                        now,
                    ),
                };
                card.usage.write_reading(reading);
                if let Some(fill) = card.context_fill()
                    && let Some(pct) = fill.display_percent()
                {
                    card.context_severity = Some(crate::agents::ContextSeverity::classify(
                        pct,
                        fill.tokens(),
                        &Default::default(),
                    ));
                }
            }
            Field::Call(call) => {
                use crate::agents::context::reading::{ContextReading, Occupancy, ReadingBody};
                let reading = match card.usage.reading() {
                    Some(existing)
                        if matches!(
                            existing.body(),
                            ReadingBody::OccupancyOnly { .. } | ReadingBody::ProviderAndCall { .. }
                        ) =>
                    {
                        if let Some(tokens) =
                            existing.occupancy_tokens().filter(|tokens| *tokens > 0)
                        {
                            ContextReading::provider_and_call(Occupancy::tokens(tokens), *call, now)
                        } else {
                            if let Some(pct) = existing.occupancy_percent().filter(|pct| *pct > 0.0)
                            {
                                card.usage.context_window =
                                    derived_window_for_percent(call.input_tokens(), pct as u8)
                                        .or_else(|| {
                                            Some(
                                                ((call.input_tokens() as f64) * 100.0 / pct).floor()
                                                    as u64,
                                            )
                                        });
                            }
                            ContextReading::from_call(*call, now)
                        }
                    }
                    _ => ContextReading::from_call(*call, now),
                };
                card.usage.write_reading(reading);
                if let Some(fill) = card.context_fill()
                    && let Some(pct) = fill.display_percent()
                {
                    card.context_severity = Some(crate::agents::ContextSeverity::classify(
                        pct,
                        fill.tokens(),
                        &Default::default(),
                    ));
                }
            }
            Field::Model(model) => card.model = Some(model.clone()),
            Field::Cost(usd) => {
                let context = card
                    .context
                    .get_or_insert_with(|| crate::agents::AgentContext::new(&kind, now));
                context
                    .cost
                    .get_or_insert_with(Default::default)
                    .total_cost_usd = Some(*usd);
            }
        }
        return;
    }
    card.ask_detail = None;
    card.pending_waits.clear();
    card.turn_error_label = None;
    if let Some(context) = &mut card.context {
        context.settle = None;
        context.turn_error = None;
    }
    card.phase = TurnPhase::Idle;
    match verb {
        Verb::Idle => {
            card.status = AgentStatus::Idle;
            card.task = None;
            card.usage = Default::default();
            card.context = None;
            card.context_severity = None;
            card.user_turn_started_at = None;
        }
        Verb::Runs(task) => {
            card.status = AgentStatus::Running;
            card.phase = TurnPhase::Reasoning;
            card.task = Some(task.clone());
            card.user_turn_started_at = Some(now);
        }
        Verb::Waits { duration, what } => {
            card.status = AgentStatus::Sleeping;
            card.pending_waits.push(PendingWait {
                class: crate::agents::PendingWaitClass::Sleeping,
                name: what.clone().unwrap_or_else(|| "scenario wait".to_owned()),
                trigger: PendingWaitTrigger::Timer {
                    due: now + *duration,
                    delay: None,
                },
                armed_at: Some(now),
            });
        }
        Verb::Asks(question) => {
            card.status = AgentStatus::Waiting;
            card.ask_detail = Some(question.clone());
        }
        Verb::Answered => {
            card.status = AgentStatus::Running;
            card.phase = TurnPhase::Reasoning;
        }
        Verb::Done(summary) => {
            card.status = AgentStatus::Success;
            if let Some(summary) = summary {
                card.task = Some(summary.clone());
            }
        }
        Verb::Fails(reason) => {
            card.status = AgentStatus::Failed;
            card.turn_error_label = Some(reason.clone());
        }
        Verb::Set(_) | Verb::Spawns { .. } | Verb::Leaves => {}
    }
}

pub(super) fn scenario_child(row: &SidebarRow, now: jiff::Timestamp) -> SidebarSubAgent {
    // Only agent declarations and spawns enter the model's agent map.
    let card = row.as_agent().expect("scenario child is an agent");
    let started_at = card
        .user_turn_started_at
        .or(card.registered_at)
        .unwrap_or(row.last_activity);
    let until = if matches!(
        card.status,
        crate::agents::AgentStatus::Running
            | crate::agents::AgentStatus::Sleeping
            | crate::agents::AgentStatus::Waiting
    ) {
        now
    } else {
        row.last_activity
    };
    let mut child = sub_agent(
        SubAgentSpec {
            id: &row.id,
            kind: &row.name,
            name: &row.name,
            status: card.status,
            phase: card.phase,
            task: card.task.as_deref(),
            model: card.model.as_deref(),
            description: card.description.as_deref(),
            tokens: card
                .usage
                .reading()
                .and_then(crate::agents::context::reading::ContextReading::occupancy_tokens)
                .map(SubAgentTokens::Total),
            context_window: card.usage.context_window,
            cost_usd: card
                .context
                .as_ref()
                .and_then(|context| context.cost.as_ref()?.total_cost_usd),
            elapsed_secs: Some(until.duration_since(started_at).as_secs().max(0)),
            quiet_secs: now.duration_since(row.last_activity).as_secs().max(0) as u64,
        },
        now,
    );
    child.pane = row.pane.as_ref().map(|pane| pane.pane_id.clone());
    child.petname = card.handle.clone();
    child.provider_native = false;
    child.reopenable = crate::agents::find_definition(child.kind.as_str())
        .is_some_and(|adapter| adapter.supports_resume());
    child.started_at = Some(started_at);
    child.rested_at = Some(row.last_activity);
    child.last_activity = row.last_activity;
    child.registered_at = card.registered_at;
    child.compaction_count = card.compaction_count;
    child.turn_error_label = card.turn_error_label.clone();
    child
}
